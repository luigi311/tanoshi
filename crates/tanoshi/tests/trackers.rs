//! What the server does with the answers of MyAnimeList and AniList, and how
//! they get the chapters that were read.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_graphql::Request;
use axum::{
    Form, Json, Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use serde_json::{Value, json};
use tanoshi::{
    application::worker,
    domain::{
        entities::tracker::TrackerStatusUpdate,
        services::{history::HistoryService, tracker::TrackerService},
    },
    infrastructure::{
        auth::Claims,
        database::{Pool, establish_connection},
        domain::repositories::{
            chapter::ChapterRepositoryImpl, history::HistoryRepositoryImpl,
            tracker::TrackerRepositoryImpl,
        },
    },
    presentation::graphql::schema::{SchemaBuilder, TanoshiSchema},
};
use tanoshi_tracker::{AniList, MyAnimeList, oauth2::TokenUrl};

const TRACKERS: [&str; 2] = ["myanimelist", "anilist"];

/// A tracker that knows one manga, and accepts only its newest tokens.
#[derive(Default)]
struct FakeTracker {
    progress: i64,
    token: String,
    refresh_token: String,
    is_down: bool,
    /// Answers to give before the real ones.
    refusals: VecDeque<(StatusCode, Value)>,
    requests: Vec<&'static str>,
    /// How long the next change or refresh takes.
    delay: Duration,
}

type Shared = Arc<Mutex<FakeTracker>>;

impl FakeTracker {
    /// Returns what the tracker answers if it doesn't do what was asked.
    fn refusal(&mut self, request: &'static str, headers: &HeaderMap) -> Option<Response> {
        self.requests.push(request);
        if let Some(refusal) = self.refusals.pop_front() {
            return Some((refusal.0, Json(refusal.1)).into_response());
        }
        if self.is_down {
            return Some(StatusCode::SERVICE_UNAVAILABLE.into_response());
        }
        if headers["authorization"] != format!("Bearer {}", self.token) {
            let status = StatusCode::UNAUTHORIZED;
            return Some((status, Json(json!({ "error": "invalid_token" }))).into_response());
        }
        None
    }

    fn refresh(&mut self, refresh_token: &str) -> Response {
        self.requests.push("refresh");
        if refresh_token != self.refresh_token {
            let error = Json(json!({ "error": "invalid_grant" }));
            return (StatusCode::BAD_REQUEST, error).into_response();
        }
        self.token.push('+');
        self.refresh_token.push('+');
        Json(json!({
            "token_type": "Bearer",
            "expires_in": 3600,
            "access_token": self.token,
            "refresh_token": self.refresh_token,
        }))
        .into_response()
    }
}

async fn wait(tracker: &Shared) {
    let delay = std::mem::take(&mut tracker.lock().unwrap().delay);
    tokio::time::sleep(delay).await;
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

fn refresh_route(tracker: &Shared) -> Router {
    let tracker = tracker.clone();
    let refresh = |Form(form): Form<HashMap<String, String>>| async move {
        wait(&tracker).await;
        tracker.lock().unwrap().refresh(&form["refresh_token"])
    };
    Router::new().route("/token", post(refresh))
}

async fn fake_myanimelist(tracker: &Shared) -> String {
    let (reads, writes) = (tracker.clone(), tracker.clone());
    let read = |headers: HeaderMap| async move {
        let mut tracker = reads.lock().unwrap();
        tracker.refusal("read", &headers).unwrap_or_else(|| {
            let status = json!({
                "status": "reading",
                "score": 0,
                "num_chapters_read": tracker.progress,
                "start_date": "2026-01-02",
                "finish_date": "2026",
            });
            Json(json!({ "id": 2, "title": "Manga", "my_list_status": status })).into_response()
        })
    };
    let write = |headers: HeaderMap, Form(form): Form<HashMap<String, String>>| async move {
        wait(&writes).await;
        let mut tracker = writes.lock().unwrap();
        tracker.refusal("write", &headers).unwrap_or_else(|| {
            tracker.progress = form["num_chapters_read"].parse().unwrap();
            Json(json!({})).into_response()
        })
    };
    let router = refresh_route(tracker)
        .route("/manga/2", get(read))
        .route("/manga/2/my_list_status", patch(write));
    serve(router).await
}

async fn fake_anilist(tracker: &Shared) -> String {
    let requests = tracker.clone();
    let answer = |headers: HeaderMap, Json(body): Json<Value>| async move {
        let is_write = body["query"].as_str().unwrap().contains("SaveEntry");
        if is_write {
            wait(&requests).await;
        }
        let mut tracker = requests.lock().unwrap();
        let request = if is_write { "write" } else { "read" };
        tracker.refusal(request, &headers).unwrap_or_else(|| {
            if is_write {
                assert_eq!(body["variables"]["id"], 5);
                tracker.progress = body["variables"]["progress"].as_i64().unwrap();
                return Json(json!({ "data": { "SaveMediaListEntry": { "id": 5 } } }))
                    .into_response();
            }
            let entry = json!({ "id": 5, "status": "CURRENT", "progress": tracker.progress });
            let media = json!({ "id": 2, "title": { "romaji": "Manga" }, "mediaListEntry": entry });
            Json(json!({ "data": { "Media": media } })).into_response()
        })
    };
    serve(refresh_route(tracker).route("/", post(answer))).await
}

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    trackers: HashMap<&'static str, Shared>,
    tracker_svc: TrackerService<TrackerRepositoryImpl>,
    schema: TanoshiSchema,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    async fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-trackers-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO user (id, username, password, is_admin) VALUES (1, 'reader', 'x', false);
             INSERT INTO manga (id, source_id, title, path, cover_url, date_added) VALUES
                 (1, 1, 'Manga', '/manga', '', '2026-01-01');
             INSERT INTO chapter
                 (id, source_id, manga_id, title, path, number, uploaded, date_added) VALUES
                 (2, 1, 1, '2', '/2', 2, '2026-01-01 00:00:00', '2026-01-01 00:00:00'),
                 (9, 1, 1, '9', '/9', 9, '2026-01-01 00:00:00', '2026-01-01 00:00:00'),
                 (10, 1, 1, '10.5', '/10.5', 10.5, '2026-01-01 00:00:00', '2026-01-01 00:00:00'),
                 (11, 1, 1, 'Extra', '/extra', 10000, '2026-01-01 00:00:00', '2026-01-01 00:00:00');
             INSERT INTO tracker_manga (user_id, manga_id, tracker, tracker_manga_id) VALUES
                 (1, 1, 'myanimelist', '2'), (1, 1, 'anilist', '2');
             INSERT INTO tracker_credential
                 (user_id, tracker, token_type, access_token, refresh_token, expires_in) VALUES
                 (1, 'myanimelist', 'Bearer', 'old', 'valid', 1),
                 (1, 'anilist', 'Bearer', 'old', 'valid', 1);",
        )
        .execute(pool.write())
        .await
        .unwrap();

        let trackers = TRACKERS.map(|name| {
            let tracker = FakeTracker {
                progress: 3,
                token: "old".into(),
                refresh_token: "valid".into(),
                ..Default::default()
            };
            (name, Shared::new(tracker.into()))
        });
        let trackers = HashMap::from(trackers);
        let base_url = "http://tanoshi.invalid";
        let mut mal = MyAnimeList::new(base_url, "1".into(), "secret".into()).unwrap();
        mal.api_url = fake_myanimelist(&trackers["myanimelist"]).await;
        let token_url = TokenUrl::new(format!("{}/token", mal.api_url)).unwrap();
        mal.oauth_client = mal.oauth_client.set_token_uri(token_url);
        let mut anilist = AniList::new(base_url, "2".into(), "secret".into()).unwrap();
        anilist.api_url = fake_anilist(&trackers["anilist"]).await;
        let token_url = TokenUrl::new(format!("{}/token", anilist.api_url)).unwrap();
        anilist.oauth_client = anilist.oauth_client.set_token_uri(token_url);

        let repo = TrackerRepositoryImpl::new(pool.clone(), Some(mal), Some(anilist));
        let tracker_svc = TrackerService::new(repo);
        let schema = SchemaBuilder::new()
            .data(tracker_svc.clone())
            .data(HistoryService::new(
                ChapterRepositoryImpl::new(pool.clone()),
                HistoryRepositoryImpl::new(pool.clone()),
            ))
            .build();
        Self {
            dir,
            pool,
            trackers,
            tracker_svc,
            schema,
        }
    }

    async fn call(&self, query: String) -> Result<Value, String> {
        let request = Request::new(query).data(Claims {
            sub: 1,
            account_id: 1,
            username: "reader".into(),
            is_admin: false,
            exp: usize::MAX,
        });
        match self.schema.execute(request).await.into_result() {
            Ok(response) => Ok(response.data.into_json().unwrap()),
            Err(errors) => Err(errors[0].message.clone()),
        }
    }

    /// Leaves only this tracker.
    async fn use_only(&self, tracker: &str) {
        sqlx::query("DELETE FROM tracker_credential WHERE tracker <> ?")
            .bind(tracker)
            .execute(self.pool.write())
            .await
            .unwrap();
    }

    async fn set_progress(&self, tracker: &str, chapter: i64) -> Result<Value, String> {
        self.call(format!(
            "mutation {{ updateTrackerStatus(tracker: \"{tracker}\", trackerMangaId: \"2\",
                status: {{ numChaptersRead: {chapter} }}) }}"
        ))
        .await
    }

    /// The server starts them when it starts.
    fn start_workers(&self) {
        worker::trackers::start(&self.tracker_svc, Duration::from_millis(50));
    }

    async fn complete(&self, chapter_id: i64) {
        self.call(format!(
            "mutation {{ updatePageReadAt(chapterId: {chapter_id}, page: 1, isComplete: true) }}"
        ))
        .await
        .unwrap();
    }

    /// Waits until a tracker started on the request with the delay.
    async fn wait_until_delayed(&self, tracker: &str) {
        for _ in 0..1000 {
            if self.tracker(tracker, |tracker| tracker.delay.is_zero()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{tracker} didn't get the request");
    }

    /// Returns what is left to send to a tracker.
    async fn pending(&self, tracker: &str) -> Option<i64> {
        sqlx::query_scalar("SELECT pending_progress FROM tracker_manga WHERE tracker = ?")
            .bind(tracker)
            .fetch_one(self.pool.read())
            .await
            .unwrap()
    }

    async fn wait_until_sent(&self, tracker: &str) {
        for _ in 0..250 {
            if self.pending(tracker).await.is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{tracker} didn't get the progress");
    }

    async fn status(&self) -> Result<Value, String> {
        let fields = "tracker trackerMangaId numChaptersRead startDate finishDate error";
        self.call(format!(
            "{{ mangaTrackerStatus(mangaId: 1) {{ {fields} }} }}"
        ))
        .await
        .map(|data| data["mangaTrackerStatus"].clone())
    }

    async fn search(&self, tracker: &str) -> Result<Value, String> {
        let query = format!(
            r#"{{ searchTrackerManga(tracker: "{tracker}", title: "manga") {{ title }} }}"#
        );
        self.call(query)
            .await
            .map(|data| data["searchTrackerManga"].clone())
    }

    fn refuse(&self, tracker: &str, status: StatusCode, body: Value) {
        let refusal = (status, body);
        self.tracker(tracker, |tracker| tracker.refusals.push_back(refusal));
    }

    fn tracker<T>(&self, tracker: &str, get: impl FnOnce(&mut FakeTracker) -> T) -> T {
        get(&mut self.trackers[tracker].lock().unwrap())
    }

    /// Returns the requests since the last call.
    fn requests(&self, tracker: &str) -> Vec<&'static str> {
        self.tracker(tracker, |tracker| std::mem::take(&mut tracker.requests))
    }
}

/// AniList reads the entry before it changes it.
fn writes(tracker: &str) -> &'static [&'static str] {
    match tracker {
        "anilist" => &["read", "write"],
        _ => &["write"],
    }
}

#[tokio::test]
async fn an_accepted_request_is_sent_once() {
    for tracker in TRACKERS {
        let fixture = Fixture::new().await;
        fixture.use_only(tracker).await;

        let status = &fixture.status().await.unwrap()[0];
        assert_eq!(status["numChaptersRead"], 3);
        assert_eq!(fixture.requests(tracker), ["read"], "{tracker}");

        // A correction can also lower the progress.
        fixture.set_progress(tracker, 1).await.unwrap();
        assert_eq!(fixture.tracker(tracker, |tracker| tracker.progress), 1);
        assert_eq!(fixture.requests(tracker), writes(tracker));
    }
}

#[tokio::test]
async fn myanimelist_dates_can_be_incomplete() {
    let fixture = Fixture::new().await;
    fixture.use_only("myanimelist").await;

    let status = &fixture.status().await.unwrap()[0];
    assert_eq!(status["startDate"], "2026-01-02T00:00:00");
    assert_eq!(status["finishDate"], Value::Null);
}

#[tokio::test]
async fn an_old_token_is_refreshed_once() {
    let unauthorized = StatusCode::UNAUTHORIZED;
    for (tracker, status, body) in [
        ("myanimelist", unauthorized, json!({})),
        ("anilist", unauthorized, json!({})),
        (
            "anilist",
            StatusCode::BAD_REQUEST,
            json!({ "errors": [{ "message": "Invalid token", "status": 400 }] }),
        ),
        (
            "anilist",
            StatusCode::OK,
            json!({ "errors": [{ "message": "Unauthorized.", "status": 401 }] }),
        ),
    ] {
        let fixture = Fixture::new().await;
        fixture.use_only(tracker).await;

        fixture.refuse(tracker, status, body.clone());
        fixture.status().await.unwrap();
        assert_eq!(fixture.requests(tracker), ["read", "refresh", "read"]);

        // The new token was saved.
        fixture.status().await.unwrap();
        assert_eq!(fixture.requests(tracker), ["read"]);

        // A tracker that refuses the new token as well gets no third try.
        fixture.refuse(tracker, status, body.clone());
        fixture.refuse(tracker, status, body);
        let status = &fixture.status().await.unwrap()[0];
        assert!(status["error"].as_str().unwrap().contains("Sign in"));
        assert_eq!(fixture.requests(tracker), ["read", "refresh", "read"]);
    }
}

#[tokio::test]
async fn a_search_without_matches_is_empty() {
    let fixture = Fixture::new().await;
    let no_match = json!({
        "errors": [{ "message": "Not Found.", "status": 404 }],
        "data": { "Media": null },
    });
    fixture.refuse("anilist", StatusCode::NOT_FOUND, no_match);

    assert_eq!(fixture.search("anilist").await.unwrap(), json!([]));
    assert_eq!(fixture.requests("anilist"), ["read"]);
    let found = fixture.search("anilist").await.unwrap();
    assert_eq!(found[0]["title"], "Manga");
}

#[tokio::test]
async fn requests_at_the_same_time_share_a_refresh() {
    for tracker in TRACKERS {
        let fixture = Fixture::new().await;
        fixture.use_only(tracker).await;
        fixture.tracker(tracker, |tracker| {
            tracker.token = "newer".into();
            tracker.delay = Duration::from_millis(300);
        });

        let (first, second) = tokio::join!(fixture.status(), fixture.status());
        for status in [first, second] {
            assert_eq!(status.unwrap()[0]["error"], Value::Null, "{tracker}");
        }
        let mut requests = fixture.requests(tracker);
        requests.retain(|request| *request == "refresh");
        assert_eq!(requests.len(), 1);
    }
}

#[tokio::test]
async fn a_refused_refresh_is_not_repeated() {
    for tracker in TRACKERS {
        let fixture = Fixture::new().await;
        fixture.use_only(tracker).await;
        sqlx::query("UPDATE tracker_credential SET access_token = 'x', refresh_token = 'x'")
            .execute(fixture.pool.write())
            .await
            .unwrap();

        let status = &fixture.status().await.unwrap()[0];
        assert!(status["error"].as_str().unwrap().contains("Sign in"));
        assert_eq!(fixture.requests(tracker), ["read", "refresh"]);

        let error = fixture.set_progress(tracker, 9).await.unwrap_err();
        assert!(error.contains("sign in to this tracker again"), "{error}");
    }
}

#[tokio::test]
async fn a_refused_change_is_an_error() {
    for (tracker, status, body) in [
        ("myanimelist", StatusCode::TOO_MANY_REQUESTS, json!({})),
        (
            "myanimelist",
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("down"),
        ),
        ("anilist", StatusCode::TOO_MANY_REQUESTS, json!({})),
        ("anilist", StatusCode::INTERNAL_SERVER_ERROR, json!("down")),
        (
            "anilist",
            StatusCode::OK,
            json!({ "errors": [{ "message": "validation" }], "data": null }),
        ),
    ] {
        let fixture = Fixture::new().await;
        fixture.use_only(tracker).await;
        // AniList refuses the second request, which is the change.
        if tracker == "anilist" {
            let entry = json!({ "data": { "Media": { "id": 2 } } });
            fixture.refuse(tracker, StatusCode::OK, entry);
        }
        fixture.refuse(tracker, status, body);

        let error = fixture.set_progress(tracker, 9).await.unwrap_err();
        assert!(error.contains("refused the request"), "{error}");
        assert_eq!(fixture.tracker(tracker, |tracker| tracker.progress), 3);
        assert_eq!(fixture.requests(tracker), writes(tracker));
    }
}

#[tokio::test]
async fn a_tracker_that_is_down_gets_the_chapter_later() {
    for (down, healthy) in [("myanimelist", "anilist"), ("anilist", "myanimelist")] {
        let fixture = Fixture::new().await;
        fixture.start_workers();
        fixture.tracker(down, |tracker| tracker.is_down = true);

        // The chapter is saved here.
        fixture.complete(9).await;
        let is_complete: bool =
            sqlx::query_scalar("SELECT is_complete FROM user_history WHERE chapter_id = 9")
                .fetch_one(fixture.pool.read())
                .await
                .unwrap();
        assert!(is_complete);

        fixture.wait_until_sent(healthy).await;
        assert_eq!(fixture.tracker(healthy, |tracker| tracker.progress), 9);
        assert_eq!(fixture.pending(down).await, Some(9));

        fixture.tracker(down, |tracker| tracker.is_down = false);
        fixture.wait_until_sent(down).await;
        assert_eq!(fixture.tracker(down, |tracker| tracker.progress), 9);
    }
}

#[tokio::test]
async fn progress_is_sent_after_a_restart() {
    let fixture = Fixture::new().await;
    // Nothing sends it, as if the server stopped. An older chapter doesn't
    // replace it.
    fixture.complete(9).await;
    fixture.complete(2).await;

    fixture.start_workers();
    for tracker in TRACKERS {
        fixture.wait_until_sent(tracker).await;
        assert_eq!(fixture.tracker(tracker, |tracker| tracker.progress), 9);
    }
}

#[tokio::test]
async fn reading_never_lowers_the_progress() {
    let fixture = Fixture::new().await;
    fixture.start_workers();
    // The trackers are at chapter 3.
    for (chapter_id, progress) in [(2, 3), (10, 10), (9, 10), (10, 10)] {
        fixture.complete(chapter_id).await;
        for tracker in TRACKERS {
            fixture.wait_until_sent(tracker).await;
            assert_eq!(
                fixture.tracker(tracker, |tracker| tracker.progress),
                progress
            );
        }
    }
    let count = |tracker| {
        let requests = fixture.requests(tracker);
        requests
            .iter()
            .filter(|request| **request == "write")
            .count()
    };
    assert_eq!(TRACKERS.map(count), [1, 1]);
}

#[tokio::test]
async fn chapters_without_a_number_are_not_sent() {
    let fixture = Fixture::new().await;
    fixture.complete(11).await;
    for tracker in TRACKERS {
        assert_eq!(fixture.pending(tracker).await, None);
    }
}

#[tokio::test]
async fn a_correction_replaces_progress_that_was_not_sent() {
    for tracker in TRACKERS {
        let fixture = Fixture::new().await;
        fixture.complete(9).await;
        fixture.set_progress(tracker, 1).await.unwrap();

        fixture.start_workers();
        for tracker in TRACKERS {
            fixture.wait_until_sent(tracker).await;
        }
        for other in TRACKERS {
            let progress = if other == tracker { 1 } else { 9 };
            assert_eq!(fixture.tracker(other, |tracker| tracker.progress), progress);
        }
    }
}

#[tokio::test]
async fn a_correction_wins_from_progress_that_is_being_sent() {
    for tracker in TRACKERS {
        let fixture = Fixture::new().await;
        fixture.complete(9).await;
        let delay = Duration::from_millis(300);
        fixture.tracker(tracker, |tracker| tracker.delay = delay);

        let correct = async {
            fixture.wait_until_delayed(tracker).await;
            fixture.set_progress(tracker, 1).await.unwrap();
        };
        tokio::join!(fixture.tracker_svc.send_progress(tracker), correct);

        assert_eq!(fixture.tracker(tracker, |tracker| tracker.progress), 1);
        assert_eq!(fixture.pending(tracker).await, None);
    }
}

#[tokio::test]
async fn a_chapter_finished_during_a_correction_is_kept() {
    for tracker in TRACKERS {
        for (earlier, finished) in [(None, 10), (Some(9), 10), (Some(10), 9), (Some(9), 9)] {
            let fixture = Fixture::new().await;
            if let Some(chapter) = earlier {
                fixture.complete(chapter).await;
            }
            let delay = Duration::from_millis(300);
            fixture.tracker(tracker, |tracker| tracker.delay = delay);

            let read = async {
                fixture.wait_until_delayed(tracker).await;
                fixture.complete(finished).await;
            };
            let (corrected, ()) = tokio::join!(fixture.set_progress(tracker, 1), read);

            corrected.unwrap();
            assert_eq!(fixture.pending(tracker).await, Some(finished));
        }
    }
}

#[tokio::test]
async fn a_worker_waiting_for_a_correction_rechecks_the_pending_chapter() {
    let tracker = "myanimelist";
    let fixture = Fixture::new().await;
    fixture.use_only(tracker).await;
    fixture.complete(10).await;
    fixture.tracker(tracker, |state| state.delay = Duration::from_millis(300));

    let read = async {
        fixture.wait_until_delayed(tracker).await;
        fixture.complete(9).await;
        assert_eq!(fixture.pending(tracker).await, Some(10));
        // The worker sees 10 but has to wait for the correction to finish.
        worker::trackers::start(&fixture.tracker_svc, Duration::from_secs(60));
    };
    let (corrected, ()) = tokio::join!(fixture.set_progress(tracker, 1), read);
    corrected.unwrap();
    fixture.wait_until_sent(tracker).await;
    assert_eq!(fixture.tracker(tracker, |state| state.progress), 9);
}

#[tokio::test]
async fn users_do_not_wait_for_each_other() {
    for tracker in TRACKERS {
        let fixture = Fixture::new().await;
        for insert in [
            "INSERT INTO user (id, username, password, is_admin)
                 SELECT 2, 'other', password, is_admin FROM user",
            "INSERT INTO tracker_manga (user_id, manga_id, tracker, tracker_manga_id)
                 SELECT 2, manga_id, tracker, tracker_manga_id FROM tracker_manga
                 WHERE tracker = ?",
            "INSERT INTO tracker_credential
                 (user_id, tracker, token_type, access_token, refresh_token, expires_in)
                 SELECT 2, tracker, token_type, access_token, refresh_token, expires_in
                 FROM tracker_credential WHERE tracker = ?",
        ] {
            let mut query = sqlx::query(insert);
            if insert.contains('?') {
                query = query.bind(tracker);
            }
            query.execute(fixture.pool.write()).await.unwrap();
        }
        let svc = &fixture.tracker_svc;
        let delay = Duration::from_secs(2);

        let change = |user_id| {
            let update = TrackerStatusUpdate {
                progress: Some(5),
                ..Default::default()
            };
            svc.update_manga_tracking_status(user_id, tracker, "2".into(), update)
        };
        fixture.tracker(tracker, |tracker| tracker.delay = delay);
        let other = async {
            fixture.wait_until_delayed(tracker).await;
            change(2).await
        };
        tokio::select! {
            _ = change(1) => panic!("a change at {tracker} waited for another user"),
            result = other => result.unwrap(),
        }

        // Both have an old token.
        fixture.tracker(tracker, |tracker| {
            tracker.token = "newer".into();
            tracker.delay = delay;
        });
        let other = async {
            fixture.wait_until_delayed(tracker).await;
            svc.fetch_manga_tracking_status(2, 1).await
        };
        tokio::select! {
            _ = svc.fetch_manga_tracking_status(1, 1) => {
                panic!("a refresh at {tracker} waited for another user")
            }
            result = other => assert_eq!(result.unwrap()[0].error, None),
        }
    }
}

#[tokio::test]
async fn a_tracker_that_is_down_does_not_hide_the_other() {
    let fixture = Fixture::new().await;
    fixture.tracker("anilist", |tracker| tracker.is_down = true);

    let statuses = fixture.status().await.unwrap();
    let statuses = statuses.as_array().unwrap();
    assert_eq!(statuses.len(), TRACKERS.len());
    for status in statuses {
        assert_eq!(status["trackerMangaId"], "2");
        let is_down = status["tracker"] == "anilist";
        assert_eq!(status["error"].is_string(), is_down);
        assert_eq!(status["numChaptersRead"].is_null(), is_down);
    }
}

#[tokio::test]
async fn anilist_must_confirm_the_write_before_pending_progress_is_cleared() {
    let fixture = Fixture::new().await;
    let tracker = "anilist";
    fixture.complete(9).await;
    fixture.refuse(
        tracker,
        StatusCode::OK,
        json!({"data":{"Media":{"id":2,"mediaListEntry":{"id":5,"progress":3}}}}),
    );
    fixture.refuse(
        tracker,
        StatusCode::OK,
        json!({"data":{"SaveMediaListEntry":null}}),
    );
    assert!(!fixture.tracker_svc.send_progress(tracker).await);
    assert_eq!(fixture.requests(tracker), ["read", "write"]);
    assert_eq!(fixture.pending(tracker).await, Some(9));

    assert!(fixture.tracker_svc.send_progress(tracker).await);
    assert_eq!(fixture.requests(tracker), ["read", "write"]);
    assert_eq!(fixture.pending(tracker).await, None);
}

#[tokio::test]
async fn a_delayed_completion_still_reaches_the_tracker() {
    let fixture = Fixture::new().await;
    let session = fixture.call("{ readerSession }".into()).await.unwrap()["readerSession"]
        .as_i64()
        .unwrap();
    for (sequence, page, complete) in [(2, 5, false), (1, 9, true)] {
        fixture.call(format!(
            "mutation {{ updatePageReadAt(chapterId: 9, page: {page}, isComplete: {complete}, readerId: {session}, sequence: {sequence}) }}"
        )).await.unwrap();
    }
    let saved: (i64, bool) = sqlx::query_as(
        "SELECT last_page, is_complete FROM user_history WHERE user_id = 1 AND chapter_id = 9",
    )
    .fetch_one(fixture.pool.read())
    .await
    .unwrap();
    assert_eq!(saved, (5, true));
    assert_eq!(fixture.pending("anilist").await, Some(9));
}
