use super::*;
use bytes::Bytes;
use std::{
    cell::Cell,
    future::Future,
    io::Read,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tanoshi_lib::prelude::{ChapterInfo, Extension, Input, Lang, MangaInfo, SourceInfo};
use tanoshi_vm::prelude::Source;

use crate::domain::{entities::download::DownloadRequest, services::download::DownloadService};
use crate::infrastructure::{
    database::{Pool, establish_connection},
    domain::repositories::{
        chapter::ChapterRepositoryImpl, download::DownloadRepositoryImpl,
        manga::MangaRepositoryImpl,
    },
    notification::Notification,
};

type Worker = DownloadWorker<ChapterRepositoryImpl, DownloadRepositoryImpl, MangaRepositoryImpl>;

fn pixel(format: image::ImageFormat) -> Vec<u8> {
    let mut file = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut file, format)
        .unwrap();
    file.into_inner()
}

/// A real GIF with the test's page identifier appended.
fn image(content: &str) -> Bytes {
    static GIF: std::sync::LazyLock<Vec<u8>> =
        std::sync::LazyLock::new(|| pixel(image::ImageFormat::Gif));
    Bytes::from([GIF.as_slice(), content.as_bytes()].concat())
}

fn page_text(zip: &mut ZipArchive<File>, index: usize) -> String {
    let mut page = Vec::new();
    zip.by_index(index).unwrap().read_to_end(&mut page).unwrap();
    String::from_utf8(page.strip_prefix(image("").as_ref()).unwrap().to_vec()).unwrap()
}

type ImageHandler = Arc<dyn Fn(String) -> Result<Bytes> + Send + Sync>;

struct PausedWrite {
    path: PathBuf,
    started: tokio::sync::mpsc::UnboundedSender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

static PAUSED_WRITES: Mutex<Vec<PausedWrite>> = Mutex::new(Vec::new());

pub(super) fn before_archive_write(path: &Path) {
    let pause = {
        let mut writes = PAUSED_WRITES.lock().unwrap();
        writes
            .iter()
            .position(|write| write.path == path)
            .map(|index| writes.swap_remove(index))
    };
    if let Some(pause) = pause {
        let _ = pause.started.send(());
        let _ = pause.release.recv();
    }
}

struct TestExtension(ImageHandler, Vec<String>, i64);

impl Extension for TestExtension {
    fn get_source_info(&self) -> SourceInfo {
        SourceInfo {
            id: self.2,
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
        unreachable!()
    }
    fn get_pages(&self, path: String) -> Result<Vec<String>> {
        let is_available = self.1 != ["unavailable"] && path != "/broken";
        anyhow::ensure!(is_available, "injected page list failure");
        let listing = rand::random::<u64>().to_string();
        let pages = self.1.iter();
        Ok(pages
            .map(|page| {
                page.replace("{chapter}", &path)
                    .replace("{listing}", &listing)
            })
            .collect())
    }
    fn get_image_bytes(&self, url: String) -> Result<Bytes> {
        self.0(url)
    }
}

async fn request(pool: &Pool, chapter_id: i64) {
    sqlx::query("INSERT OR IGNORE INTO download_request (chapter_id) VALUES (?)")
        .bind(chapter_id)
        .execute(pool.write())
        .await
        .unwrap();
}

/// Queues a chapter as if its download was requested.
async fn queue_chapter(fixture: &Fixture, worker: &mut Worker, id: i64) -> Result<()> {
    request(&fixture.pool, id).await;
    let chapter = worker.chapter_repo.get_chapter_by_id(id).await?;
    worker.insert_to_queue(&chapter).await
}

/// The next page fails. Unlike `download`, this doesn't put off its chapter.
async fn fail_page(worker: &mut Worker) -> anyhow::Error {
    let page = worker.download_repo.get_single_download_queue().await;
    let page = page.unwrap().unwrap();
    worker.download_page(&page).await.unwrap_err()
}

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    repo: DownloadRepositoryImpl,
    calls: Arc<Mutex<Vec<String>>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-download-test-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        for id in 1..=2 {
            sqlx::query("INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added) VALUES (?, 1, 1, 'Chapter', ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
                .bind(id).bind(format!("/chapter/{id}")).bind(id)
                .execute(pool.write()).await.unwrap();
        }
        let repo = DownloadRepositoryImpl::new(pool.clone());
        let date_added = Utc::now().naive_utc();
        for (chapter_id, pages) in [(1, 2), (2, 1)] {
            let mut queue = vec![];
            for rank in 0..pages {
                queue.push(DownloadQueue {
                    id: 0,
                    source_id: 1,
                    source_name: "Test source".into(),
                    manga_id: 1,
                    manga_title: "Manga".into(),
                    chapter_id,
                    chapter_title: format!("Chapter {chapter_id}"),
                    rank,
                    url: format!("https://example.test/{chapter_id}/{rank}.jpg"),
                    priority: chapter_id + 10,
                    date_added,
                    failures: 0,
                });
            }
            request(&pool, chapter_id).await;
            repo.insert_download_queue(chapter_id, &queue)
                .await
                .unwrap();
        }
        Self {
            dir,
            pool,
            repo,
            calls: Arc::default(),
        }
    }

    async fn worker(&self, handler: Option<ImageHandler>) -> (Worker, DownloadSender) {
        self.worker_with_pages(handler, vec![]).await
    }

    async fn worker_with_pages(
        &self,
        handler: Option<ImageHandler>,
        pages: Vec<String>,
    ) -> (Worker, DownloadSender) {
        self.worker_with_options(handler, pages, Default::default())
            .await
    }

    async fn worker_with_options(
        &self,
        handler: Option<ImageHandler>,
        pages: Vec<String>,
        options: tanoshi_vm::extension::ExtensionManagerOptions,
    ) -> (Worker, DownloadSender) {
        let ext = ExtensionManager::new_with_options(self.dir.join("plugins"), options);
        let calls = self.calls.clone();
        ext.insert(Source::from(Box::new(TestExtension(
            Arc::new(move |url| {
                calls.lock().unwrap().push(url.clone());
                if let Some(handler) = &handler {
                    handler(url)
                } else {
                    Ok(image(&url))
                }
            }),
            pages,
            1,
        ))))
        .await
        .unwrap();
        let (tx, rx) = channel();
        let worker = DownloadWorker::new(
            &self.dir,
            ChapterRepositoryImpl::new(self.pool.clone()),
            MangaRepositoryImpl::new(self.pool.clone()),
            self.repo.clone(),
            ext,
            Notification::new(UserRepositoryImpl::new(self.pool.clone()), None),
            rx,
        );
        (worker, tx)
    }

    fn archive_path(&self, chapter: i64, temporary: bool) -> PathBuf {
        self.dir.join("Test source").join("Manga").join(format!(
            "Chapter {chapter} [{chapter}]{}.cbz",
            if temporary { ".temp" } else { "" }
        ))
    }

    fn write_archive(&self, chapter: i64, pages: usize, temporary: bool) {
        self.write_archive_with_options(chapter, pages, temporary, SimpleFileOptions::default());
    }

    fn write_archive_with_options(
        &self,
        chapter: i64,
        pages: usize,
        temporary: bool,
        options: SimpleFileOptions,
    ) {
        let path = self.archive_path(chapter, temporary);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        for rank in 0..pages {
            zip.start_file(format!("{rank:04}_{rank}.jpg"), options)
                .unwrap();
            zip.write_all(&image(&format!(
                "https://example.test/{chapter}/{rank}.jpg"
            )))
            .unwrap();
        }
        zip.finish().unwrap();
    }

    fn corrupt_archive_page(&self, chapter: i64, temporary: bool) {
        let path = self.archive_path(chapter, temporary);
        let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let start = zip.by_index(0).unwrap().data_start().unwrap() as usize;
        drop(zip);
        let mut data = fs::read(&path).unwrap();
        data[start] ^= 0xff;
        fs::write(&path, data).unwrap();

        // The directory and entry names survive, but reading the page fails.
        let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
        assert!(
            zip.by_index(0)
                .unwrap()
                .read_to_end(&mut Vec::new())
                .is_err()
        );
    }

    async fn mark_pages(&self, chapter: i64, pages: i64) {
        sqlx::query(
            "UPDATE download_queue SET downloaded = true WHERE chapter_id = ? AND rank < ?",
        )
        .bind(chapter)
        .bind(pages)
        .execute(self.pool.write())
        .await
        .unwrap();
    }

    async fn assert_finished(&self) {
        assert!(self.repo.get_download_queue(&[]).await.unwrap().is_empty());
        for (chapter, pages) in [(1, 2), (2, 1)] {
            let path = self.archive_path(chapter, false);
            assert_eq!(
                self.repo
                    .get_chapter_downloaded_path(chapter)
                    .await
                    .unwrap()
                    .unwrap(),
                path.to_str().unwrap()
            );
            let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
            assert_eq!(zip.len(), pages);
            for rank in 0..pages {
                let data = page_text(&mut zip, rank);
                assert_eq!(data, format!("https://example.test/{chapter}/{rank}.jpg"));
            }
        }
    }

    async fn drain(&self, worker: &mut Worker) {
        for _ in 0..8 {
            if !worker.download().await.unwrap() {
                self.assert_finished().await;
                return;
            }
        }
        panic!("queue failed to drain");
    }
}

#[tokio::test]
async fn download_worker_yields_the_next_source_slot_to_browsing() {
    use std::task::{Context, Waker};
    use tanoshi_vm::extension::ExtensionManagerOptions;

    let fixture = Fixture::new().await;
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release, receiver) = std::sync::mpsc::channel();
    let receiver = Mutex::new(receiver);
    let handler: ImageHandler = Arc::new(move |url| {
        if url == "hold" {
            let _ = started_tx.send(());
            // A dropped sender unblocks the native call if the test fails.
            let _ = receiver.lock().unwrap().recv();
        }
        Ok(image(&url))
    });
    let (worker, _commands) = fixture
        .worker_with_options(
            Some(handler),
            vec![],
            ExtensionManagerOptions {
                max_concurrent_calls: 1,
                ..Default::default()
            },
        )
        .await;
    let browsing = worker.ext.clone().with_priority(RequestPriority::High);
    let active = tokio::spawn({
        let browsing = browsing.clone();
        async move { browsing.get_image_bytes(1, "hold".into()).await }
    });
    started_rx.recv().await.unwrap();
    let mut download = Box::pin(worker.ext.get_image_bytes(1, "download.jpg".into()));
    let mut thumbnail = Box::pin(browsing.get_image_bytes(1, "thumbnail.jpg".into()));
    assert!(
        download
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert!(
        thumbnail
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    release.send(()).unwrap();
    active.await.unwrap().unwrap();
    let (download_result, thumbnail_result) = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(download, thumbnail)
    })
    .await
    .unwrap();
    download_result.unwrap();
    thumbnail_result.unwrap();
    assert_eq!(
        *fixture.calls.lock().unwrap(),
        ["hold", "thumbnail.jpg", "download.jpg"]
    );
}

// Run on a current-thread runtime so synchronous archive work would starve the timer.
async fn assert_timers_run_during<T>(work: impl Future<Output = T>) -> T {
    let finished = Cell::new(false);
    let (timer_ran_during_work, result) = tokio::join!(
        biased;
        async {
            sleep(Duration::from_millis(1)).await;
            !finished.get()
        },
        async {
            let result = work.await;
            finished.set(true);
            result
        }
    );
    assert!(
        timer_ran_during_work,
        "archive work starved the Tokio timer"
    );
    result
}

#[tokio::test(flavor = "current_thread")]
async fn archive_writes_keep_timers_responsive() {
    let fixture = Fixture::new().await;
    let tmp = fixture.archive_path(1, true);
    let data = image(&"Z".repeat(32 * 1024 * 1024));
    let url = Url::parse("https://example.test/0.jpg").unwrap();
    for (rank, append) in [(0, false), (1, true)] {
        assert_timers_run_during(Worker::write_page(
            tmp.parent().unwrap(),
            &tmp,
            rank,
            &url,
            data.clone(),
            append,
        ))
        .await
        .unwrap();
    }
    let mut zip = ZipArchive::new(File::open(&tmp).unwrap()).unwrap();
    assert_eq!(zip.len(), 2);
    for index in 0..2 {
        let mut entry = zip.by_index(index).unwrap();
        assert_eq!(entry.compression(), zip::CompressionMethod::Stored);
        assert_eq!(entry.compressed_size(), entry.size());
        let mut page = Vec::new();
        entry.read_to_end(&mut page).unwrap();
        assert_eq!(page, data.as_ref());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn archive_validation_keeps_timers_responsive() {
    let fixture = Fixture::new().await;
    let tmp = fixture.archive_path(1, true);
    Worker::write_page(
        tmp.parent().unwrap(),
        &tmp,
        0,
        &Url::parse("https://example.test/0.jpg").unwrap(),
        image(&"Z".repeat(32 * 1024 * 1024)),
        false,
    )
    .await
    .unwrap();
    let archive = assert_timers_run_during(Worker::open_archive(&tmp, true))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(archive.len(), 1);
}

#[tokio::test]
async fn restart_recovers_corrupt_archive_and_preserves_queue_order() {
    let fixture = Fixture::new().await;
    // An older completed archive must not mask a corrupt re-download.
    fixture.write_archive(1, 2, false);
    fixture.mark_pages(1, 1).await;
    let tmp = fixture.archive_path(1, true);
    fs::create_dir_all(tmp.parent().unwrap()).unwrap();
    fs::write(&tmp, b"interrupted ZIP without a central directory").unwrap();
    let (mut worker, _) = fixture.worker(None).await;

    assert!(worker.download().await.unwrap());
    let queue = fixture.repo.get_download_queue(&[]).await.unwrap();
    assert_eq!(
        (queue[0].chapter_id, queue[0].downloaded, queue[0].priority),
        (1, 0, 11)
    );
    assert_eq!(queue[1].chapter_id, 2);
    assert!(!tmp.exists());
    fixture.drain(&mut worker).await;
    assert_eq!(fixture.calls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn restart_recovers_missing_or_incomplete_archive() {
    for (completed_pages, archived_pages) in [(1, None), (2, None), (2, Some(1))] {
        let fixture = Fixture::new().await;
        fixture.mark_pages(1, completed_pages).await;
        if let Some(pages) = archived_pages {
            fixture.write_archive(1, pages, true);
        }
        let (mut worker, _) = fixture.worker(None).await;
        fixture.drain(&mut worker).await;
        assert_eq!(fixture.calls.lock().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn restart_recovers_damaged_pages_with_intact_archive_directory() {
    for compression in [
        zip::CompressionMethod::Stored,
        zip::CompressionMethod::Deflated,
    ] {
        for (completed_pages, archived_pages, temporary) in
            [(0, 1, true), (1, 1, true), (2, 2, true), (2, 2, false)]
        {
            let fixture = Fixture::new().await;
            fixture.write_archive_with_options(
                1,
                archived_pages,
                temporary,
                SimpleFileOptions::default().compression_method(compression),
            );
            fixture.corrupt_archive_page(1, temporary);
            fixture.mark_pages(1, completed_pages).await;
            let (mut worker, _) = fixture.worker(None).await;

            assert!(worker.download().await.unwrap());
            let queue = fixture.repo.get_download_queue(&[]).await.unwrap();
            assert_eq!(
                (queue[0].chapter_id, queue[0].downloaded, queue[0].priority),
                (1, 0, 11)
            );
            assert!(!fixture.archive_path(1, true).exists());
            assert!(fixture.calls.lock().unwrap().is_empty());
            fixture.drain(&mut worker).await;
            assert_eq!(fixture.calls.lock().unwrap().len(), 3);
        }
    }
}

#[tokio::test]
async fn retry_revalidates_archive_after_failed_database_update() {
    let fixture = Fixture::new().await;
    let (mut worker, _) = fixture.worker(None).await;
    assert!(worker.download().await.unwrap());

    // Fail after appending the next page, leaving the queue partially complete.
    sqlx::query("CREATE TRIGGER fail_download_update BEFORE UPDATE OF downloaded ON download_queue WHEN NEW.chapter_id = 1 AND NEW.rank = 1 BEGIN SELECT RAISE(ABORT, 'temporary database failure'); END")
        .execute(fixture.pool.write()).await.unwrap();
    fail_page(&mut worker).await;
    sqlx::query("DROP TRIGGER fail_download_update")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    fixture.corrupt_archive_page(1, true);

    // The retry must inspect the contents again before trusting either page.
    assert!(worker.download().await.unwrap());
    let queue = fixture.repo.get_download_queue(&[]).await.unwrap();
    assert_eq!(queue[0].downloaded, 0);
    assert!(!fixture.archive_path(1, true).exists());
    fixture.drain(&mut worker).await;
    assert_eq!(fixture.calls.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn restart_resumes_valid_partial_archive_during_image_request() {
    let fixture = Fixture::new().await;
    fixture.write_archive_with_options(
        1,
        1,
        true,
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    );
    fixture.mark_pages(1, 1).await;
    let tmp = fixture.archive_path(1, true);
    let (mut worker, _) = fixture
        .worker(Some(Arc::new(move |url| {
            if url.ends_with("/1/1.jpg") {
                // The existing pages must remain readable during the request.
                let mut zip = ZipArchive::new(File::open(&tmp)?)?;
                assert_eq!(page_text(&mut zip, 0), "https://example.test/1/0.jpg");
            }
            Ok(image(&url))
        })))
        .await;
    fixture.drain(&mut worker).await;
    assert_eq!(fixture.calls.lock().unwrap().len(), 2);
    let mut zip = ZipArchive::new(File::open(fixture.archive_path(1, false)).unwrap()).unwrap();
    assert_eq!(
        zip.by_index(0).unwrap().compression(),
        zip::CompressionMethod::Deflated
    );
    assert_eq!(
        zip.by_index(1).unwrap().compression(),
        zip::CompressionMethod::Stored
    );
}

#[tokio::test]
async fn restart_keeps_page_written_before_database_update_without_duplicate() {
    let fixture = Fixture::new().await;
    fixture.write_archive(1, 1, true);
    let (mut worker, _) = fixture.worker(None).await;
    fixture.drain(&mut worker).await;
    assert_eq!(fixture.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn restart_finalizes_completed_chapters_before_and_after_rename() {
    for temporary in [true, false] {
        let fixture = Fixture::new().await;
        fixture.write_archive(1, 2, temporary);
        fixture.mark_pages(1, 2).await;
        let (mut worker, _) = fixture.worker(None).await;
        fixture.drain(&mut worker).await;
        assert_eq!(fixture.calls.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn cancellation_removes_all_chapters_when_worker_channel_is_closed() {
    let fixture = Fixture::new().await;
    let (worker, tx) = fixture.worker(None).await;
    drop(worker);
    let service = DownloadService::new(fixture.repo.clone(), tx);

    service
        .remove_chapters_from_queue(vec![1, 2])
        .await
        .unwrap();
    assert!(
        fixture
            .repo
            .get_download_queue(&[])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn cancellation_cleans_partial_archives_while_paused() {
    let fixture = Fixture::new().await;
    fixture.write_archive(1, 1, true);
    fixture.mark_pages(1, 1).await;
    // Cancellation must preserve any previous completed archive.
    fixture.write_archive(1, 2, false);
    let final_path = fixture.archive_path(1, false);
    let final_contents = fs::read(&final_path).unwrap();
    let tmp = fixture.archive_path(1, true);
    fs::write(fixture.dir.join(".pause"), b"").unwrap();
    let (worker, tx) = fixture.worker(None).await;
    let service = DownloadService::new(fixture.repo.clone(), tx);
    let handle = tokio::spawn(worker.run());

    // Include a chapter without an archive, a repeated id, and an unknown id.
    service
        .remove_chapters_from_queue(vec![1, 2, 1, 999])
        .await
        .unwrap();
    assert!(
        fixture
            .repo
            .get_download_queue(&[])
            .await
            .unwrap()
            .is_empty()
    );
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        while tmp.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    handle.abort();
    let _ = handle.await;
    result.unwrap();
    assert_eq!(fs::read(final_path).unwrap(), final_contents);
    assert!(fixture.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cancelling_an_image_waiting_for_a_source_slot_unblocks_cleanup_and_other_sources() {
    use tanoshi_vm::extension::ExtensionManagerOptions;

    let fixture = Fixture::new().await;
    fixture.write_archive(1, 1, true);
    fixture.mark_pages(1, 1).await;
    let tmp = fixture.archive_path(1, true);
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let (release, receiver) = std::sync::mpsc::channel();
    let receiver = Mutex::new(receiver);
    let (worker, tx) = fixture
        .worker_with_options(
            Some(Arc::new(move |url| {
                if url == "hold" {
                    let _ = started.send(());
                    // A dropped sender releases the slot if an assertion fails.
                    let _ = receiver.lock().unwrap().recv();
                }
                Ok(image(&url))
            })),
            vec![],
            ExtensionManagerOptions {
                max_concurrent_calls: 1,
                ..Default::default()
            },
        )
        .await;
    let calls = fixture.calls.clone();
    worker
        .ext
        .insert(Source::from(Box::new(TestExtension(
            Arc::new(move |url| {
                calls.lock().unwrap().push(url.clone());
                Ok(image(&url))
            }),
            vec![],
            2,
        ))))
        .await
        .unwrap();
    sqlx::query("UPDATE download_queue SET source_id = 2 WHERE chapter_id = 2")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let browsing = worker.ext.clone().with_priority(RequestPriority::High);
    let occupied_slot = tokio::spawn({
        let browsing = browsing.clone();
        async move { browsing.get_image_bytes(1, "hold".into()).await }
    });
    starts.recv().await.unwrap();
    let handle = tokio::spawn(worker.run());
    // Let the worker reach admission while the source's only slot is held.
    sleep(Duration::from_millis(100)).await;
    tx.send(Command::Download).unwrap();
    DownloadService::new(fixture.repo.clone(), tx)
        .remove_chapters_from_queue(vec![1])
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        while tmp.exists()
            || !fixture
                .repo
                .get_download_queue(&[])
                .await
                .unwrap()
                .is_empty()
        {
            sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !occupied_slot.is_finished(),
            "test released the occupied slot too early"
        );
        assert_eq!(
            fixture
                .repo
                .get_chapter_downloaded_path(2)
                .await
                .unwrap()
                .unwrap(),
            fixture.archive_path(2, false).to_str().unwrap()
        );
    })
    .await;
    release.send(()).unwrap();
    occupied_slot.await.unwrap().unwrap();
    handle.abort();
    let _ = handle.await;
    result.expect("cancellation waited for the source slot instead of unblocking the worker");
    assert_eq!(
        *fixture.calls.lock().unwrap(),
        ["hold", "https://example.test/2/0.jpg"]
    );
    assert!(!tmp.exists());
    assert!(!fixture.archive_path(1, false).exists());
}

#[tokio::test]
async fn cancellation_waits_for_archive_write_completion_before_cleanup() {
    let fixture = Fixture::new().await;
    fixture.write_archive(1, 1, true);
    fixture.mark_pages(1, 1).await;
    let tmp = fixture.archive_path(1, true);
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let (release, receiver) = std::sync::mpsc::channel();
    PAUSED_WRITES.lock().unwrap().push(PausedWrite {
        path: tmp.clone(),
        started,
        release: receiver,
    });
    let (worker, tx) = fixture.worker(None).await;
    let handle = tokio::spawn(worker.run());
    tokio::time::timeout(Duration::from_secs(2), starts.recv())
        .await
        .unwrap()
        .unwrap();
    // The blocking write has started, so cancellation must wait for it before
    // deleting the archive or allowing another page to be written.
    DownloadService::new(fixture.repo.clone(), tx)
        .remove_chapters_from_queue(vec![1])
        .await
        .unwrap();
    sleep(Duration::from_millis(100)).await;
    assert!(
        tmp.exists(),
        "cleanup ran before the blocking write completed"
    );
    assert!(
        fixture
            .repo
            .get_chapter_downloaded_path(2)
            .await
            .unwrap()
            .is_none()
    );
    release.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        while tmp.exists()
            || !fixture
                .repo
                .get_download_queue(&[])
                .await
                .unwrap()
                .is_empty()
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    handle.abort();
    let _ = handle.await;
    result.unwrap();
    assert!(!tmp.exists());
    assert!(!fixture.archive_path(1, false).exists());
    assert_eq!(
        fixture
            .repo
            .get_chapter_downloaded_path(2)
            .await
            .unwrap()
            .unwrap(),
        fixture.archive_path(2, false).to_str().unwrap()
    );
}

#[tokio::test]
async fn cancellation_during_image_request_cleans_archive_and_continues_queue() {
    for completed_pages in [0, 1] {
        let fixture = Fixture::new().await;
        if completed_pages > 0 {
            fixture.write_archive(1, completed_pages, true);
            fixture.mark_pages(1, completed_pages as i64).await;
        }
        let tmp = fixture.archive_path(1, true);
        let sender = Arc::new(Mutex::new(None::<DownloadSender>));
        let request_sender = sender.clone();
        let repo = fixture.repo.clone();
        let runtime = tokio::runtime::Handle::current();
        let (worker, tx) = fixture
            .worker(Some(Arc::new(move |url| {
                if url.ends_with(&format!("/1/{completed_pages}.jpg")) {
                    let tx = request_sender.lock().unwrap().as_ref().unwrap().clone();
                    let service = DownloadService::new(repo.clone(), tx);
                    runtime.block_on(service.remove_chapters_from_queue(vec![1]))?;
                }
                Ok(image(&url))
            })))
            .await;
        *sender.lock().unwrap() = Some(tx);
        let handle = tokio::spawn(worker.run());
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            while tmp.exists()
                || !fixture
                    .repo
                    .get_download_queue(&[])
                    .await
                    .unwrap()
                    .is_empty()
            {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        handle.abort();
        let _ = handle.await;
        result.unwrap();

        assert!(!fixture.archive_path(1, false).exists());
        let cancelled_path: Option<String> =
            sqlx::query_scalar("SELECT downloaded_path FROM chapter WHERE id = 1")
                .fetch_one(fixture.pool.read())
                .await
                .unwrap();
        assert_eq!(cancelled_path, None);
        assert_eq!(
            fixture
                .repo
                .get_chapter_downloaded_path(2)
                .await
                .unwrap()
                .unwrap(),
            fixture.archive_path(2, false).to_str().unwrap()
        );
        assert_eq!(fixture.calls.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn stale_cleanup_keeps_the_requeued_chapters_image_request() {
    let fixture = Fixture::new().await;
    let cancelled = fixture
        .repo
        .get_download_queue(&[1])
        .await
        .unwrap()
        .remove(0);
    let mut first = fixture
        .repo
        .get_single_download_queue()
        .await
        .unwrap()
        .unwrap();
    fixture
        .repo
        .delete_download_queue_by_chapter_id(1)
        .await
        .unwrap();
    first.url = "https://example.test/1/requeued.jpg".into();
    let mut second = first.clone();
    second.rank = 1;
    second.url = "https://example.test/1/next.jpg".into();
    request(&fixture.pool, 1).await;
    fixture
        .repo
        .insert_download_queue(1, &[first, second])
        .await
        .unwrap();

    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let (release, receiver) = std::sync::mpsc::channel();
    let receiver = Mutex::new(receiver);
    let (mut worker, tx) = fixture
        .worker(Some(Arc::new(move |url| {
            if url.ends_with("/requeued.jpg") {
                let _ = started.send(());
                // Dropping the sender unblocks the request if the test fails.
                let _ = receiver.lock().unwrap().recv();
            }
            Ok(image(&url))
        })))
        .await;
    let fetch = tokio::spawn(async move {
        let result = worker.download().await;
        (worker, result)
    });
    starts.recv().await.unwrap();
    tx.send(Command::CleanupCancelledChapter(cancelled))
        .unwrap();
    sleep(Duration::from_millis(100)).await;
    let stopped_early = fetch.is_finished();
    release.send(()).unwrap();
    let (_worker, result) = fetch.await.unwrap();
    assert!(result.unwrap());
    assert!(
        !stopped_early,
        "stale cleanup discarded the active request for the requeued chapter"
    );
    assert_eq!(
        *fixture.calls.lock().unwrap(),
        ["https://example.test/1/requeued.jpg"]
    );
    let mut zip = ZipArchive::new(File::open(fixture.archive_path(1, true)).unwrap()).unwrap();
    let data = page_text(&mut zip, 0);
    assert_eq!(data, "https://example.test/1/requeued.jpg");
    assert_eq!(
        fixture.repo.get_download_queue(&[1]).await.unwrap()[0].downloaded,
        1
    );
}

#[tokio::test]
async fn cancellation_cleanup_preserves_requeued_chapter() {
    let fixture = Fixture::new().await;
    let cancelled = fixture
        .repo
        .get_download_queue(&[1])
        .await
        .unwrap()
        .remove(0);
    let first = fixture
        .repo
        .get_single_download_queue()
        .await
        .unwrap()
        .unwrap();
    let mut second = first.clone();
    second.rank = 1;
    second.url = "https://example.test/1/1.jpg".into();
    fixture
        .repo
        .delete_download_queue_by_chapter_id(1)
        .await
        .unwrap();
    request(&fixture.pool, 1).await;
    fixture
        .repo
        .insert_download_queue(1, &[first, second])
        .await
        .unwrap();
    fixture.write_archive(1, 1, true);
    fixture.mark_pages(1, 1).await;
    let tmp = fixture.archive_path(1, true);
    let contents = fs::read(&tmp).unwrap();
    let (mut worker, _) = fixture.worker(None).await;

    worker.cleanup_cancelled_chapter(&cancelled).await.unwrap();
    assert_eq!(fs::read(tmp).unwrap(), contents);
    fixture.drain(&mut worker).await;
    assert_eq!(fixture.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn queue_additions_preserve_other_chapters_archive_validation() {
    for (chapter_id, expected_validation) in [(2, Some(1)), (1, None)] {
        let fixture = Fixture::new().await;
        sqlx::query("INSERT INTO manga (id, source_id, title, author, genre, path, cover_url, date_added) VALUES (1, 1, 'Manga', '[]', '[]', '/manga/1', '', CURRENT_TIMESTAMP)")
            .execute(fixture.pool.write()).await.unwrap();
        // Use the archive name generated by the real queue insertion path.
        sqlx::query("UPDATE download_queue SET chapter_title = '1 - Chapter' WHERE chapter_id = 1")
            .execute(fixture.pool.write())
            .await
            .unwrap();
        let pages = vec!["https://example.test/new/0.jpg".into()];
        let (mut worker, _) = fixture.worker_with_pages(None, pages).await;
        assert!(worker.download().await.unwrap());
        let tmp = fixture
            .dir
            .join("Test source/Manga/1 - Chapter [1].temp.cbz");
        let contents = fs::read(&tmp).unwrap();

        queue_chapter(&fixture, &mut worker, chapter_id)
            .await
            .unwrap();

        assert_eq!(worker.validated_chapter, expected_validation);
        if chapter_id == 2 {
            assert_eq!(fs::read(&tmp).unwrap(), contents);
            assert!(worker.download().await.unwrap());
            let path = fixture
                .repo
                .get_chapter_downloaded_path(1)
                .await
                .unwrap()
                .unwrap();
            let mut archive = ZipArchive::new(File::open(path).unwrap()).unwrap();
            assert_eq!(archive.len(), 2);
            let page = page_text(&mut archive, 0);
            assert_eq!(page, "https://example.test/1/0.jpg");
        } else {
            assert!(!tmp.exists());
        }
    }
}

#[tokio::test]
async fn requeue_before_cleanup_discards_pages_with_old_urls() {
    let fixture = Fixture::new().await;
    sqlx::query("INSERT INTO manga (id, source_id, title, author, genre, path, cover_url, date_added) VALUES (1, 1, 'Manga', '[]', '[]', '/manga/1', '', CURRENT_TIMESTAMP)")
        .execute(fixture.pool.write()).await.unwrap();
    // Match the archive name produced by the real insertion path.
    sqlx::query("UPDATE download_queue SET chapter_title = '1 - Chapter' WHERE chapter_id = 1")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let pages = vec![
        "https://example.test/1/new-0.jpg".to_string(),
        "https://example.test/1/new-1.jpg".to_string(),
    ];
    let (mut worker, tx) = fixture.worker_with_pages(None, pages.clone()).await;
    assert!(worker.download().await.unwrap());
    let manga_path = fixture.dir.join("Test source").join("Manga");
    let tmp = manga_path.join("1 - Chapter [1].temp.cbz");
    let archive_path = manga_path.join("1 - Chapter [1].cbz");
    assert!(tmp.exists());
    fs::write(fixture.dir.join(".pause"), b"").unwrap();

    // Request it again before the cleanup, while the old archive exists.
    let service = DownloadService::new(fixture.repo.clone(), tx);
    service.remove_chapters_from_queue(vec![1]).await.unwrap();
    assert_eq!(service.download_chapters(vec![1]).await.unwrap(), [1]);
    let handle = tokio::spawn(worker.run());
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let queue = fixture.repo.get_download_queue(&[1]).await.unwrap();
            if queue.iter().any(|chapter| chapter.total > 0) && !tmp.exists() {
                assert_eq!((queue[0].downloaded, queue[0].total), (0, 2));
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        service
            .change_download_status(&fixture.dir, true)
            .await
            .unwrap();
        while !fixture
            .repo
            .get_download_queue(&[])
            .await
            .unwrap()
            .is_empty()
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    handle.abort();
    let _ = handle.await;
    result.unwrap();

    let mut zip = ZipArchive::new(File::open(&archive_path).unwrap()).unwrap();
    assert_eq!(zip.len(), pages.len());
    for (rank, page) in pages.iter().enumerate() {
        let data = page_text(&mut zip, rank);
        assert_eq!(&data, page);
    }
    assert_eq!(fixture.calls.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn startup_respects_pause_and_resume_drains_saved_queue() {
    let fixture = Fixture::new().await;
    fs::write(fixture.dir.join(".pause"), b"").unwrap();
    let (worker, tx) = fixture.worker(None).await;
    let handle = tokio::spawn(worker.run());
    sleep(Duration::from_millis(100)).await;
    assert!(fixture.calls.lock().unwrap().is_empty());
    fs::remove_file(fixture.dir.join(".pause")).unwrap();
    tx.send(Command::Download).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        while !fixture
            .repo
            .get_download_queue(&[])
            .await
            .unwrap()
            .is_empty()
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    handle.abort();
    let _ = handle.await;
    result.unwrap();
    fixture.assert_finished().await;
}

#[tokio::test]
async fn queueing_a_removed_chapter_keeps_its_only_archive() {
    let fixture = Fixture::new().await;
    fixture.write_archive(1, 2, false);
    let archive = fixture.archive_path(1, false);
    fixture
        .repo
        .update_chapter_downloaded_path(1, Some(archive.to_str().unwrap().to_string()))
        .await
        .unwrap();
    sqlx::query("UPDATE chapter SET removed_at = CURRENT_TIMESTAMP WHERE id = 1")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    fixture
        .repo
        .delete_download_queue_by_chapter_id(1)
        .await
        .unwrap();
    let (mut worker, _commands) = fixture.worker(None).await;
    let chapter = worker.chapter_repo.get_chapter_by_id(1).await.unwrap();

    let error = worker.insert_to_queue(&chapter).await.unwrap_err();

    assert!(error.to_string().contains("no longer available"));
    assert!(archive.exists());
    assert_eq!(
        fixture
            .repo
            .get_chapter_downloaded_path(1)
            .await
            .unwrap()
            .unwrap(),
        archive.to_str().unwrap()
    );
}

#[tokio::test]
async fn pages_sharing_an_image_are_all_downloaded_across_a_restart() {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(
        "DELETE FROM download_queue;
         INSERT INTO manga (id, source_id, title, author, genre, path, cover_url, date_added)
         VALUES (1, 1, 'Manga', '[]', '[]', '/manga/1', '', CURRENT_TIMESTAMP);",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();
    // Both chapters get this list, which also repeats an image itself.
    let pages: Vec<String> = ["first", "credits", "last", "credits"]
        .map(|name| format!("https://example.test/{name}.jpg"))
        .into();
    let (mut worker, _) = fixture.worker_with_pages(None, pages.clone()).await;
    for id in [1, 2] {
        queue_chapter(&fixture, &mut worker, id).await.unwrap();
    }
    let queue = fixture.repo.get_download_queue(&[]).await.unwrap();
    assert_eq!(
        queue
            .iter()
            .map(|chapter| (chapter.chapter_id, chapter.total))
            .collect::<Vec<_>>(),
        [(1, 4), (2, 4)]
    );

    // Stop with one copy of the repeated image saved and the other pending.
    for _ in 0..2 {
        assert!(worker.download().await.unwrap());
    }
    drop(worker);
    let (mut worker, _) = fixture.worker_with_pages(None, pages.clone()).await;
    while worker.download().await.unwrap() {}

    for id in [1, 2] {
        let path = fixture
            .repo
            .get_chapter_downloaded_path(id)
            .await
            .unwrap()
            .unwrap();
        let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut stored = vec![];
        for index in 0..zip.len() {
            let page = page_text(&mut zip, index);
            stored.push(page);
        }
        assert_eq!(stored, pages, "chapter {id}");
    }
}

#[test]
fn archive_names_are_unique_and_fit_the_filesystem() {
    assert_eq!(archive_name("1 - One", 7, false), "1 - One [7].cbz");
    assert_eq!(archive_name("1 - One", 7, true), "1 - One [7].temp.cbz");
    // Multi-byte characters are cut whole, at the same place in both names.
    let long = format!("1 - {}", "第".repeat(200));
    let finished = archive_name(&long, i64::MAX, false);
    let temporary = archive_name(&long, i64::MAX, true);
    assert!(temporary.len() <= 255 && temporary.len() > 250);
    assert_eq!(temporary.replace(".temp", ""), finished);
}

#[tokio::test]
async fn chapters_with_the_same_name_have_separate_archives() {
    let fixture = Fixture::new().await;
    // Identical, and identical once the question mark is stripped.
    sqlx::raw_sql(
        "DELETE FROM download_queue;
         INSERT INTO manga (id, source_id, title, author, genre, path, cover_url, date_added)
         VALUES (1, 1, 'Manga', '[]', '[]', '/manga/1', '', CURRENT_TIMESTAMP);
         INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added)
         VALUES (3, 1, 1, 'Chapter?', '/chapter/3', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);
         UPDATE chapter SET number = 1;",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();
    let mut paths = vec![];
    for id in 1..=3 {
        let page = format!("https://example.test/{id}.jpg");
        let (mut worker, _) = fixture.worker_with_pages(None, vec![page]).await;
        queue_chapter(&fixture, &mut worker, id).await.unwrap();
        while worker.download().await.unwrap() {}
        paths.push(
            fixture
                .repo
                .get_chapter_downloaded_path(id)
                .await
                .unwrap()
                .unwrap(),
        );
    }

    let (tx, _) = channel();
    let service = DownloadService::new(fixture.repo.clone(), tx);
    service.remove_downloaded_chapters(vec![1]).await.unwrap();

    assert!(!Path::new(&paths[0]).exists());
    for id in 2..=3 {
        let mut zip = ZipArchive::new(File::open(&paths[id - 1]).unwrap()).unwrap();
        let page = page_text(&mut zip, 0);
        assert_eq!(page, format!("https://example.test/{id}.jpg"));
    }
}

#[tokio::test]
async fn an_archive_is_kept_while_another_chapter_uses_it() {
    for requeue in [false, true] {
        let fixture = Fixture::new().await;
        sqlx::raw_sql("DELETE FROM download_queue; INSERT INTO manga (id, source_id, title, author, genre, path, cover_url, date_added) VALUES (1, 1, 'Manga', '[]', '[]', '/manga/1', '', CURRENT_TIMESTAMP)")
            .execute(fixture.pool.write()).await.unwrap();
        // As left by a version that named both chapters' archives the same.
        let shared = fixture.dir.join("Test source/Manga/1 - Chapter.cbz");
        fs::create_dir_all(shared.parent().unwrap()).unwrap();
        fs::write(&shared, b"archive").unwrap();
        let path = shared.to_str().unwrap().to_string();
        for id in [1, 2] {
            fixture
                .repo
                .update_chapter_downloaded_path(id, Some(path.clone()))
                .await
                .unwrap();
        }
        let pages = vec!["https://example.test/new.jpg".into()];
        let (mut worker, tx) = fixture.worker_with_pages(None, pages).await;
        let service = DownloadService::new(fixture.repo.clone(), tx);

        if requeue {
            queue_chapter(&fixture, &mut worker, 1).await.unwrap();
            while worker.download().await.unwrap() {}
        } else {
            service.remove_downloaded_chapters(vec![1]).await.unwrap();
        }
        let chapter = worker.chapter_repo.get_chapter_by_id(1).await.unwrap();
        assert_ne!(chapter.downloaded_path, Some(path.clone()));
        let chapter = worker.chapter_repo.get_chapter_by_id(2).await.unwrap();
        assert_eq!(chapter.downloaded_path, Some(path));
        assert!(shared.exists());

        // Nothing else uses it now.
        service.remove_downloaded_chapters(vec![2]).await.unwrap();
        assert!(!shared.exists());
    }
}

/// A finished download of chapter 1 at `name`, with nothing queued.
async fn downloaded_chapter(name: &str) -> (Fixture, PathBuf) {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(
        "DELETE FROM download_queue;
         INSERT INTO manga (id, source_id, title, author, genre, path, cover_url, date_added)
         VALUES (1, 1, 'Manga', '[]', '[]', '/manga/1', '', CURRENT_TIMESTAMP);",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();
    fixture.write_archive(1, 1, false);
    let path = fixture.dir.join("Test source/Manga").join(name);
    fs::rename(fixture.archive_path(1, false), &path).unwrap();
    fixture
        .repo
        .update_chapter_downloaded_path(1, Some(path.display().to_string()))
        .await
        .unwrap();
    (fixture, path)
}

/// The pages a reader gets for chapter 1.
async fn readable_pages(fixture: &Fixture) -> Vec<String> {
    let path = fixture
        .repo
        .get_chapter_downloaded_path(1)
        .await
        .unwrap()
        .unwrap();
    let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|index| page_text(&mut zip, index))
        .collect()
}

#[tokio::test]
async fn a_failed_page_list_keeps_the_download_and_the_queue() {
    let (fixture, _) = downloaded_chapter("1 - Chapter [1].cbz").await;
    let original = readable_pages(&fixture).await;
    let pages = vec!["https://example.test/new.jpg".to_string()];
    let (mut worker, _) = fixture.worker_with_pages(None, pages).await;
    queue_chapter(&fixture, &mut worker, 1).await.unwrap();
    for pages in [vec![], vec!["unavailable".to_string()]] {
        let (mut worker, _) = fixture.worker_with_pages(None, pages).await;

        queue_chapter(&fixture, &mut worker, 1).await.unwrap_err();

        assert_eq!(readable_pages(&fixture).await, original);
        let queued = fixture.repo.get_queued_chapter(1).await.unwrap();
        assert_eq!(queued.unwrap().total, 1);
    }
}

#[tokio::test]
async fn a_download_stays_readable_until_its_replacement_is_finished() {
    // One name from before the chapter ID was added, and the current name.
    for name in ["1 - Chapter.cbz", "1 - Chapter [1].cbz"] {
        let (fixture, old) = downloaded_chapter(name).await;
        let original = readable_pages(&fixture).await;
        let pages = ["new-0", "new-1"].map(|name| format!("https://example.test/{name}.jpg"));
        let (mut worker, _) = fixture.worker_with_pages(None, pages.to_vec()).await;
        queue_chapter(&fixture, &mut worker, 1).await.unwrap();
        assert_eq!(readable_pages(&fixture).await, original);

        // The image can't be fetched.
        let offline: ImageHandler = Arc::new(|_| Err(anyhow!("offline")));
        let (mut failing, _) = fixture.worker_with_pages(Some(offline), vec![]).await;
        fail_page(&mut failing).await;
        assert_eq!(readable_pages(&fixture).await, original);

        // The new archive can't be written.
        let folder = fixture.dir.join("Test source/Manga");
        let tmp = folder.join("1 - Chapter [1].temp.cbz");
        fs::create_dir(&tmp).unwrap();
        fail_page(&mut worker).await;
        assert_eq!(readable_pages(&fixture).await, original);
        fs::remove_dir(&tmp).unwrap();

        // It is complete but can't take its final name.
        let published = folder.join("1 - Chapter [1].cbz");
        assert!(worker.download().await.unwrap());
        assert_eq!(readable_pages(&fixture).await, original);
        if old != published {
            fs::create_dir_all(published.join("blocked")).unwrap();
            fail_page(&mut worker).await;
            assert_eq!(readable_pages(&fixture).await, original);
            fs::remove_dir_all(&published).unwrap();
        }

        drop(worker);
        let (mut worker, _) = fixture.worker(None).await;
        while worker.download().await.unwrap() {}
        assert_eq!(readable_pages(&fixture).await, pages);
        let mut files: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort_unstable();
        assert_eq!(files, ["1 - Chapter [1].cbz", "details.json"]);
    }
}

#[tokio::test]
async fn cancelling_a_replacement_keeps_the_download() {
    let (fixture, _) = downloaded_chapter("1 - Chapter [1].cbz").await;
    let original = readable_pages(&fixture).await;
    let pages = ["new-0", "new-1"].map(|name| format!("https://example.test/{name}.jpg"));
    let (mut worker, _) = fixture.worker_with_pages(None, pages.to_vec()).await;
    queue_chapter(&fixture, &mut worker, 1).await.unwrap();
    assert!(worker.download().await.unwrap());
    let entry = fixture
        .repo
        .get_download_queue(&[1])
        .await
        .unwrap()
        .remove(0);
    fixture
        .repo
        .delete_download_queue_by_chapter_id(1)
        .await
        .unwrap();

    worker.cleanup_cancelled_chapter(&entry).await.unwrap();

    assert!(!fixture.archive_path(1, true).exists());
    assert_eq!(readable_pages(&fixture).await, original);
}

#[tokio::test]
async fn a_file_that_cannot_be_deleted_keeps_its_record() {
    let fixture = Fixture::new().await;
    // Deleting a folder as a file fails; chapter 2's file is already gone.
    let blocked = fixture.dir.join("blocked.cbz").display().to_string();
    let missing = fixture.dir.join("missing.cbz").display().to_string();
    fs::create_dir(&blocked).unwrap();
    for (id, path) in [(1, &blocked), (2, &missing)] {
        fixture
            .repo
            .update_chapter_downloaded_path(id, Some(path.clone()))
            .await
            .unwrap();
    }
    let (tx, _) = channel();
    let service = DownloadService::new(fixture.repo.clone(), tx);

    let error = service
        .remove_downloaded_chapters(vec![1, 2])
        .await
        .unwrap_err();

    assert!(error.to_string().contains("blocked.cbz"), "{error}");
    let path = async |id| fixture.repo.get_chapter_downloaded_path(id).await.unwrap();
    assert_eq!(path(1).await, Some(blocked));
    assert_eq!(path(2).await, None);
}

#[cfg(unix)]
#[tokio::test]
async fn a_replacement_survives_when_the_old_path_is_the_same_file() {
    let (fixture, old) = downloaded_chapter("1 - Chapter [1].cbz").await;
    // Recorded while the download folder was reached through a link.
    let link = fixture.dir.join("link");
    std::os::unix::fs::symlink(old.parent().unwrap(), &link).unwrap();
    let recorded = link.join(old.file_name().unwrap()).display().to_string();
    fixture
        .repo
        .update_chapter_downloaded_path(1, Some(recorded))
        .await
        .unwrap();
    let pages = vec!["https://example.test/new.jpg".to_string()];
    let (mut worker, _) = fixture.worker_with_pages(None, pages.clone()).await;
    queue_chapter(&fixture, &mut worker, 1).await.unwrap();
    while worker.download().await.unwrap() {}

    assert_eq!(readable_pages(&fixture).await, pages);
}

#[tokio::test]
async fn downloading_again_renames_only_the_pages_that_changed() {
    let (fixture, _) = downloaded_chapter("1 - Chapter [1].cbz").await;
    let mut versions = vec![];
    for version in ["bad", "good"] {
        // The source may use another address for the same image.
        let pages =
            ["same", "changed"].map(|name| format!("https://example.test/{version}-{name}.jpg"));
        let handler: ImageHandler = Arc::new(move |url| {
            Ok(image(if url.contains("changed") {
                version
            } else {
                "same"
            }))
        });
        let (mut worker, _) = fixture
            .worker_with_pages(Some(handler.clone()), pages.to_vec())
            .await;
        queue_chapter(&fixture, &mut worker, 1).await.unwrap();
        // Restart after the first page was saved but not recorded.
        assert!(worker.download().await.unwrap());
        fixture
            .repo
            .reset_chapter_download_progress(1)
            .await
            .unwrap();
        drop(worker);
        let (mut worker, _) = fixture.worker(Some(handler)).await;
        while worker.download().await.unwrap() {}
        assert_eq!(readable_pages(&fixture).await, ["same", version]);
        // The reader's address for a page is made of these paths.
        let path = fixture.repo.get_chapter_downloaded_path(1).await.unwrap();
        versions.push(
            crate::infrastructure::local::get_pages_from_archive(Path::new(&path.unwrap()))
                .unwrap(),
        );
    }
    let [bad, good] = versions.try_into().unwrap();
    assert_eq!(good.len(), 2);
    assert_eq!(bad[0], good[0]);
    assert_ne!(bad[1], good[1]);
}

#[test]
fn svg_doctypes_are_supported_without_custom_entities() {
    let svg = br#"<?xml version="1.0" encoding="UTF-8"?>
        <!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
        <svg width="100" height="100" xmlns="http://www.w3.org/2000/svg"><circle cx="50" cy="50" r="30"/></svg>"#;
    assert_eq!(image_extension(svg).unwrap(), "svg");
    let entities = br#"<!DOCTYPE svg [<!ENTITY label "text">]><svg>&label;</svg>"#;
    assert!(image_extension(entities).is_err());
}

#[test]
fn validate_every_frame_of_a_sixteen_bit_grayscale_apng() {
    let mut data = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut data, 2, 1);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Sixteen);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[0, 0, 255, 255]).unwrap();
        writer.write_image_data(&[255, 255, 0, 0]).unwrap();
        writer.finish().unwrap();
    }
    assert_eq!(image_extension(&data).unwrap(), "png");
    let second = data.windows(4).position(|bytes| bytes == b"fdAT").unwrap();
    data[second + 8] ^= 0xff;
    assert!(image::load_from_memory(&data).is_ok());
    assert!(image_extension(&data).is_err());
}

#[tokio::test]
async fn a_truncated_second_frame_invalidates_the_entire_animation() {
    let mut gif = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
        for value in [0, 255] {
            let frame = image::RgbaImage::from_pixel(32, 32, image::Rgba([value, 0, 0, 255]));
            encoder.encode_frame(image::Frame::new(frame)).unwrap();
        }
    }
    assert_eq!(image_extension(&gif).unwrap(), "gif");
    gif.truncate(gif.len() - 8);
    assert!(
        image::load_from_memory(&gif).is_ok(),
        "first frame is intact"
    );
    // The ZIP itself is intact, so recovery must also check the later frame.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.cbz");
    let mut archive = ZipWriter::new(File::create(&path).unwrap());
    archive
        .start_file("0000_page.gif", SimpleFileOptions::default())
        .unwrap();
    archive.write_all(&gif).unwrap();
    drop(archive.finish().unwrap());
    assert!(Worker::open_archive(&path, true).await.is_err());
    assert_rejected_replacement(Bytes::from(gif)).await;
}

#[tokio::test]
async fn a_truncated_jpeg_scan_cannot_replace_a_download() {
    let image = image::RgbImage::from_fn(256, 256, |x, y| {
        image::Rgb([x as u8, y as u8, (x ^ y) as u8])
    });
    let mut file = std::io::Cursor::new(Vec::new());
    image.write_to(&mut file, image::ImageFormat::Jpeg).unwrap();
    let jpeg = Bytes::from(file.into_inner());
    assert_eq!(image_extension(&jpeg).unwrap(), "jpg");
    assert!(image_extension(&jpeg[..jpeg.len() - 2]).is_err());
    let half = jpeg.slice(..jpeg.len() / 2);
    // Truncate the compressed scan, leaving the JPEG headers intact.
    assert!(half.windows(2).any(|marker| marker == [0xff, 0xda]));
    assert_rejected_replacement(half).await;
}

async fn assert_rejected_replacement(bytes: Bytes) {
    let (fixture, _) = downloaded_chapter("1 - Chapter [1].cbz").await;
    let original = reader_pages(&fixture).await;
    let handler: ImageHandler = Arc::new(move |_| Ok(bytes.clone()));
    let (mut worker, _) = fixture
        .worker_with_pages(Some(handler), vec!["https://example.test/page".into()])
        .await;
    queue_chapter(&fixture, &mut worker, 1).await.unwrap();
    fail_page(&mut worker).await;
    assert_eq!(reader_pages(&fixture).await, original);
    assert_eq!(
        fixture.repo.get_download_queue(&[1]).await.unwrap()[0].downloaded,
        0
    );
}

#[test]
fn page_names_have_the_extension_of_the_image() {
    let png = pixel(image::ImageFormat::Png);
    let jpeg = pixel(image::ImageFormat::Jpeg);
    let webp = pixel(image::ImageFormat::WebP);
    let avif = include_bytes!("../../../tests/fixtures/white.avif");
    let svg = b"<?xml version=\"1.0\"?><svg/>";
    let html = b"<!DOCTYPE html><html><svg/></html>";
    let text = b"<main>Too many requests <svg/></main>";
    let xml = b"<?xml version=\"1.0\"?><Error/>";
    for (address, data, expected) in [
        ("1", png.as_slice(), Some("png")),
        ("image.php?id=1.jpg", &jpeg, Some("jpg")),
        ("v1.2/page", &webp, Some("webp")),
        ("1.jpg", avif, Some("avif")),
        ("1", svg, Some("svg")),
        ("1.jpg", &png[..8], None),
        ("1.jpg", &jpeg[..jpeg.len() / 2], None),
        ("1.jpg", &webp[..16], None),
        ("1.jpg", &avif[..24], None),
        ("1.jpg", b"<svg>", None),
        ("1.jpg", html, None),
        ("1.jpg", text, None),
        ("1.jpg", xml, None),
        ("1.jpg", b"{\"error\": \"slow down\"}", None),
        ("1.jpg", b"", None),
    ] {
        let url = Url::parse("https://example.test/").unwrap();
        let name = page_name(7, &url.join(address).unwrap(), data).ok();
        let extension = name.as_ref().map(|name| {
            assert!(name.starts_with("0007_"), "{name}");
            name.rsplit_once('.').unwrap().1
        });
        assert_eq!(extension, expected, "{address}");
    }
}

/// What the reader is given for each page of chapter 1.
async fn reader_pages(fixture: &Fixture) -> Vec<Vec<u8>> {
    let path = fixture.repo.get_chapter_downloaded_path(1).await.unwrap();
    local::get_pages_from_archive(Path::new(&path.unwrap()))
        .unwrap()
        .iter()
        .map(|page| local::read_from_archive(page).unwrap())
        .collect()
}

#[tokio::test]
async fn pages_can_be_read_whatever_their_address_is() {
    let (fixture, _) = downloaded_chapter("1 - Chapter [1].cbz").await;
    let pages: Vec<_> = ["a/10", "a/9", "image.php?page=3", "4.jpg", "v1.5/b"]
        .map(|address| format!("https://example.test/{address}"))
        .into();
    let (mut worker, _) = fixture.worker_with_pages(None, pages.clone()).await;
    queue_chapter(&fixture, &mut worker, 1).await.unwrap();
    while worker.download().await.unwrap() {}

    let expected: Vec<_> = pages.iter().map(|url| image(url)).collect();
    assert_eq!(reader_pages(&fixture).await, expected);
}

#[tokio::test]
async fn a_page_that_is_not_an_image_does_not_replace_the_download() {
    let (fixture, _) = downloaded_chapter("1 - Chapter [1].cbz").await;
    let original = reader_pages(&fixture).await;
    let pages = vec!["https://example.test/0.jpg".to_string()];
    let error_page: ImageHandler = Arc::new(|_| Ok(Bytes::from_static(b"\x89PNG\r\n\x1a\n")));
    let (mut worker, _) = fixture
        .worker_with_pages(Some(error_page), pages.clone())
        .await;
    queue_chapter(&fixture, &mut worker, 1).await.unwrap();

    let error = fail_page(&mut worker).await;

    assert!(
        format!("{error:#}").contains("is not an image"),
        "{error:#}"
    );
    assert_eq!(reader_pages(&fixture).await, original);

    // The source works again.
    let (mut worker, _) = fixture.worker(None).await;
    while worker.download().await.unwrap() {}
    assert_eq!(reader_pages(&fixture).await, [image(&pages[0])]);
}

#[tokio::test]
async fn a_chapter_with_unreadable_pages_is_not_finished() {
    // A previous worker could save a truncated image with a valid ZIP checksum.
    for (recorded, name) in [(0, "0000_0"), (1, "0000_0"), (1, "0000_0.png")] {
        let (fixture, _) = downloaded_chapter("1 - Chapter [1].cbz").await;
        let pages = ["0", "1"].map(|name| format!("https://example.test/{name}"));
        let (mut worker, _) = fixture.worker_with_pages(None, pages.to_vec()).await;
        queue_chapter(&fixture, &mut worker, 1).await.unwrap();
        let tmp = fixture
            .dir
            .join("Test source/Manga/1 - Chapter [1].temp.cbz");
        let mut zip = ZipWriter::new(File::create(tmp).unwrap());
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(b"\x89PNG\r\n\x1a\n").unwrap();
        zip.finish().unwrap();
        fixture.mark_pages(1, recorded).await;

        while worker.download().await.unwrap() {}

        let expected: Vec<_> = pages.iter().map(|url| image(url)).collect();
        assert_eq!(reader_pages(&fixture).await, expected);
    }
}

/// Requests the download of chapters 1 to `count`.
async fn requested_chapters(count: i64) -> Fixture {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(
        "DELETE FROM download_queue; DELETE FROM chapter;
         INSERT INTO manga (id, source_id, title, author, genre, path, cover_url, date_added)
         VALUES (1, 1, 'Manga', '[]', '[]', '/manga/1', '', CURRENT_TIMESTAMP);",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();
    for id in 1..=count {
        sqlx::query(
            "INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added)
             VALUES (?1, 1, 1, 'Chapter', '/chapter/' || ?1, ?1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);
             INSERT INTO download_request (chapter_id) VALUES (?1)",
        )
        .bind(id)
        .execute(fixture.pool.write())
        .await
        .unwrap();
    }
    fixture
}

impl Fixture {
    async fn requests(&self) -> Vec<(i64, i64)> {
        sqlx::query_as("SELECT chapter_id, attempts FROM download_request ORDER BY chapter_id")
            .fetch_all(self.pool.read())
            .await
            .unwrap()
    }

    /// In the order they are downloaded.
    async fn queued_chapters(&self) -> Vec<i64> {
        let queue = self.repo.get_download_queue(&[]).await.unwrap();
        queue.iter().map(|chapter| chapter.chapter_id).collect()
    }
}

#[tokio::test]
async fn requested_chapters_are_queued_once_across_a_restart() {
    const COUNT: i64 = 40;
    let fixture = requested_chapters(COUNT).await;
    // Keeps the queue as it is.
    fs::write(fixture.dir.join(".pause"), b"").unwrap();
    let pages = vec!["https://example.test/0.jpg".to_string()];
    for left in [COUNT as usize / 2, 0] {
        let (worker, _commands) = fixture.worker_with_pages(None, pages.clone()).await;
        let handle = tokio::spawn(worker.run());
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            while fixture.requests().await.len() > left {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        handle.abort();
        let _ = handle.await;
        result.unwrap();
    }

    // The last one that a source lists is the oldest.
    let expected: Vec<_> = (1..=COUNT).rev().collect();
    assert_eq!(fixture.queued_chapters().await, expected);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_request_that_fails_is_tried_again_after_the_others() {
    let fixture = requested_chapters(3).await;
    sqlx::query("UPDATE chapter SET path = '/broken' WHERE id = 3")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let pages = vec!["https://example.test/0.jpg".to_string()];
    let (mut worker, _commands) = fixture.worker_with_pages(None, pages).await;

    for expected in [vec![(1, 0), (2, 0), (3, 1)], vec![(1, 0), (3, 1)]] {
        worker.queue_requested_chapter().await.unwrap().unwrap();
        assert_eq!(fixture.requests().await, expected);
    }

    // It isn't tried before its time.
    sqlx::query("UPDATE download_request SET retry_at = unixepoch() + 60")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let next = worker.queue_requested_chapter().await.unwrap().unwrap();
    assert!(next > Instant::now() + Duration::from_secs(50));
    assert_eq!(fixture.requests().await, [(1, 0), (3, 1)]);

    // The user downloads it meanwhile.
    queue_chapter(&fixture, &mut worker, 1).await.unwrap();
    assert_eq!(fixture.requests().await, [(3, 1)]);

    sqlx::query("UPDATE download_request SET retry_at = 0")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    for _ in 1..MAX_ATTEMPTS {
        assert_eq!(fixture.requests().await.len(), 1);
        worker.queue_requested_chapter().await.unwrap().unwrap();
    }
    assert!(worker.queue_requested_chapter().await.unwrap().is_none());
    // It stays in the list, for the user to retry or remove.
    let queue = fixture.repo.get_download_queue(&[]).await.unwrap();
    let queue: Vec<_> = queue
        .iter()
        .map(|chapter| (chapter.chapter_id, chapter.total, chapter.error.is_some()))
        .collect();
    assert_eq!(queue, [(2, 1, false), (1, 1, false), (3, 0, true)]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn every_accepted_download_has_an_outcome_after_an_immediate_restart() {
    let fixture = requested_chapters(7).await;
    sqlx::raw_sql(
        "DELETE FROM download_request;
         UPDATE chapter SET path = '/broken' WHERE id = 1;
         UPDATE chapter SET removed_at = CURRENT_TIMESTAMP WHERE id = 3;
         UPDATE chapter SET source_id = 10000 WHERE id = 4;",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();
    let pages = ["0", "1"].map(|page| format!("https://example.test/{page}.jpg"));
    let (mut worker, tx) = fixture.worker_with_pages(None, pages.to_vec()).await;
    // Chapter 5 is in progress and chapter 6 failed.
    for id in [5, 6] {
        queue_chapter(&fixture, &mut worker, id).await.unwrap();
    }
    fixture.mark_pages(5, 1).await;
    sqlx::query(
        "INSERT INTO download_request (chapter_id, attempts, error) VALUES (6, 12, 'bad page')",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();

    // The server stops before the worker does anything.
    drop(worker);
    let service = DownloadService::new(fixture.repo.clone(), tx);
    let mut accepted = service
        .download_chapters(vec![7, 6, 5, 4, 3, 2, 1, 2, 1, 999])
        .await
        .unwrap();
    accepted.sort_unstable();
    assert_eq!(accepted, [1, 2, 5, 6, 7]);
    let outcomes = async || -> Vec<_> {
        let queue = service.get_download_queue(vec![]).await.unwrap();
        queue
            .iter()
            .map(|row| {
                (
                    row.chapter_id,
                    row.downloaded,
                    row.total,
                    row.error.is_some(),
                )
            })
            .collect()
    };
    let in_queue = [(5, 1, 2, false), (6, 0, 2, false)];
    let waiting = [7, 2, 1].map(|id| (id, 0, 0, false));
    assert_eq!(outcomes().await, [&in_queue[..], &waiting].concat());

    let (mut worker, _commands) = fixture.worker_with_pages(None, pages.to_vec()).await;
    for _ in 0..4 {
        worker.queue_requested_chapter().await.unwrap();
    }
    let queued = [7, 2].map(|id| (id, 0, 2, false));
    let expected = [&in_queue[..], &queued, &[(1, 0, 0, true)]].concat();
    assert_eq!(outcomes().await, expected);

    // Retrying doesn't wait for the next attempt.
    assert_eq!(service.download_chapters(vec![1]).await.unwrap(), [1]);
    assert_eq!(fixture.requests().await, [(1, 0)]);
    assert!(worker.queue_requested_chapter().await.unwrap().is_some());
    assert_eq!(fixture.requests().await, [(1, 1)]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_request_removed_while_its_pages_are_listed_is_not_queued() {
    let fixture = requested_chapters(2).await;
    let pages = vec!["https://example.test/0.jpg".to_string()];
    let (mut worker, tx) = fixture.worker_with_pages(None, pages).await;
    let service = DownloadService::new(fixture.repo.clone(), tx);
    service.remove_chapters_from_queue(vec![1]).await.unwrap();

    // The worker read the request before that.
    let chapter = worker.chapter_repo.get_chapter_by_id(1).await.unwrap();
    worker.insert_to_queue(&chapter).await.unwrap();

    assert_eq!(fixture.queued_chapters().await, [2]);
    assert_eq!(fixture.requests().await, [(2, 0)]);

    // It was requested again, and the worker still goes by the earlier queue
    // or the earlier request.
    service.download_chapters(vec![1]).await.unwrap();
    fixture.repo.resume_download(1).await.unwrap();
    let earlier = DownloadRequest {
        chapter_id: 1,
        attempts: MAX_ATTEMPTS - 1,
        retry_at: 0,
    };
    let failed = fixture.repo.retry_download_request(&earlier, 0, "offline");
    failed.await.unwrap();
    assert_eq!(fixture.requests().await, [(1, 0), (2, 0)]);
    fixture.pool.close().await;
}

/// Runs the worker until it has nothing to do before the next retry.
async fn run_until(worker: Worker, done: impl AsyncFn() -> bool) {
    let task = tokio::spawn(worker.run());
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        while !done().await {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    task.abort();
    let _ = task.await;
    result.unwrap();
}

#[tokio::test]
async fn a_page_that_keeps_failing_does_not_hold_up_other_chapters() {
    for (address, is_image) in [("stable", true), ("stable", false), ("{listing}", true)] {
        let fixture = requested_chapters(3).await;
        let pages =
            ["good", "bad"].map(|page| format!("https://example.test/{address}{{chapter}}/{page}"));
        // Chapter 3 is the first one.
        let broken: ImageHandler = Arc::new(move |url| {
            if !url.ends_with("/3/bad") {
                return Ok(image(&url));
            }
            anyhow::ensure!(!is_image, "blocked by the source");
            Ok(Bytes::from_static(b"an error page"))
        });
        let (worker, _tx) = fixture
            .worker_with_pages(Some(broken), pages.to_vec())
            .await;
        run_until(worker, async || {
            fixture.requests().await == [(3, MAX_ATTEMPTS.into())]
                && fixture.queued_chapters().await == [3]
        })
        .await;

        for id in [1, 2] {
            let path = fixture.repo.get_chapter_downloaded_path(id).await.unwrap();
            assert!(path.is_some(), "chapter {id}");
        }
        let queue = fixture.repo.get_download_queue(&[]).await.unwrap();
        assert_eq!((queue[0].downloaded, queue[0].total), (1, 2));
        let error = queue[0].error.as_ref().unwrap();
        let reason = if is_image {
            "blocked by the source"
        } else {
            "not an image"
        };
        assert!(
            error.contains("/3/bad") && error.contains(reason),
            "{error}"
        );
        let calls = |page: &str| {
            let calls = fixture.calls.lock().unwrap();
            calls.iter().filter(|url| url.ends_with(page)).count()
        };
        let tries = if is_image { MAX_RETRIES } else { 1 };
        assert_eq!(calls("/3/bad"), MAX_ATTEMPTS as usize * tries);

        // A restart doesn't try again, but the user can.
        let (mut worker, tx) = fixture.worker_with_pages(None, pages.to_vec()).await;
        assert!(worker.queue_requested_chapter().await.unwrap().is_none());
        assert!(!worker.download().await.unwrap());
        let good_calls = calls("/3/good");
        let service = DownloadService::new(fixture.repo.clone(), tx);
        assert_eq!(service.download_chapters(vec![3]).await.unwrap(), [3]);
        run_until(worker, async || fixture.queued_chapters().await.is_empty()).await;
        let path = fixture.repo.get_chapter_downloaded_path(3).await.unwrap();
        let zip = ZipArchive::new(File::open(path.unwrap()).unwrap()).unwrap();
        assert_eq!(zip.len(), 2);
        // It goes on with the second page unless the pages may have changed.
        let again = usize::from(address != "stable");
        assert_eq!(calls("/3/good"), good_calls + again);
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn a_chapter_with_new_page_addresses_keeps_its_place() {
    let fixture = requested_chapters(2).await;
    let pages = vec!["https://example.test/{listing}{chapter}.jpg".to_string()];
    let (mut worker, _tx) = fixture.worker_with_pages(None, pages).await;
    for _ in 0..2 {
        worker.queue_requested_chapter().await.unwrap();
    }
    fixture.repo.move_chapter_in_queue(1, true).await.unwrap();
    assert_eq!(fixture.queued_chapters().await, [1, 2]);

    let page: i64 = sqlx::query_scalar("SELECT id FROM download_queue WHERE chapter_id = 1")
        .fetch_one(fixture.pool.read())
        .await
        .unwrap();
    fixture
        .repo
        .retry_download(page, 0, "failed")
        .await
        .unwrap();
    worker.queue_requested_chapter().await.unwrap();
    assert!(fixture.requests().await.is_empty());
    assert_eq!(fixture.queued_chapters().await, [1, 2]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_failed_page_is_tried_again_without_another_command() {
    let fixture = requested_chapters(2).await;
    let failures = AtomicUsize::new(0);
    let offline: ImageHandler = Arc::new(move |url| {
        let is_online = failures.fetch_add(1, Ordering::Relaxed) >= MAX_RETRIES;
        anyhow::ensure!(is_online, "temporary network failure");
        Ok(image(&url))
    });
    let pages = vec!["https://example.test{chapter}.jpg".to_string()];
    let (worker, _tx) = fixture.worker_with_pages(Some(offline), pages).await;
    run_until(worker, async || fixture.queued_chapters().await.is_empty()).await;

    assert!(fixture.requests().await.is_empty());
    for id in [1, 2] {
        let path = fixture.repo.get_chapter_downloaded_path(id).await.unwrap();
        assert!(path.is_some(), "chapter {id}");
    }
    assert_eq!(fixture.calls.lock().unwrap().len(), MAX_RETRIES + 2);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_queued_chapter_that_its_source_removed_is_still_tried_again() {
    let fixture = requested_chapters(1).await;
    let is_online = Arc::new(AtomicBool::new(false));
    let handler: ImageHandler = {
        let is_online = is_online.clone();
        Arc::new(move |url| {
            anyhow::ensure!(is_online.load(Ordering::Relaxed), "offline");
            Ok(image(&url))
        })
    };
    let pages = vec!["https://example.test/0.jpg".to_string()];
    let (mut worker, tx) = fixture.worker_with_pages(Some(handler), pages).await;
    worker.queue_requested_chapter().await.unwrap();
    sqlx::query("UPDATE chapter SET removed_at = CURRENT_TIMESTAMP")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    for attempts in 1..=MAX_ATTEMPTS.into() {
        assert!(worker.download().await.unwrap());
        assert_eq!(fixture.requests().await, [(1, attempts)]);
        sqlx::query("UPDATE download_request SET retry_at = 0")
            .execute(fixture.pool.write())
            .await
            .unwrap();
        let next = worker.queue_requested_chapter().await.unwrap();
        assert_eq!(next.is_some(), attempts < MAX_ATTEMPTS.into());
    }

    is_online.store(true, Ordering::Relaxed);
    let service = DownloadService::new(fixture.repo.clone(), tx);
    assert_eq!(service.download_chapters(vec![1]).await.unwrap(), [1]);
    run_until(worker, async || fixture.queued_chapters().await.is_empty()).await;
    let path = fixture.repo.get_chapter_downloaded_path(1).await.unwrap();
    assert!(path.is_some());
    fixture.pool.close().await;
}

#[tokio::test]
async fn failed_chapters_are_not_tried_again_while_paused() {
    let fixture = requested_chapters(2).await;
    sqlx::query("UPDATE download_request SET attempts = 1, retry_at = 0 WHERE chapter_id = 2")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let pause = fixture.dir.join(".pause");
    fs::write(&pause, b"").unwrap();
    let pages = vec!["https://example.test/0.jpg".to_string()];
    let (mut worker, _commands) = fixture.worker_with_pages(None, pages).await;

    assert!(worker.queue_requested_chapter().await.unwrap().is_some());
    assert!(worker.queue_requested_chapter().await.unwrap().is_none());
    assert_eq!(fixture.requests().await, [(2, 1)]);

    fs::remove_file(pause).unwrap();
    assert!(worker.queue_requested_chapter().await.unwrap().is_some());
    assert!(fixture.requests().await.is_empty());
    fixture.pool.close().await;
}

#[tokio::test]
async fn finishing_a_downloaded_chapter_needs_no_source() {
    let fixture = requested_chapters(1).await;
    let page = "https://example.test/0.jpg".to_string();
    let (mut worker, _) = fixture.worker_with_pages(None, vec![page]).await;
    worker.queue_requested_chapter().await.unwrap();
    let published = fixture.dir.join("Test source/Manga/1 - Chapter [1].cbz");
    fs::create_dir_all(published.join("blocked")).unwrap();
    assert!(worker.download().await.unwrap());
    assert_eq!(fixture.requests().await, [(1, 1)]);
    assert!(!worker.download().await.unwrap());

    fs::remove_dir_all(&published).unwrap();
    sqlx::query("UPDATE chapter SET removed_at = CURRENT_TIMESTAMP")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    worker.queue_requested_chapter().await.unwrap();
    assert!(worker.download().await.unwrap());

    assert!(fixture.queued_chapters().await.is_empty());
    assert!(published.is_file());
    assert_eq!(fixture.calls.lock().unwrap().len(), 1);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_chapter_removed_while_it_fails_is_not_requested_again() {
    let fixture = Fixture::new().await;
    let page = fixture.repo.get_single_download_queue().await;
    let page = page.unwrap().unwrap();
    let remove = async |id| {
        let removed = fixture.repo.delete_download_queue_by_chapter_id(id).await;
        removed.unwrap();
    };
    remove(1).await;
    fixture
        .repo
        .retry_download(page.id, 0, "offline")
        .await
        .unwrap();
    assert!(fixture.requests().await.is_empty());

    // The chapter itself can be gone as well.
    let page = fixture.repo.get_single_download_queue().await;
    let page = page.unwrap().unwrap();
    sqlx::query("DELETE FROM chapter WHERE id = 2")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    fixture
        .repo
        .retry_download(page.id, 0, "offline")
        .await
        .unwrap();
    assert!(fixture.requests().await.is_empty());
    assert!(fixture.queued_chapters().await.is_empty());
    fixture.pool.close().await;
}
