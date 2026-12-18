use super::*;
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use axum::{Json, Router, extract::State, routing::post};
use bytes::Bytes;
use serde_json::{Value, json};
use tanoshi_lib::prelude::{ChapterInfo, Extension, Input, Lang, MangaInfo, SourceInfo};
use tanoshi_notifier::{Message, Notifier, gotify::Gotify};
use tanoshi_vm::prelude::Source;

use crate::application::worker::downloads::Command as DownloadCommand;
use crate::domain::services::chapter::ChapterService;
use crate::infrastructure::{
    database::{Pool, establish_connection},
    domain::repositories::{
        chapter::ChapterRepositoryImpl, library::LibraryRepositoryImpl, manga::MangaRepositoryImpl,
    },
    notification::Channel,
};

const DAY: i64 = 86_400;

/// Number, path and upload time of a chapter.
type Listed = (i64, String, i64);

/// Uploaded long before the manga was saved.
fn chapter(number: i64) -> Listed {
    let uploaded = 1_700_000_000 + number * DAY;
    (number, format!("/chapter/{number}"), uploaded)
}

/// Lists whichever chapters the test sets, and fails for a manga at `/broken`.
struct TestExtension(Arc<Mutex<Vec<Listed>>>);

impl Extension for TestExtension {
    fn get_source_info(&self) -> SourceInfo {
        SourceInfo {
            id: 1,
            name: "Test source".into(),
            url: "https://example.test".into(),
            version: "test",
            icon: "",
            languages: Lang::All,
            nsfw: false,
        }
    }
    fn get_popular_manga(&self, _: i64) -> Result<Vec<MangaInfo>> {
        unreachable!()
    }
    fn get_latest_manga(&self, _: i64) -> Result<Vec<MangaInfo>> {
        unreachable!()
    }
    fn search_manga(
        &self,
        _: i64,
        _: Option<String>,
        _: Option<Vec<Input>>,
    ) -> Result<Vec<MangaInfo>> {
        unreachable!()
    }
    fn get_manga_detail(&self, _: String) -> Result<MangaInfo> {
        unreachable!()
    }
    fn get_chapters(&self, path: String) -> Result<Vec<ChapterInfo>> {
        anyhow::ensure!(path != "/broken", "no chapter list");
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(number, path, uploaded)| ChapterInfo {
                source_id: 1,
                title: format!("Chapter {number}"),
                path: path.clone(),
                number: *number as f64,
                scanlator: None,
                uploaded: *uploaded,
            })
            .collect())
    }
    fn get_pages(&self, _: String) -> Result<Vec<String>> {
        unreachable!()
    }
    fn get_image_bytes(&self, _: String) -> Result<Bytes> {
        unreachable!()
    }
}

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    worker: UpdatesWorker<ChapterRepositoryImpl, MangaRepositoryImpl, LibraryRepositoryImpl>,
    updates: ChapterUpdateReceiver,
    listed: Arc<Mutex<Vec<Listed>>>,
    downloads: tokio::sync::mpsc::UnboundedReceiver<DownloadCommand>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-update-test-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO user (id, username, password) VALUES (1, 'reader', 'unused');
             INSERT INTO manga (id, source_id, title, path, cover_url, date_added)
             VALUES (1, 1, 'Manga', '/manga', '/cover', CURRENT_TIMESTAMP);
             INSERT INTO user_library (user_id, manga_id) VALUES (1, 1);",
        )
        .execute(pool.write())
        .await
        .unwrap();

        let listed = Arc::new(Mutex::new(vec![]));
        let extensions = ExtensionManager::new(dir.join("plugins"));
        extensions
            .insert(Source::from(Box::new(TestExtension(listed.clone()))))
            .await
            .unwrap();
        let (broadcast_tx, updates) = tokio::sync::broadcast::channel(100);
        let (download_sender, downloads) = super::super::downloads::channel();
        let (worker, _) = UpdatesWorker::new(
            0,
            1,
            LibraryRepositoryImpl::new(pool.clone()),
            MangaRepositoryImpl::new(pool.clone()),
            ChapterRepositoryImpl::new(pool.clone()),
            extensions,
            Notification::new(UserRepositoryImpl::new(pool.clone()), None),
            String::new(),
            broadcast_tx,
            Some(DownloadService::new(
                DownloadRepositoryImpl::new(pool.clone()),
                download_sender,
            )),
            dir.join("cache"),
        );
        Self {
            dir,
            pool,
            worker,
            updates,
            listed,
            downloads,
        }
    }

    /// Runs a library update and returns the chapter numbers it announced.
    async fn update(&mut self, listed: &[i64]) -> Vec<i64> {
        self.update_list(listed.iter().copied().map(chapter)).await
    }

    async fn update_list(&mut self, listed: impl IntoIterator<Item = Listed>) -> Vec<i64> {
        self.list(listed);
        let result = self
            .worker
            .check_library(None, "test", RequestPriority::High);
        result.await.unwrap();
        self.announced().await
    }

    /// Refreshes the manga as its own page does.
    async fn refresh(&mut self, listed: impl IntoIterator<Item = Listed>) -> Vec<i64> {
        self.list(listed);
        self.worker.check_manga(1).await.unwrap();
        self.announced().await
    }

    fn list(&self, listed: impl IntoIterator<Item = Listed>) {
        *self.listed.lock().unwrap() = listed.into_iter().collect();
    }

    /// Announces the new chapters and returns their numbers.
    async fn announced(&mut self) -> Vec<i64> {
        self.worker.announce_new_chapters().await.unwrap();
        let mut announced = vec![];
        while let Ok(update) = self.updates.try_recv() {
            announced.push(update.chapter.number as i64);
        }
        announced.sort_unstable();
        announced
    }

    /// Saves the chapters as a page does that doesn't use the worker.
    async fn save(&self, listed: impl IntoIterator<Item = Listed>) {
        self.list(listed);
        ChapterService::new(
            self.worker.chapter_repo.clone(),
            self.worker.extensions.clone(),
        )
        .refresh_chapters(1, "/manga", 1)
        .await
        .unwrap();
    }

    async fn requested_downloads(&self) -> Vec<i64> {
        sqlx::query_scalar(
            "SELECT CAST(number AS INTEGER) FROM download_request
             JOIN chapter ON id = chapter_id ORDER BY number",
        )
        .fetch_all(self.pool.read())
        .await
        .unwrap()
    }

    async fn removed(&self) -> Vec<i64> {
        sqlx::query_scalar(
            "SELECT CAST(number AS INTEGER) FROM chapter WHERE removed_at IS NOT NULL ORDER BY number",
        )
        .fetch_all(self.pool.read())
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn an_incomplete_refresh_keeps_chapters_and_announces_only_new_ones() {
    let mut fixture = Fixture::new().await;
    assert!(fixture.update(&[1, 2, 3]).await.is_empty());

    sqlx::raw_sql(
        "INSERT INTO user_history (user_id, chapter_id, last_page)
         SELECT 1, id, 5 FROM chapter WHERE number = 3;
         UPDATE chapter SET downloaded_path = '/3.cbz' WHERE number = 3;",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();
    let kept = async |pool: Pool| -> (i64, String, i64) {
        sqlx::query_as(
            "SELECT chapter.id, downloaded_path, last_page FROM chapter
             JOIN user_history ON chapter_id = chapter.id WHERE number = 3",
        )
        .fetch_one(pool.read())
        .await
        .unwrap()
    };
    let original = kept(fixture.pool.clone()).await;

    assert!(fixture.update(&[1, 2]).await.is_empty());
    assert_eq!(fixture.removed().await, [3]);
    assert_eq!(kept(fixture.pool.clone()).await, original);

    // A source returning nothing removes nothing further.
    assert!(fixture.update(&[]).await.is_empty());
    assert_eq!(fixture.removed().await, [3]);

    assert!(fixture.refresh([1, 2].map(chapter)).await.is_empty());

    // Chapter 3 is the newest one, yet returning does not make it new again.
    assert_eq!(fixture.update(&[1, 2, 3, 4]).await, [4]);
    assert!(fixture.removed().await.is_empty());
    assert_eq!(kept(fixture.pool.clone()).await, original);
    fixture.pool.close().await;
}

#[tokio::test]
async fn every_new_chapter_is_announced_once() {
    let first = [1, 2, 3].map(chapter);
    for is_manual in [true, false] {
        let mut fixture = Fixture::new().await;
        fixture.refresh(first.clone()).await;
        let mut listed = first.to_vec();
        let newest = first[2].2;
        for (new, uploaded) in [
            (None, 0),
            // The same time as the newest chapter, and older than all.
            (Some(4), newest),
            (Some(5), 0),
            (Some(6), newest + DAY),
        ] {
            listed.extend(new.map(|number| (number, format!("/chapter/{number}"), uploaded)));
            for expected in [new, None] {
                let announced = if is_manual {
                    fixture.refresh(listed.clone()).await
                } else {
                    fixture.update_list(listed.clone()).await
                };
                assert_eq!(announced, Vec::from_iter(expected), "manual: {is_manual}");
            }
        }
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn library_scans_find_the_first_release_once() {
    for user_id in [None, Some(1)] {
        let mut fixture = Fixture::new().await;
        // Another user has it as well, and another manga isn't in a library.
        sqlx::raw_sql(
            "INSERT INTO user (id, username, password) VALUES (2, 'other', 'unused');
             INSERT INTO user_library (user_id, manga_id) VALUES (2, 1);
             INSERT INTO manga (id, source_id, title, path, cover_url, date_added)
             VALUES (2, 1, 'Other', '/other', '/cover', CURRENT_TIMESTAMP);",
        )
        .execute(fixture.pool.write())
        .await
        .unwrap();

        let release = (1, "/chapter/1".to_string(), chrono::Utc::now().timestamp());
        for (listed, expected) in [
            (vec![], vec![]),
            (vec![release.clone()], vec![1]),
            (vec![release], vec![]),
        ] {
            fixture.list(listed);
            let result = fixture
                .worker
                .check_library(user_id, "test", RequestPriority::High);
            result.await.unwrap();
            assert_eq!(fixture.announced().await, expected, "user: {user_id:?}");
        }
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn the_first_list_announces_only_what_was_released_since() {
    let mut fixture = Fixture::new().await;
    let saved: i64 = sqlx::query_scalar("SELECT unixepoch(date_added, 'start of day') FROM manga")
        .fetch_one(fixture.pool.read())
        .await
        .unwrap();

    let listed = [
        chapter(1),
        (2, "/chapter/2".into(), saved - 1),
        (3, "/chapter/3".into(), saved),
        (4, "/chapter/4".into(), saved + DAY),
    ];
    assert_eq!(fixture.refresh(listed).await, [3, 4]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_source_that_changes_its_addresses_has_no_new_chapters() {
    let mut fixture = Fixture::new().await;
    fixture.refresh([1, 2, 3].map(chapter)).await;

    let moved = [1, 2, 3, 4].map(|number| {
        let (_, _, uploaded) = chapter(number);
        (number, format!("/new/{number}"), uploaded)
    });
    assert_eq!(fixture.refresh(moved).await, [4]);
    assert_eq!(fixture.removed().await, [1, 2, 3]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_manga_that_could_not_be_checked_is_an_error() {
    let mut fixture = Fixture::new().await;
    fixture.update(&[1]).await;
    sqlx::raw_sql(
        "INSERT INTO manga (id, source_id, title, path, cover_url, date_added)
         VALUES (2, 1, 'Broken', '/broken', '/cover', CURRENT_TIMESTAMP);
         INSERT INTO user_library (user_id, manga_id) VALUES (1, 2);",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();

    // The other manga is still checked.
    fixture.list([1, 2].map(chapter));
    let scan = async |fixture: &Fixture| {
        let result = fixture
            .worker
            .check_library(None, "test", RequestPriority::High);
        result.await.unwrap_err().to_string()
    };
    assert_eq!(scan(&fixture).await, "1 of 2 manga couldn't be checked");
    assert_eq!(fixture.announced().await, [2]);

    let error = fixture.worker.check_manga(2).await.unwrap_err();
    assert!(error.to_string().contains("no chapter list"), "{error}");

    sqlx::query("ALTER TABLE user_library RENAME TO other")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    assert!(scan(&fixture).await.contains("no such table"));
    fixture.pool.close().await;
}

#[tokio::test]
async fn saved_chapters_stay_new_until_they_are_announced() {
    let mut fixture = Fixture::new().await;
    // Nobody has the manga.
    sqlx::query("DELETE FROM user_library")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    fixture.save((1..=2).map(chapter)).await;
    fixture.save((1..=3).map(chapter)).await;
    sqlx::query("INSERT INTO user_library (user_id, manga_id) VALUES (1, 1)")
        .execute(fixture.pool.write())
        .await
        .unwrap();

    // More than the download worker could be behind before.
    fixture.save((1..=40).map(chapter)).await;
    sqlx::query("UPDATE chapter SET downloaded_path = '/4.cbz' WHERE number = 4")
        .execute(fixture.pool.write())
        .await
        .unwrap();

    // As after a restart.
    for expected in [(4..=40).collect(), vec![]] {
        assert_eq!(fixture.announced().await, expected);
        assert_eq!(
            fixture.requested_downloads().await,
            (5..=40).collect::<Vec<_>>()
        );
    }
    assert!(matches!(
        fixture.downloads.try_recv(),
        Ok(DownloadCommand::Download)
    ));

    // The worker also finds what was saved without it.
    let announced = async {
        fixture.save((1..=41).map(chapter)).await;
        let chapters = &fixture.worker.chapter_repo;
        while !chapters.get_new_chapters().await.unwrap().is_empty() {
            time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = fixture.worker.announce() => unreachable!(),
        result = time::timeout(Duration::from_secs(10), announced) => result.unwrap(),
    }
    assert_eq!(fixture.announced().await, [41]);
    assert!(fixture.requested_downloads().await.contains(&41));

    // Not all servers download new chapters.
    let auto_download = fixture.worker.auto_download.take();
    assert_eq!(fixture.update_list((1..=42).map(chapter)).await, [42]);
    assert!(!fixture.requested_downloads().await.contains(&42));

    // The manga left the last library before the announcement.
    fixture.worker.auto_download = auto_download;
    fixture.save((1..=43).map(chapter)).await;
    sqlx::query("DELETE FROM user_library")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    fixture.announced().await;
    assert!(!fixture.requested_downloads().await.contains(&43));
    fixture.pool.close().await;
}

/// Never answers.
struct Stuck;

#[async_trait::async_trait]
impl Notifier for Stuck {
    async fn send(&self, _: &str, _: &Message<'_>) -> Result<()> {
        std::future::pending().await
    }
}

/// Keeps the user, title and text of each message.
struct Recorder(tokio::sync::mpsc::UnboundedSender<[String; 3]>);

#[async_trait::async_trait]
impl Notifier for Recorder {
    async fn send(&self, key: &str, message: &Message<'_>) -> Result<()> {
        let title = message.title.unwrap_or_default();
        self.0
            .send([key, title, message.body].map(String::from))
            .unwrap();
        Ok(())
    }
}

/// A Gotify that gives the same answer to every message.
async fn gotify(status: u16, answer: Value) -> Gotify {
    let status = axum::http::StatusCode::from_u16(status).unwrap();
    let router = Router::new()
        .route(
            "/message",
            post(async |State(answer): State<(_, Json<Value>)>| answer),
        )
        .with_state((status, Json(answer)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Gotify::new(url)
}

#[tokio::test]
async fn a_channel_that_fails_does_not_hold_up_the_others_or_the_scan() {
    let mut fixture = Fixture::new().await;
    fixture.update(&[1]).await;
    sqlx::raw_sql(
        "UPDATE user SET is_admin = true, pushover_user_key = 'key', telegram_chat_id = 10,
            gotify_token = 'token';
         INSERT INTO user (id, username, password, telegram_chat_id)
         VALUES (2, 'other', 'unused', 20);
         INSERT INTO user_library (user_id, manga_id) VALUES (2, 1);",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();
    let (sender, mut sent) = tokio::sync::mpsc::unbounded_channel();
    let notifier = &mut fixture.worker.notifier;
    notifier.add_channel(Channel::Pushover, Stuck);
    notifier.add_channel(Channel::Gotify, gotify(500, json!({})).await);
    notifier.add_channel(Channel::Telegram, Recorder(sender));

    // The scan goes on before anyone is told.
    for number in 2..=3 {
        fixture.list((1..=number).map(chapter));
        fixture.worker.check_manga(1).await.unwrap();
    }
    assert!(sent.try_recv().is_err());

    let mut messages = vec![];
    tokio::select! {
        _ = async {
            while messages.len() < 4 {
                messages.push(sent.recv().await.unwrap());
            }
        } => {}
        _ = fixture.worker.announce() => unreachable!(),
    }
    messages.sort();
    let expected = [("10", 2), ("10", 3), ("20", 2), ("20", 3)].map(|(user, number)| {
        let chapter = format!("Chapter {number}");
        [user.to_string(), "Manga".into(), chapter]
    });
    assert_eq!(messages, expected);

    // Only the admin gets these.
    let notifier = &fixture.worker.notifier;
    notifier.send_to_admins("Update").await.unwrap();
    assert_eq!(sent.recv().await.unwrap(), ["10", "", "Update"]);
    assert!(sent.try_recv().is_err());
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_test_message_reports_why_it_failed() {
    let fixture = Fixture::new().await;
    for (status, answer, expected) in [
        (200, json!({ "id": 1 }), None),
        (
            401,
            json!({}),
            Some("Gotify refused the message: 401 Unauthorized"),
        ),
        (200, json!("Sign in"), Some("this isn't a Gotify server")),
    ] {
        let mut notifier = fixture.worker.notifier.clone();
        notifier.add_channel(Channel::Gotify, gotify(status, answer).await);
        notifier.add_channel(Channel::Pushover, Stuck);

        let error = async |channel| {
            let result = notifier.send(channel, "key", &Message::default()).await;
            result.err().map(|error| error.to_string())
        };
        assert_eq!(error(Channel::Gotify).await.as_deref(), expected);
        let late = error(Channel::Pushover).await.unwrap();
        assert!(late.contains("Pushover didn't answer within"), "{late}");
        let missing = error(Channel::Telegram).await.unwrap();
        assert_eq!(missing, "Telegram isn't set up on this server");
    }
    fixture.pool.close().await;
}

#[test]
fn zero_turns_checks_off_and_release_builds_check_at_most_hourly() {
    let seconds = |seconds| Some(Duration::from_secs(seconds));
    for release in [false, true] {
        assert_eq!(update_period(0, release), None);
        assert_eq!(update_period(7200, release), seconds(7200));
    }
    assert_eq!(update_period(60, false), seconds(60));
    assert_eq!(update_period(60, true), seconds(3600));
}
