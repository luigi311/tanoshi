//! What the server does with the answers of MyAnimeList and AniList.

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
    domain::services::tracker::TrackerService,
    infrastructure::{
        auth::Claims,
        database::{Pool, establish_connection},
        domain::repositories::tracker::TrackerRepositoryImpl,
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
    /// Answers to give before the real ones.
    refusals: VecDeque<(StatusCode, Value)>,
    requests: Vec<&'static str>,
    /// How long the next refresh takes.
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
        let mut tracker = requests.lock().unwrap();
        let is_write = body["query"].as_str().unwrap().contains("SaveEntry");
        let request = if is_write { "write" } else { "read" };
        tracker.refusal(request, &headers).unwrap_or_else(|| {
            if is_write {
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
        let schema = SchemaBuilder::new().data(TrackerService::new(repo)).build();
        Self {
            dir,
            pool,
            trackers,
            schema,
        }
    }

    async fn call(&self, query: String) -> Result<Value, String> {
        let request = Request::new(query).data(Claims {
            sub: 1,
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

    async fn status(&self) -> Result<Value, String> {
        let fields = "tracker numChaptersRead startDate finishDate";
        self.call(format!(
            "{{ mangaTrackerStatus(mangaId: 1) {{ {fields} }} }}"
        ))
        .await
        .map(|data| data["mangaTrackerStatus"].clone())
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
        fixture.status().await.unwrap_err();
        assert_eq!(fixture.requests(tracker), ["read", "refresh", "read"]);
    }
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
            assert!(status.is_ok(), "{tracker}");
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

        let error = fixture.status().await.unwrap_err();
        assert!(error.contains("unauthorized"), "{error}");
        assert_eq!(fixture.requests(tracker), ["read", "refresh"]);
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
