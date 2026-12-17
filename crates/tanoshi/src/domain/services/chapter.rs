use std::path::Path;

use crate::{
    domain::{
        entities::chapter::Chapter,
        repositories::chapter::{ChapterRepository, ChapterRepositoryError},
    },
    infrastructure::local,
};

use rayon::iter::{IntoParallelIterator, ParallelIterator};
use tanoshi_vm::prelude::ExtensionManager;
use thiserror::Error;
use tokio::task::JoinError;

#[derive(Debug, Error)]
pub enum ChapterError {
    #[error("repository error: {0}")]
    RepositoryError(#[from] ChapterRepositoryError),
    #[error("this chapter is no longer available from its source and was not downloaded")]
    Unavailable,
    #[error("the downloaded file is missing or damaged, download this chapter again")]
    UnreadableDownload,
    #[error(
        "the downloaded file is missing or damaged, and this chapter is no longer available from its source"
    )]
    UnreadableRemovedDownload,
    #[error("other error: {0}")]
    Other(#[from] anyhow::Error),
}

impl From<JoinError> for ChapterError {
    fn from(e: JoinError) -> Self {
        Self::Other(anyhow::anyhow!("{e}"))
    }
}

pub struct ChapterService<R>
where
    R: ChapterRepository,
{
    repo: R,
    extension_manager: ExtensionManager,
}

impl<R> ChapterService<R>
where
    R: ChapterRepository,
{
    pub fn new(repo: R, extension_manager: ExtensionManager) -> Self {
        Self {
            repo,
            extension_manager,
        }
    }

    pub async fn fetch_chapter_by_id(&self, id: i64) -> Result<Chapter, ChapterError> {
        let chapter = self.repo.get_chapter_by_id(id).await?;

        Ok(chapter)
    }

    pub async fn fetch_chapters_by_manga_id(
        &self,
        source_id: i64,
        path: &str,
        manga_id: i64,
        user_id: Option<i64>,
        refresh: bool,
    ) -> Result<Vec<Chapter>, ChapterError> {
        if !refresh {
            let chapters = self
                .repo
                .get_visible_chapters_by_manga_id(manga_id, user_id)
                .await?;
            if !chapters.is_empty() {
                return Ok(chapters);
            }
        }
        self.refresh_chapters(source_id, path, manga_id).await?;
        Ok(self
            .repo
            .get_visible_chapters_by_manga_id(manga_id, user_id)
            .await?)
    }

    /// Returns how many chapters the source listed, even when an empty
    /// response leaves cached chapters visible.
    pub async fn refresh_chapters(
        &self,
        source_id: i64,
        path: &str,
        manga_id: i64,
    ) -> Result<usize, ChapterError> {
        let chapters: Vec<Chapter> = self
            .extension_manager
            .get_chapters(source_id, path.to_string())
            .await?
            .into_par_iter()
            .map(|c| {
                let mut chapter: Chapter = c.into();
                chapter.manga_id = manga_id;
                chapter
            })
            .collect();
        self.repo
            .sync_chapters(source_id, manga_id, &chapters)
            .await?;
        Ok(chapters.len())
    }

    pub async fn fetch_chapter_pages(
        &self,
        source_id: i64,
        path: &str,
        downloaded_path: &Option<String>,
        is_removed: bool,
    ) -> Result<Vec<String>, ChapterError> {
        let pages = if let Some(downloaded_path) = downloaded_path.clone() {
            let result = tokio::task::spawn_blocking({
                let path = downloaded_path.clone();
                move || local::get_pages_from_archive(Path::new(&path))
            })
            .await?;
            match result {
                Ok(pages) if !pages.is_empty() => pages,
                result => {
                    let reason = result.map_or_else(|e| format!("{e:#}"), |_| "no pages".into());
                    error!("failed to read download {downloaded_path}: {reason}");
                    return Err(if is_removed {
                        ChapterError::UnreadableRemovedDownload
                    } else {
                        ChapterError::UnreadableDownload
                    });
                }
            }
        } else if is_removed {
            return Err(ChapterError::Unavailable);
        } else {
            self.extension_manager
                .get_pages(source_id, path.to_string())
                .await?
        };

        Ok(pages)
    }

    pub async fn delete_chapter(&self, chapter_id: i64) -> Result<(), ChapterError> {
        self.repo.delete_chapter_by_id(chapter_id).await?;

        Ok(())
    }
}
