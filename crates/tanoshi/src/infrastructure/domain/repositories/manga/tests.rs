use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc as blocking_mpsc},
    time::Duration,
};

use anyhow::{Result, bail};
use bytes::Bytes;
use chrono::NaiveDateTime;
use tanoshi_lib::prelude::{ChapterInfo, Extension, Input, Lang, MangaInfo, SourceInfo};
use tanoshi_vm::prelude::{ExtensionManager, Source};
use tokio::{sync::mpsc, time::timeout};

use super::MangaRepositoryImpl;
use crate::{
    domain::{
        entities::manga::Manga, repositories::manga::MangaRepository, services::manga::MangaService,
    },
    infrastructure::database::{Pool, establish_connection},
};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Reports each detail request, then holds it until the test releases it.
struct DetailExtension {
    started: mpsc::UnboundedSender<String>,
    release: Mutex<blocking_mpsc::Receiver<()>>,
}

impl Extension for DetailExtension {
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

    fn get_manga_detail(&self, path: String) -> Result<MangaInfo> {
        let _ = self.started.send(path.clone());
        // Dropping the test's sender also unblocks calls during test failure.
        let _ = self.release.lock().unwrap().recv();
        Ok(MangaInfo {
            source_id: 1,
            title: format!("Remote {path}"),
            author: vec![],
            genre: vec![],
            status: None,
            description: None,
            path,
            cover_url: "/cover".into(),
        })
    }

    fn get_popular_manga(&self, _: i64) -> Result<Vec<MangaInfo>> {
        bail!("unused test operation")
    }
    fn get_latest_manga(&self, _: i64) -> Result<Vec<MangaInfo>> {
        bail!("unused test operation")
    }
    fn search_manga(
        &self,
        _: i64,
        _: Option<String>,
        _: Option<Vec<Input>>,
    ) -> Result<Vec<MangaInfo>> {
        bail!("unused test operation")
    }
    fn get_chapters(&self, _: String) -> Result<Vec<ChapterInfo>> {
        bail!("unused test operation")
    }
    fn get_pages(&self, _: String) -> Result<Vec<String>> {
        bail!("unused test operation")
    }
    fn get_image_bytes(&self, _: String) -> Result<Bytes> {
        bail!("unused test operation")
    }
}

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    repo: MangaRepositoryImpl,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-manga-upsert-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        let repo = MangaRepositoryImpl::new(pool.clone());
        Self { dir, pool, repo }
    }

    async fn insert(&self, path: &str, title: &str) -> Manga {
        let mut manga = Manga {
            source_id: 1,
            title: title.into(),
            path: path.into(),
            cover_url: "/cover".into(),
            ..Manga::default()
        };
        self.repo.insert_manga(&mut manga).await.unwrap();
        manga
    }

    async fn service(
        &self,
    ) -> (
        Arc<MangaService<MangaRepositoryImpl>>,
        mpsc::UnboundedReceiver<String>,
        blocking_mpsc::Sender<()>,
    ) {
        let (started, requests) = mpsc::unbounded_channel();
        let (release, receiver) = blocking_mpsc::channel();
        let sources =
            ExtensionManager::new_with_options(self.dir.join("plugins"), Default::default());
        sources
            .insert(Source::from(Box::new(DetailExtension {
                started,
                release: Mutex::new(receiver),
            })))
            .await
            .unwrap();
        let service = Arc::new(MangaService::new(self.repo.clone(), sources));
        (service, requests, release)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn upsert_returns_the_existing_row_and_keeps_its_date() {
    let fixture = Fixture::new().await;
    let first = fixture.insert("/manga/a", "A").await;
    let second = fixture.insert("/manga/b", "B").await;
    assert_ne!(first.id, second.id);
    assert_ne!(first.date_added, NaiveDateTime::default());
    sqlx::query("UPDATE manga SET date_added = '2020-01-01 00:00:00' WHERE id = ?")
        .bind(first.id)
        .execute(fixture.pool.write())
        .await
        .unwrap();

    let updated = fixture.insert("/manga/a", "A renamed").await;

    assert_eq!(updated.id, first.id);
    assert_eq!(updated.date_added.to_string(), "2020-01-01 00:00:00");
    let stored = fixture.repo.get_manga_by_id(first.id).await.unwrap();
    assert_eq!(stored.title, "A renamed");
    assert_eq!(stored.date_added, updated.date_added);
    fixture.pool.close().await;
}

#[tokio::test]
async fn simultaneous_first_visits_resolve_to_the_same_manga() {
    let fixture = Fixture::new().await;
    let (service, mut requests, release) = fixture.service().await;
    let visits = [(); 2].map(|()| {
        let service = service.clone();
        tokio::spawn(async move { service.fetch_manga_by_source_path(1, "/shared").await })
    });
    // Both visits have missed the lookup once both reach the source.
    for _ in 0..2 {
        let path = timeout(TIMEOUT, requests.recv()).await.unwrap();
        assert_eq!(path.as_deref(), Some("/shared"));
    }

    release.send(()).unwrap();
    let saved = timeout(TIMEOUT, async {
        loop {
            let saved = fixture.repo.get_manga_by_source_path(1, "/shared").await;
            if let Ok(Some(manga)) = saved {
                return manga;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // Another title becomes the connection's most recent insert.
    let other = fixture.insert("/other", "Other").await;
    assert_ne!(other.id, saved.id);
    release.send(()).unwrap();

    for visit in visits {
        let manga = timeout(TIMEOUT, visit).await.unwrap().unwrap().unwrap();
        assert_eq!(manga.id, saved.id);
        assert_eq!(manga.date_added, saved.date_added);
    }
    fixture.pool.close().await;
}

#[tokio::test]
async fn database_errors_reach_the_caller_without_a_source_request() {
    let fixture = Fixture::new().await;
    fixture.insert("/manga/a", "A").await;
    let (service, mut requests, release) = fixture.service().await;
    // Let an unwanted request finish so this fails instead of hanging.
    release.send(()).unwrap();
    fixture.pool.read().close().await;

    let result = timeout(TIMEOUT, service.fetch_manga_by_source_path(1, "/manga/a"))
        .await
        .unwrap();

    assert!(result.is_err(), "lookup hid the database error: {result:?}");
    assert!(requests.try_recv().is_err(), "the source was contacted");
    fixture.pool.close().await;
}
