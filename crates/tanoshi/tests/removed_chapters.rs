//! What the web app receives for the chapters of a manga, and for those a source
//! no longer lists.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::Result;
use async_graphql::{Request, Response, Variables};
use bytes::Bytes;
use serde_json::{Value, json};
use tanoshi::{
    application::worker::{
        downloads,
        updates::{ChapterUpdateCommand, ChapterUpdateCommandReceiver},
    },
    domain::{
        repositories::library::LibraryRepository,
        services::{
            chapter::ChapterService, download::DownloadService, history::HistoryService,
            image::ImageService, library::LibraryService, manga::MangaService,
            source::SourceService, tracker::TrackerService,
        },
    },
    infrastructure::{
        auth::Claims,
        config::Config,
        database::{Pool, establish_connection},
        domain::repositories::{
            chapter::ChapterRepositoryImpl, download::DownloadRepositoryImpl,
            history::HistoryRepositoryImpl, image::ImageRepositoryImpl,
            image_cache::ImageCacheRepositoryImpl, library::LibraryRepositoryImpl,
            manga::MangaRepositoryImpl, source::SourceRepositoryImpl,
            tracker::TrackerRepositoryImpl,
        },
    },
    presentation::graphql::schema::{DatabaseLoader, SchemaBuilder, TanoshiSchema},
};
use tanoshi_lib::prelude::{ChapterInfo, Extension, Input, Lang, MangaInfo, SourceInfo};
use tanoshi_vm::prelude::{ExtensionManager, Source};

const DETAIL: &str = include_str!("../../tanoshi-schema/graphql/fetch_manga_detail.graphql");
const HISTORY: &str = include_str!("../../tanoshi-schema/graphql/fetch_histories.graphql");
const REFRESH: &str = include_str!("../../tanoshi-schema/graphql/refresh_chapters.graphql");
const MIGRATE: &str = include_str!("../../tanoshi-schema/graphql/migrate_manga.graphql");
const UPDATES: &str = include_str!("../../tanoshi-schema/graphql/fetch_recent_updates.graphql");

/// Chapters 2 and 4 to 6 are removed: 2 was read by user 1, 4 is downloaded,
/// 5 is half read by user 1 and 6 was never read. Chapter 7 relists 5.
const SEED: &str = "
INSERT INTO user (id, username, password) VALUES (1, 'reader', 'unused'), (2, 'other', 'unused');
INSERT INTO manga (id, source_id, title, author, genre, path, cover_url, date_added) VALUES
    (1, 1, 'Manga', '[]', '[]', '/manga', 'https://example.test/cover.jpg', CURRENT_TIMESTAMP),
    (2, 1, 'Destination', '[]', '[]', '/destination', 'https://example.test/cover.jpg', CURRENT_TIMESTAMP);
INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added, downloaded_path, removed_at) VALUES
    (1, 1, 1, 'One', '/1', 1, '2026-01-01 00:00:00', CURRENT_TIMESTAMP, NULL, NULL),
    (2, 1, 1, 'Two', '/2', 2, '2026-01-02 00:00:00', CURRENT_TIMESTAMP, NULL, CURRENT_TIMESTAMP),
    (4, 1, 1, 'Four', '/4', 4, '2026-01-04 00:00:00', CURRENT_TIMESTAMP, '/missing.cbz', CURRENT_TIMESTAMP),
    (5, 1, 1, 'Five', '/5', 5, '2026-01-05 00:00:00', CURRENT_TIMESTAMP, NULL, CURRENT_TIMESTAMP),
    (6, 1, 1, 'Six', '/6', 6, '2026-01-06 00:00:00', CURRENT_TIMESTAMP, NULL, CURRENT_TIMESTAMP),
    (7, 1, 1, 'Five renamed', '/7', 5, '2026-01-07 00:00:00', CURRENT_TIMESTAMP, NULL, NULL),
    (20, 1, 2, 'Five', '/20', 5, '2026-01-01 00:00:00', CURRENT_TIMESTAMP, NULL, CURRENT_TIMESTAMP),
    (21, 1, 2, 'Five', '/21', 5, '2026-01-01 00:00:00', CURRENT_TIMESTAMP, NULL, NULL);
INSERT INTO user_library (user_id, manga_id) VALUES (1, 1), (2, 1);
INSERT INTO user_history (user_id, chapter_id, last_page, read_at, is_complete) VALUES
    (1, 2, 9, '2026-02-01 00:00:00', true),
    (1, 5, 3, '2026-02-02 00:00:00', false);
";

struct TestExtension(Arc<AtomicUsize>);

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
    fn get_manga_detail(&self, path: String) -> Result<MangaInfo> {
        Ok(MangaInfo {
            source_id: 1,
            title: "New title".into(),
            author: vec![],
            genre: vec![],
            status: None,
            description: None,
            path,
            cover_url: "https://example.test/cover.jpg".into(),
        })
    }
    fn get_chapters(&self, path: String) -> Result<Vec<ChapterInfo>> {
        anyhow::ensure!(path != "/manga", "the source is down");
        if path == "/empty" {
            return Ok(vec![]);
        }
        assert_eq!(path, "/destination");
        Ok(vec![ChapterInfo {
            source_id: 1,
            title: "Five".into(),
            path: "/21".into(),
            number: 5.0,
            scanlator: None,
            uploaded: 1_767_225_600,
        }])
    }
    fn get_pages(&self, _: String) -> Result<Vec<String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(vec!["https://example.test/1.jpg".into()])
    }
    fn get_image_bytes(&self, _: String) -> Result<Bytes> {
        unreachable!()
    }
}

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    schema: TanoshiSchema,
    page_requests: Arc<AtomicUsize>,
    /// Stands in for the worker, which is busy unless a test receives from it.
    updates: ChapterUpdateCommandReceiver,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-removed-chapters-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::raw_sql(SEED).execute(pool.write()).await.unwrap();

        let page_requests = Arc::new(AtomicUsize::new(0));
        let ext = ExtensionManager::new(dir.join("plugins"));
        ext.insert(Source::from(Box::new(TestExtension(page_requests.clone()))))
            .await
            .unwrap();
        let chapters = ChapterRepositoryImpl::new(pool.clone());
        let history = HistoryRepositoryImpl::new(pool.clone());
        let library = LibraryRepositoryImpl::new(pool.clone());
        let manga = MangaRepositoryImpl::new(pool.clone());
        let tracker = TrackerRepositoryImpl::new(pool.clone(), None, None);
        let download = DownloadRepositoryImpl::new(pool.clone());
        let (download_sender, _) = downloads::channel();
        let (update_sender, updates) = flume::bounded(0);
        let mut config = Config::default();
        config.secret = "removed-test-key".into();
        let schema = SchemaBuilder::new()
            .data(config)
            .data(ChapterService::new(chapters.clone(), ext.clone()))
            .data(HistoryService::new(chapters, history.clone()))
            .data(MangaService::new(manga.clone(), ext.clone()))
            .data(TrackerService::new(tracker.clone()))
            .data(SourceService::new(SourceRepositoryImpl::new(ext.clone())))
            .data(LibraryService::new(library.clone()))
            .data(ImageService::new(
                ImageRepositoryImpl::new(ext.clone()),
                ImageCacheRepositoryImpl::new(dir.join("cache")),
            ))
            .data(DownloadService::new(download.clone(), download_sender))
            .loader(DatabaseLoader::new(
                history, library, manga, tracker, download,
            ))
            .data(ext)
            .data(update_sender)
            .build();
        Self {
            dir,
            pool,
            schema,
            page_requests,
            updates,
        }
    }

    async fn execute(&self, user_id: i64, query: &str, variables: Value) -> Response {
        self.schema
            .execute(
                Request::new(query)
                    .variables(Variables::from_json(variables))
                    .data(Claims {
                        sub: user_id,
                        account_id: user_id,
                        username: "reader".into(),
                        is_admin: false,
                        exp: usize::MAX,
                    }),
            )
            .await
    }

    async fn query(&self, user_id: i64, query: &str, variables: Value) -> Value {
        let response = self.execute(user_id, query, variables).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        response.data.into_json().unwrap()
    }

    async fn detail(&self, user_id: i64) -> Value {
        self.query(user_id, DETAIL, json!({"id": 1, "refresh": false}))
            .await["manga"]
            .take()
    }
}

/// `(id, isRemoved, downloaded)` in ID order.
fn chapters(detail: &Value) -> Vec<(i64, bool, bool)> {
    let mut chapters: Vec<_> = detail["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| {
            (
                chapter["id"].as_i64().unwrap(),
                chapter["isRemoved"].as_bool().unwrap(),
                !chapter["downloadedPath"].is_null(),
            )
        })
        .collect();
    chapters.sort_unstable();
    chapters
}

#[tokio::test]
async fn the_chapter_list_marks_removed_chapters_for_each_user() {
    let fixture = Fixture::new().await;

    let detail = fixture.detail(1).await;
    assert_eq!(
        chapters(&detail),
        [
            (1, false, false),
            (2, true, false),
            (4, true, true),
            (5, true, false),
            (7, false, false),
        ]
    );
    // Chapter 5 was in progress, so reading resumes at its replacement.
    assert_eq!(detail["nextChapter"]["id"], 7);

    let detail = fixture.detail(2).await;
    assert_eq!(
        chapters(&detail),
        [(1, false, false), (4, true, true), (7, false, false)]
    );
    assert_eq!(detail["nextChapter"]["id"], 1);
    fixture.pool.close().await;
}

#[tokio::test]
async fn reading_history_says_when_a_chapter_cannot_be_opened() {
    let fixture = Fixture::new().await;
    let unavailable = async || {
        let page = fixture.query(1, HISTORY, json!({"first": 10})).await;
        let node = &page["recentChapters"]["edges"][0]["node"];
        assert_eq!(node["chapterId"], 5);
        node["isUnavailable"].as_bool().unwrap()
    };
    assert!(unavailable().await);

    sqlx::query("UPDATE chapter SET downloaded_path = '/5.cbz' WHERE id = 5")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    assert!(!unavailable().await);

    sqlx::query("UPDATE chapter SET downloaded_path = NULL, removed_at = NULL WHERE id = 5")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    assert!(!unavailable().await);
    fixture.pool.close().await;
}

#[tokio::test]
async fn updates_and_unread_counts_ignore_unreadable_chapters() {
    let fixture = Fixture::new().await;
    let page = fixture.query(1, UPDATES, json!({"first": 10})).await;
    let ids: Vec<_> = page["recentUpdates"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["chapterId"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [7, 4, 1]);

    let library = fixture
        .query(1, "{ library { unreadChapterCount } }", json!({}))
        .await;
    assert_eq!(library["library"][0]["unreadChapterCount"], 3);
    fixture.pool.close().await;
}

#[tokio::test]
async fn opening_an_unavailable_chapter_fails_without_asking_the_source() {
    let fixture = Fixture::new().await;
    let pages = async |id: i64| {
        let query = format!("{{ chapter(id: {id}) {{ pages }} }}");
        fixture.execute(1, &query, json!({})).await
    };
    let response = pages(5).await;
    assert!(
        response.errors[0]
            .message
            .contains("no longer available from its source"),
        "{:?}",
        response.errors
    );
    assert_eq!(fixture.page_requests.load(Ordering::SeqCst), 0);

    assert!(pages(7).await.errors.is_empty());
    assert_eq!(fixture.page_requests.load(Ordering::SeqCst), 1);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_missing_or_damaged_download_says_what_to_do() {
    let fixture = Fixture::new().await;
    let archive = fixture.dir.join("moved.cbz");
    sqlx::query("UPDATE chapter SET downloaded_path = ? WHERE id IN (4, 7)")
        .bind(archive.to_str().unwrap())
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let pages = async |id: i64| {
        let query = format!("{{ chapter(id: {id}) {{ pages }} }}");
        let mut response = fixture.execute(1, &query, json!({})).await;
        response.errors.pop().map(|error| error.message)
    };
    let empty_zip = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
    for file in [None, Some(&b"damaged"[..]), Some(empty_zip)] {
        if let Some(data) = file {
            fs::write(&archive, data).unwrap();
        }
        let error = pages(7).await.unwrap();
        assert!(error.ends_with("download this chapter again"), "{error}");
        // The source can't provide a removed chapter again.
        let error = pages(4).await.unwrap();
        assert!(
            error.ends_with("no longer available from its source"),
            "{error}"
        );
    }
    assert_eq!(fixture.page_requests.load(Ordering::SeqCst), 0);

    // Putting the file back is enough.
    fs::copy(
        "../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz",
        &archive,
    )
    .unwrap();
    assert_eq!(pages(7).await, None);
    assert_eq!(pages(4).await, None);
    fixture.pool.close().await;
}

#[tokio::test]
async fn pages_of_a_downloaded_chapter_are_read_from_its_archive() {
    let fixture = Fixture::new().await;
    let archive = fixture.dir.join("5.cbz");
    fs::copy(
        "../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz",
        &archive,
    )
    .unwrap();
    sqlx::query("UPDATE chapter SET downloaded_path = ? WHERE id = 5")
        .bind(archive.display().to_string())
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let data = fixture
        .query(1, "{ chapter(id: 5) { pages source { id } } }", json!({}))
        .await;
    let chapter = &data["chapter"];
    let source_id = chapter["source"]["id"].as_i64().unwrap();
    let pages = chapter["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 36);

    // The source is not installed here, as it has no part in this.
    let images = ImageService::new(
        ImageRepositoryImpl::new(ExtensionManager::new(&fixture.dir)),
        ImageCacheRepositoryImpl::new(&fixture.dir),
    );
    let secret = "removed-test-key";
    let image = images
        .fetch_image(secret, pages[0].as_str().unwrap(), source_id)
        .await
        .unwrap();
    assert_eq!(image.content_type, "image/jpeg");
    assert!(image.data.starts_with(&[0xff, 0xd8]));
    // A source can't pass off the same file as one of its images.
    let path = archive.join("SPA00401.JPG").display().to_string();
    let link = images.link(secret, source_id, &path).unwrap();
    assert!(images.fetch_image(secret, &link, source_id).await.is_err());
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_migrated_manga_leaves_the_library_but_keeps_its_history() {
    let fixture = Fixture::new().await;
    let before = fixture.detail(1).await;
    let other_user = fixture.detail(2).await;

    LibraryRepositoryImpl::new(fixture.pool.clone())
        .migrate_manga(1, 1, 2)
        .await
        .unwrap();

    let after = fixture.detail(1).await;
    assert_eq!(before["isFavorite"], true);
    assert_eq!(after["isFavorite"], false);
    assert_eq!(after["chapters"], before["chapters"]);
    assert_eq!(fixture.detail(2).await, other_user);
    fixture.pool.close().await;
}

#[tokio::test]
async fn migrating_reports_how_much_of_the_reading_matched() {
    let fixture = Fixture::new().await;
    let data = fixture
        .query(
            1,
            MIGRATE,
            json!({"mangaId": 1, "toSourceId": 1, "toPath": "/destination"}),
        )
        .await;
    assert_eq!(
        data["migrateManga"],
        json!({"mangaId": 2, "readChapters": 2, "matchedChapters": 1, "ambiguousChapters": 0, "replacedTrackers": []})
    );
    fixture.pool.close().await;
}

#[tokio::test]
async fn cached_chapters_do_not_mask_an_empty_migration_destination() {
    let fixture = Fixture::new().await;
    sqlx::query("UPDATE manga SET path = '/empty' WHERE id = 2")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let response = fixture
        .execute(
            1,
            MIGRATE,
            json!({"mangaId": 1, "toSourceId": 1, "toPath": "/empty"}),
        )
        .await;
    assert!(response.errors[0].message.contains("no chapters"));
    assert_eq!(fixture.detail(1).await["isFavorite"], true);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_refreshed_page_shows_the_chapters_that_were_saved() {
    let fixture = Fixture::new().await;
    let worker = async {
        let command = fixture.updates.recv_async().await.unwrap();
        let ChapterUpdateCommand::Manga(1, done) = command else {
            panic!("{command}");
        };
        done.send(Ok(())).unwrap();
    };
    let refresh = async {
        // The worker must wait for the command first.
        tokio::task::yield_now().await;
        let variables = json!({"mangaId": 1, "wait": true});
        fixture.query(1, REFRESH, variables).await;
    };
    tokio::join!(worker, refresh);

    // The source would fail if it had to list the chapters again.
    let variables = json!({"id": 1, "refresh": true});
    let detail = fixture.query(1, DETAIL, variables).await["manga"].take();
    assert_eq!(detail["title"], "New title");
    assert_eq!(chapters(&detail), chapters(&fixture.detail(1).await));
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_manga_can_be_refreshed_while_the_worker_is_busy() {
    let fixture = Fixture::new().await;
    sqlx::query("DELETE FROM chapter WHERE id = 21")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let refresh = async |manga_id: Option<i64>| {
        let variables = json!({"mangaId": manga_id, "wait": true});
        let mut response = fixture.execute(1, REFRESH, variables).await;
        response.errors.pop().map(|error| error.message)
    };

    assert_eq!(refresh(Some(2)).await, None);
    let path: String =
        sqlx::query_scalar("SELECT path FROM chapter WHERE manga_id = 2 AND removed_at IS NULL")
            .fetch_one(fixture.pool.read())
            .await
            .unwrap();
    assert_eq!(path, "/21");

    let error = refresh(Some(1)).await.unwrap();
    assert!(error.contains("the source is down"), "{error}");
    let error = refresh(None).await.unwrap();
    assert!(error.contains("try again later"), "{error}");
    fixture.pool.close().await;
}
