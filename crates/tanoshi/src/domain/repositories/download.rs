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

    async fn get_next_download_request(
        &self,
    ) -> Result<Option<DownloadRequest>, DownloadRepositoryError>;

    /// Counts a failed attempt.
    async fn retry_download_request(
        &self,
        chapter_id: i64,
        retry_at: i64,
    ) -> Result<(), DownloadRepositoryError>;

    async fn delete_download_request(&self, chapter_id: i64)
    -> Result<(), DownloadRepositoryError>;

    /// Also ends the requests for these chapters.
    async fn insert_download_queue(
        &self,
        items: &[DownloadQueue],
    ) -> Result<(), DownloadRepositoryError>;

    async fn get_single_download_queue(
        &self,
    ) -> Result<Option<DownloadQueue>, DownloadRepositoryError>;

    async fn get_single_chapter_download_status(
        &self,
        chapter_id: i64,
    ) -> Result<bool, DownloadRepositoryError>;

    /// True when the chapter is no longer eligible for automatic retries.
    async fn record_validation_failure(&self, id: i64) -> Result<bool, DownloadRepositoryError>;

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

    async fn get_download_queue(
        &self,
        chapter_ids: &[i64],
    ) -> Result<Vec<DownloadQueueEntry>, DownloadRepositoryError>;

    async fn delete_single_chapter_download_queue(
        &self,
        chapter_id: i64,
    ) -> Result<(), DownloadRepositoryError>;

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
