use async_trait::async_trait;

use thiserror::Error;

use crate::domain::entities::chapter::{Chapter, ChapterChanges};

#[derive(Debug, Error)]
pub enum ChapterRepositoryError {
    #[error("database error: {0}")]
    DbError(#[from] sqlx::Error),
    #[error("source {expected} returned a chapter of source {actual}")]
    SourceMismatch { expected: i64, actual: i64 },
}

#[async_trait]
pub trait ChapterRepository: Send + Sync {
    /// Saves a source's chapter list and marks the manga's other chapters as
    /// removed, keeping their history and downloads. A chapter that is listed
    /// again is restored. An empty list is more likely a source problem than a
    /// real change, so it does nothing.
    /// A list containing another source's chapters is refused.
    ///
    /// New chapters of a manga in a library are kept for `get_new_chapters`.
    async fn sync_chapters(
        &self,
        source_id: i64,
        manga_id: i64,
        chapters: &[Chapter],
    ) -> Result<ChapterChanges, ChapterRepositoryError>;

    /// The chapters that still have to be announced, of one manga or of all.
    async fn get_new_chapters(
        &self,
        manga_id: Option<i64>,
    ) -> Result<Vec<Chapter>, ChapterRepositoryError>;

    async fn delete_new_chapter(&self, chapter_id: i64) -> Result<(), ChapterRepositoryError>;

    /// Asks for the download of all new chapters that a source can provide.
    async fn request_new_chapters(&self) -> Result<(), ChapterRepositoryError>;

    async fn get_chapter_by_id(&self, id: i64) -> Result<Chapter, ChapterRepositoryError>;

    async fn get_chapter_by_source_id_path(
        &self,
        source_id: i64,
        path: &str,
    ) -> Result<Chapter, ChapterRepositoryError>;

    /// Chapters to show a user: those the source lists, and removed ones that
    /// are downloaded or that the user has read.
    async fn get_visible_chapters_by_manga_id(
        &self,
        manga_id: i64,
        user_id: Option<i64>,
    ) -> Result<Vec<Chapter>, ChapterRepositoryError>;

    /// The lowest-numbered chapter that can be opened.
    async fn get_first_readable_chapter(
        &self,
        manga_id: i64,
    ) -> Result<Option<Chapter>, ChapterRepositoryError>;

    /// Permanently deletes a chapter along with its reading history.
    async fn delete_chapter_by_id(&self, chapter_id: i64) -> Result<(), ChapterRepositoryError>;
}
