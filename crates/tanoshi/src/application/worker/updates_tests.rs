use super::*;
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use bytes::Bytes;
use tanoshi_lib::prelude::{ChapterInfo, Extension, Input, Lang, MangaInfo, SourceInfo};
use tanoshi_vm::prelude::Source;

use crate::infrastructure::{
    database::{Pool, establish_connection},
    domain::repositories::{
        chapter::ChapterRepositoryImpl, library::LibraryRepositoryImpl, manga::MangaRepositoryImpl,
    },
    notification,
};

/// Lists whichever chapter numbers the test sets.
struct TestExtension(Arc<Mutex<Vec<i64>>>);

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
    fn get_chapters(&self, _: String) -> Result<Vec<ChapterInfo>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|&number| ChapterInfo {
                source_id: 1,
                title: format!("Chapter {number}"),
                path: format!("/chapter/{number}"),
                number: number as f64,
                scanlator: None,
                uploaded: 1_700_000_000 + number * 86_400,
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
    listed: Arc<Mutex<Vec<i64>>>,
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

        let listed = Arc::new(Mutex::new(vec![1, 2, 3]));
        let extensions = ExtensionManager::new(dir.join("plugins"));
        extensions
            .insert(Source::from(Box::new(TestExtension(listed.clone()))))
            .await
            .unwrap();
        let (broadcast_tx, updates) = tokio::sync::broadcast::channel(100);
        let (worker, _) = UpdatesWorker::new(
            0,
            1,
            LibraryRepositoryImpl::new(pool.clone()),
            MangaRepositoryImpl::new(pool.clone()),
            ChapterRepositoryImpl::new(pool.clone()),
            extensions,
            notification::Builder::new(UserRepositoryImpl::new(pool.clone())).finish(),
            String::new(),
            broadcast_tx,
            dir.join("cache"),
        );
        Self {
            dir,
            pool,
            worker,
            updates,
            listed,
        }
    }

    /// Runs a library update and returns the chapter numbers it announced.
    async fn update(&mut self, listed: &[i64]) -> Vec<i64> {
        *self.listed.lock().unwrap() = listed.to_vec();
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        self.worker.start_chapter_update_queue_all(tx);
        self.worker
            .check_chapter_update(rx, "test", RequestPriority::High)
            .await
            .unwrap();
        let mut announced = vec![];
        while let Ok(update) = self.updates.try_recv() {
            announced.push(update.chapter.number as i64);
        }
        announced.sort_unstable();
        announced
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
    // The library scan skips manga without chapters, so load the first list.
    let manga = fixture.worker.manga_repo.get_manga_by_id(1).await.unwrap();
    fixture
        .worker
        .check_manga_update(manga, RequestPriority::High)
        .await
        .unwrap();
    while fixture.updates.try_recv().is_ok() {}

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

    // Refreshing a single manga announces everything that is still listed.
    let manga = fixture.worker.manga_repo.get_manga_by_id(1).await.unwrap();
    *fixture.listed.lock().unwrap() = vec![1, 2];
    fixture
        .worker
        .check_manga_update(manga, RequestPriority::High)
        .await
        .unwrap();
    while let Ok(update) = fixture.updates.try_recv() {
        assert_ne!(update.chapter.number, 3.0);
    }

    // Chapter 3 is the newest one, yet returning does not make it new again.
    assert_eq!(fixture.update(&[1, 2, 3, 4]).await, [4]);
    assert!(fixture.removed().await.is_empty());
    assert_eq!(kept(fixture.pool.clone()).await, original);
    fixture.pool.close().await;
}
