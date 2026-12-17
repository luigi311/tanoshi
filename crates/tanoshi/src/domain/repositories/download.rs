use async_trait::async_trait;

use thiserror::Error;

use crate::domain::entities::{
    download::{
        DownloadQueue, DownloadQueueEntry, DownloadRequest, DownloadedChapter,
        DownloadedChapterCursor,
    },
    page::Page,
};

#[derive(Debug, Error)]
pub enum DownloadRepositoryError {
    #[error("database error: {0}")]
    DbError(#[from] sqlx::Error),
}

#[async_trait]
pub trait DownloadRepository: Send + Sync {
    async fn notify_download_status_changed(&self) {}

    /// Newest first.
    async fn get_downloaded_chapters(
        &self,
        page: Page<DownloadedChapterCursor>,
    ) -> Result<Vec<DownloadedChapter>, DownloadRepositoryError>;

    async fn get_chapter_downloaded_path(
        &self,
        chapter_id: i64,
    ) -> Result<Option<String>, DownloadRepositoryError>;

    /// Whether another chapter's download is the same file. Chapters with the
    /// same name used to be saved to one archive.
    async fn is_archive_shared(
        &self,
        chapter_id: i64,
        path: &str,
    ) -> Result<bool, DownloadRepositoryError>;

    async fn update_chapter_downloaded_path(
        &self,
        chapter_id: i64,
        path: Option<String>,
    ) -> Result<(), DownloadRepositoryError>;

    /// Requests the download of these chapters, unless they are in the queue
    /// and didn't fail. Returns the accepted ones: those that a source can
    /// provide, and queued ones.
    async fn request_chapters(
        &self,
        chapter_ids: &[i64],
    ) -> Result<Vec<i64>, DownloadRepositoryError>;

    /// Requests the download of those new chapters that a source can provide
    /// and whose manga is in a library.
    async fn request_new_chapters(
        &self,
        chapter_ids: &[i64],
    ) -> Result<(), DownloadRepositoryError>;

    /// Leaves out requests that failed `max_attempts` times.
    async fn get_next_download_request(
        &self,
        max_attempts: u32,
    ) -> Result<Option<DownloadRequest>, DownloadRepositoryError>;

    /// Counts a failed attempt to list the pages.
    async fn retry_download_request(
        &self,
        request: &DownloadRequest,
        retry_at: i64,
        error: &str,
    ) -> Result<(), DownloadRepositoryError>;

    /// Counts a failure of this page and requests its chapter again. The queue
    /// goes on with other chapters until then.
    async fn retry_download(
        &self,
        page_id: i64,
        retry_at: i64,
        error: &str,
    ) -> Result<(), DownloadRepositoryError>;

    /// Ends the request for a chapter whose pages in the queue are still right.
    async fn resume_download(&self, chapter_id: i64) -> Result<(), DownloadRepositoryError>;

    /// Replaces the request for a chapter, and any earlier pages, by its pages.
    /// Does nothing if the request was removed meanwhile.
    async fn insert_download_queue(
        &self,
        chapter_id: i64,
        pages: &[DownloadQueue],
    ) -> Result<(), DownloadRepositoryError>;

    async fn get_single_download_queue(
        &self,
    ) -> Result<Option<DownloadQueue>, DownloadRepositoryError>;

    async fn get_single_chapter_download_status(
        &self,
        chapter_id: i64,
    ) -> Result<bool, DownloadRepositoryError>;

    async fn mark_single_download_queue_as_completed(
        &self,
        id: i64,
    ) -> Result<(), DownloadRepositoryError>;

    async fn reset_chapter_download_progress(
        &self,
        chapter_id: i64,
    ) -> Result<(), DownloadRepositoryError>;

    async fn get_download_queue_last_priority(
        &self,
    ) -> Result<Option<i64>, DownloadRepositoryError>;

    /// The addresses of a chapter's pages.
    async fn get_queued_pages(
        &self,
        chapter_id: i64,
    ) -> Result<Vec<String>, DownloadRepositoryError>;

    async fn get_queued_chapter(
        &self,
        chapter_id: i64,
    ) -> Result<Option<DownloadQueueEntry>, DownloadRepositoryError>;

    /// Of these chapters or of all, followed by the requested ones.
    async fn get_download_queue(
        &self,
        chapter_ids: &[i64],
    ) -> Result<Vec<DownloadQueueEntry>, DownloadRepositoryError>;

    async fn delete_single_chapter_download_queue(
        &self,
        chapter_id: i64,
    ) -> Result<(), DownloadRepositoryError>;

    /// Also deletes the request for it.
    async fn delete_download_queue_by_chapter_id(
        &self,
        id: i64,
    ) -> Result<(), DownloadRepositoryError>;

    /// Swap with the current neighbour in the requested direction. Missing
    /// chapters and moves past either end of the queue leave it unchanged.
    async fn move_chapter_in_queue(
        &self,
        chapter_id: i64,
        up: bool,
    ) -> Result<(), DownloadRepositoryError>;
}
