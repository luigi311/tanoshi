use std::{io::ErrorKind, path::Path};

use crate::{
    application::worker::downloads::{Command as DownloadCommand, DownloadSender, pause_file},
    domain::{
        entities::download::{DownloadQueueEntry, DownloadQueueUpdate, DownloadedChapter},
        repositories::download::{DownloadRepository, DownloadRepositoryError},
    },
};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("repository error: {0}")]
    RepositoryError(#[from] DownloadRepositoryError),
    #[error("failed to pause downloads: {0}")]
    Pause(std::io::Error),
    #[error("failed to resume downloads: {0}")]
    Resume(std::io::Error),
    #[error("failed to delete {path}: {source}")]
    RemoveFile {
        path: String,
        source: std::io::Error,
    },
    #[error("other error: {0}")]
    OtherError(#[from] anyhow::Error),
}

pub struct DownloadService<R>
where
    R: DownloadRepository,
{
    repo: R,
    download_sender: DownloadSender,
}

impl<R> DownloadService<R>
where
    R: DownloadRepository,
{
    pub fn new(repo: R, download_sender: DownloadSender) -> Self {
        Self {
            repo,
            download_sender,
        }
    }

    pub async fn get_downloaded_chapters(
        &self,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
        first: Option<usize>,
        last: Option<usize>,
    ) -> Result<Vec<DownloadedChapter>, DownloadError> {
        let chapters = if let Some(first) = first {
            self.repo
                .get_first_downloaded_chapters(
                    after_timestamp,
                    after_id,
                    before_timestamp,
                    before_id,
                    first as i32,
                )
                .await?
        } else if let Some(last) = last {
            self.repo
                .get_last_downloaded_chapters(
                    after_timestamp,
                    after_id,
                    before_timestamp,
                    before_id,
                    last as i32,
                )
                .await?
        } else {
            self.repo
                .get_downloaded_chapters(after_timestamp, after_id, before_timestamp, before_id)
                .await?
        };

        Ok(chapters)
    }

    pub fn get_download_status<P: AsRef<Path>>(&self, download_path: P) -> bool {
        !pause_file(download_path).exists()
    }

    /// Pauses or resumes downloads. If the pause file can't be changed, they
    /// stay as they were and clients are not notified.
    pub async fn change_download_status<P: AsRef<Path>>(
        &self,
        download_path: P,
        status: bool,
    ) -> Result<(), DownloadError> {
        let pause_path = pause_file(&download_path);

        if status {
            match tokio::fs::remove_file(pause_path).await {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(DownloadError::Resume(error));
                }
                _ => {}
            }
        } else {
            // The folder may only be created by the first download.
            tokio::fs::create_dir_all(&download_path)
                .await
                .map_err(DownloadError::Pause)?;
            tokio::fs::write(pause_path, b"")
                .await
                .map_err(DownloadError::Pause)?;
        }
        self.repo.notify_download_status_changed().await;

        if status {
            self.download_sender
                .send(DownloadCommand::Download)
                .map_err(|_| {
                    DownloadError::OtherError(anyhow::anyhow!("failed to send download command"))
                })?;
        }

        Ok(())
    }

    pub async fn get_download_queue(
        &self,
        chapter_ids: Vec<i64>,
    ) -> Result<Vec<DownloadQueueEntry>, DownloadError> {
        let queue = self.repo.get_download_queue(&chapter_ids).await?;

        Ok(queue)
    }

    pub async fn download_chapters(&self, chapter_ids: Vec<i64>) -> Result<(), DownloadError> {
        for chapter_id in chapter_ids {
            self.download_sender
                .send(DownloadCommand::InsertIntoQueue(chapter_id))
                .map_err(|_| {
                    DownloadError::OtherError(anyhow::anyhow!("failed to send download queue"))
                })?;
        }

        self.download_sender
            .send(DownloadCommand::Download)
            .map_err(|_| {
                DownloadError::OtherError(anyhow::anyhow!("failed to send download command"))
            })?;

        Ok(())
    }

    pub async fn move_chapter_in_queue(
        &self,
        chapter_id: i64,
        up: bool,
    ) -> Result<(), DownloadError> {
        self.repo.move_chapter_in_queue(chapter_id, up).await?;

        Ok(())
    }

    pub async fn remove_chapters_from_queue(
        &self,
        chapter_ids: Vec<i64>,
    ) -> Result<(), DownloadError> {
        for chapter_id in chapter_ids {
            // Preserve the archive's names before removing its queue rows.
            let chapter = self.repo.get_download_queue(&[chapter_id]).await?;
            self.repo
                .delete_download_queue_by_chapter_id(chapter_id)
                .await?;
            // Cleanup is best-effort; a stopped worker must not interrupt removal.
            if let Some(chapter) = chapter.into_iter().next()
                && let Err(error) = self
                    .download_sender
                    .send(DownloadCommand::CleanupCancelledChapter(chapter))
            {
                warn!("failed to send cleanup for cancelled chapter {chapter_id}: {error}");
            }
        }

        Ok(())
    }

    pub async fn remove_downloaded_chapters(
        &self,
        chapter_ids: Vec<i64>,
    ) -> Result<(), DownloadError> {
        let mut result = Ok(());
        for chapter_id in chapter_ids {
            let Some(path) = self.repo.get_chapter_downloaded_path(chapter_id).await? else {
                continue;
            };
            if !self.repo.is_archive_shared(chapter_id, &path).await?
                && let Err(source) = tokio::fs::remove_file(&path).await
                && source.kind() != ErrorKind::NotFound
            {
                // Keep the record of a file that is still there, and go on
                // with the other chapters.
                error!("error removing downloaded file {path}: {source}");
                result = result.and(Err(DownloadError::RemoveFile { path, source }));
                continue;
            }

            self.repo
                .update_chapter_downloaded_path(chapter_id, None)
                .await?;
        }

        result
    }
}

impl
    DownloadService<crate::infrastructure::domain::repositories::download::DownloadRepositoryImpl>
{
    pub async fn subscribe_download_queue(
        &self,
    ) -> Result<impl futures::Stream<Item = DownloadQueueUpdate> + Send + use<>, DownloadError>
    {
        Ok(self.repo.subscribe_download_queue().await?)
    }

    pub async fn seed_queue_repro(
        &self,
        run_id: &str,
        chapters: i64,
        pages_per_chapter: i64,
    ) -> Result<Vec<i64>, DownloadError> {
        Ok(self
            .repo
            .seed_queue_repro(run_id, chapters, pages_per_chapter)
            .await?)
    }

    pub async fn clear_queue_repro(&self, run_id: &str) -> Result<i64, DownloadError> {
        Ok(self.repo.clear_queue_repro(run_id).await?)
    }
}
