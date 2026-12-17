//! Actions on more items than SQLite accepts parameters in a query.

use std::{fs, path::PathBuf};

use tanoshi::{
    domain::{
        entities::download::DownloadQueue,
        repositories::{
            download::DownloadRepository, history::HistoryRepository, library::LibraryRepository,
            manga::MangaRepository, tracker::TrackerRepository,
        },
    },
    infrastructure::{
        database::{Pool, establish_connection},
        domain::repositories::{
            download::DownloadRepositoryImpl, history::HistoryRepositoryImpl,
            library::LibraryRepositoryImpl, manga::MangaRepositoryImpl,
            tracker::TrackerRepositoryImpl,
        },
    },
};

/// SQLite accepts 32766 parameters.
const ITEMS: i64 = 33_000;

struct Fixture {
    dir: PathBuf,
    pool: Pool,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    /// Every manga is in the library, and has one chapter with its own ID.
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("tanoshi-bulk-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO user (id, username, password) VALUES (1, 'reader', 'unused');
             INSERT INTO tracker_credential
                (user_id, tracker, token_type, access_token, refresh_token, expires_in)
             VALUES (1, 'anilist', '', '', '', 0);",
        )
        .execute(pool.write())
        .await
        .unwrap();
        for query in [
            "INSERT INTO manga (id, source_id, title, path, cover_url, date_added)
             SELECT value, 1, 'Manga', '/manga/' || value, '', CURRENT_TIMESTAMP
             FROM generate_series",
            "INSERT INTO chapter
                (id, source_id, manga_id, title, path, number, uploaded, date_added)
             SELECT value, 1, value, 'Chapter', '/chapter/' || value, 1, CURRENT_TIMESTAMP,
                CURRENT_TIMESTAMP
             FROM generate_series",
            "INSERT INTO user_library (user_id, manga_id) SELECT 1, value FROM generate_series",
        ] {
            let series = "WITH RECURSIVE generate_series(value) AS
                (SELECT 1 UNION ALL SELECT value + 1 FROM generate_series WHERE value < ?)";
            sqlx::query(sqlx::AssertSqlSafe(format!("{series} {query}")))
                .bind(ITEMS)
                .execute(pool.write())
                .await
                .unwrap();
        }
        Self { dir, pool }
    }

    async fn completed(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM user_history WHERE is_complete")
            .fetch_one(self.pool.read())
            .await
            .unwrap()
    }

    async fn queued_pages(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT url FROM download_queue ORDER BY rank")
            .fetch_all(self.pool.read())
            .await
            .unwrap()
    }
}

fn pages(chapter_id: i64, urls: &[String]) -> Vec<DownloadQueue> {
    let pages = urls.iter().enumerate().map(|(rank, url)| DownloadQueue {
        id: 0,
        source_id: 1,
        source_name: "Source".into(),
        manga_id: chapter_id,
        manga_title: "Manga".into(),
        chapter_id,
        chapter_title: "Chapter".into(),
        rank: rank as i64,
        url: url.clone(),
        priority: 0,
        date_added: Default::default(),
        failures: 0,
    });
    pages.collect()
}

#[tokio::test]
async fn any_number_of_chapters_can_be_marked_as_read() {
    let fixture = Fixture::new().await;
    let history = HistoryRepositoryImpl::new(fixture.pool.clone());
    let mut ids: Vec<i64> = (1..=ITEMS).collect();

    // One chapter that doesn't exist leaves all of them as they were.
    ids.push(ITEMS + 1);
    let marked = history.insert_history_chapters_as_completed(1, &ids).await;
    marked.unwrap_err();
    assert_eq!(fixture.completed().await, 0);

    ids.pop();
    let marked = history.insert_history_chapters_as_completed(1, &ids).await;
    marked.unwrap();
    assert_eq!(fixture.completed().await, ITEMS);

    let chapters = history.get_history_chapters_by_chapter_ids(1, &ids).await;
    assert_eq!(chapters.unwrap().len(), ids.len());
    let read_at = history.get_last_read_at_by_manga_ids(1, &ids).await;
    assert_eq!(read_at.unwrap().len(), ids.len());

    history
        .delete_chapters_from_history(1, &ids[1..])
        .await
        .unwrap();
    assert_eq!(fixture.completed().await, 1);
    let unread = history.get_unread_chapters_by_manga_ids(1, &ids).await;
    assert_eq!(unread.unwrap().len(), ids.len() - 1);
    fixture.pool.close().await;
}

#[tokio::test]
async fn any_number_of_manga_can_be_looked_up() {
    let fixture = Fixture::new().await;
    let ids: Vec<i64> = (1..=ITEMS).collect();
    let paths: Vec<String> = ids.iter().map(|id| format!("/manga/{id}")).collect();

    let manga = MangaRepositoryImpl::new(fixture.pool.clone());
    let found = manga.get_manga_by_ids(&ids).await.unwrap();
    assert_eq!(found.len(), ids.len());
    let library = LibraryRepositoryImpl::new(fixture.pool.clone());
    let found = library.get_favorite_manga_ids(1, &ids).await.unwrap();
    assert_eq!(found.len(), ids.len());
    let found = library.get_favorite_manga_paths(1, 1, &paths).await;
    assert_eq!(found.unwrap().len(), ids.len());
    let tracker = TrackerRepositoryImpl::new(fixture.pool.clone(), None, None);
    let found = tracker.get_tracked_manga_id_by_manga_ids(1, &ids).await;
    assert_eq!(found.unwrap().len(), ids.len());
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_chapter_with_any_number_of_pages_can_be_queued() {
    let fixture = Fixture::new().await;
    let downloads = DownloadRepositoryImpl::new(fixture.pool.clone());
    let ids: Vec<i64> = (1..=ITEMS).collect();
    assert_eq!(downloads.request_chapters(&ids).await.unwrap(), ids);

    let old = ["/old".to_string()];
    let queued = downloads.insert_download_queue(1, &pages(1, &old)).await;
    queued.unwrap();
    // As when the pages are looked up again.
    sqlx::query("INSERT INTO download_request (chapter_id, retry_at) VALUES (1, 0)")
        .execute(fixture.pool.write())
        .await
        .unwrap();

    // A page that can't be saved leaves the earlier ones and the request.
    let urls: Vec<String> = (0..4_000).map(|page| format!("/page/{page}")).collect();
    sqlx::raw_sql(
        "CREATE TRIGGER refuse BEFORE INSERT ON download_queue WHEN NEW.rank = 3999
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();
    let queued = downloads.insert_download_queue(1, &pages(1, &urls)).await;
    let error = queued.unwrap_err().to_string();
    assert!(error.contains("refused"), "{error}");
    assert_eq!(fixture.queued_pages().await, old);

    sqlx::raw_sql("DROP TRIGGER refuse")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let queued = downloads.insert_download_queue(1, &pages(1, &urls)).await;
    queued.unwrap();
    assert_eq!(fixture.queued_pages().await, urls);

    // The chapter in the queue and those that are still requested.
    let queue = downloads.get_download_queue(&ids).await.unwrap();
    assert_eq!(queue.len(), ids.len());
    assert_eq!(queue[0].total, 4_000);
    fixture.pool.close().await;
}
