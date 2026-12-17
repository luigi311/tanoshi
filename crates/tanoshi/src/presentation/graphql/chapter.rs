use super::{
    common::ReadProgress,
    downloads::DownloadQueueEntry,
    loader::{ChapterDownloadQueueId, MangaId, UserHistoryId},
    manga::Manga,
    source::Source,
};
use crate::{
    domain::services::{
        chapter::ChapterService,
        image::{ImageError, ImageService},
        source::SourceService,
    },
    infrastructure::{
        auth::Claims,
        config::Config,
        domain::repositories::{
            chapter::ChapterRepositoryImpl, image::ImageRepositoryImpl,
            image_cache::ImageCacheRepositoryImpl, source::SourceRepositoryImpl,
        },
    },
    presentation::graphql::schema::DatabaseLoader,
};
use async_graphql::{dataloader::DataLoader, Context, Object, Result};
use chrono::{NaiveDateTime, Utc};
use rayon::iter::{IntoParallelRefMutIterator, ParallelIterator};
use tanoshi_vm::extension::ExtensionManager;

pub enum DownloadStatus {
    Downloading,
    Downloaded,
}

/// A type represent chapter, normalized across source
#[derive(Debug, Clone)]
pub struct Chapter {
    pub id: i64,
    pub source_id: i64,
    pub manga_id: i64,
    pub title: String,
    pub path: String,
    pub number: f64,
    pub scanlator: String,
    pub uploaded: chrono::NaiveDateTime,
    pub date_added: chrono::NaiveDateTime,
    pub read_progress: Option<ReadProgress>,
    pub downloaded_path: Option<String>,
    pub removed_at: Option<chrono::NaiveDateTime>,
    pub next: Option<i64>,
    pub prev: Option<i64>,
}

#[allow(deprecated)]
impl From<tanoshi_lib::models::ChapterInfo> for Chapter {
    fn from(ch: tanoshi_lib::models::ChapterInfo) -> Self {
        Self {
            id: 0,
            source_id: ch.source_id,
            manga_id: 0,
            title: ch.title,
            path: ch.path,
            number: ch.number,
            scanlator: ch.scanlator.unwrap_or_default(),
            uploaded: chrono::NaiveDateTime::from_timestamp_opt(ch.uploaded, 0).unwrap_or_default(),
            date_added: Utc::now().naive_utc(),
            read_progress: None,
            downloaded_path: None,
            removed_at: None,
            next: None,
            prev: None,
        }
    }
}

impl From<crate::domain::entities::chapter::Chapter> for Chapter {
    fn from(val: crate::domain::entities::chapter::Chapter) -> Self {
        Self {
            id: val.id,
            source_id: val.source_id,
            manga_id: val.manga_id,
            title: val.title,
            path: val.path,
            number: val.number,
            scanlator: val.scanlator,
            uploaded: val.uploaded,
            date_added: val.date_added,
            read_progress: None,
            downloaded_path: val.downloaded_path,
            removed_at: val.removed_at,
            next: val.next,
            prev: val.prev,
        }
    }
}

impl From<Chapter> for crate::domain::entities::chapter::Chapter {
    fn from(val: Chapter) -> Self {
        Self {
            id: val.id,
            source_id: val.source_id,
            manga_id: val.manga_id,
            title: val.title,
            path: val.path,
            number: val.number,
            scanlator: val.scanlator,
            uploaded: val.uploaded,
            date_added: val.date_added,
            downloaded_path: val.downloaded_path,
            removed_at: val.removed_at,
            next: val.next,
            prev: val.prev,
        }
    }
}

#[Object]
impl Chapter {
    async fn id(&self) -> i64 {
        self.id
    }

    async fn title(&self) -> String {
        self.title.clone()
    }

    async fn path(&self) -> String {
        self.path.clone()
    }

    async fn number(&self) -> f64 {
        self.number
    }

    async fn scanlator(&self) -> String {
        self.scanlator.clone()
    }

    async fn prev(&self) -> Option<i64> {
        self.prev
    }

    async fn next(&self) -> Option<i64> {
        self.next
    }

    async fn read_progress(&self, ctx: &Context<'_>) -> Result<Option<ReadProgress>> {
        let user = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        let loader = ctx.data::<DataLoader<DatabaseLoader>>()?;
        Ok(loader.load_one(UserHistoryId(user.sub, self.id)).await?)
    }

    async fn uploaded(&self) -> NaiveDateTime {
        self.uploaded
    }

    async fn date_added(&self) -> chrono::NaiveDateTime {
        self.date_added
    }

    async fn source(&self, ctx: &Context<'_>) -> Result<Source> {
        let source = ctx
            .data::<SourceService<SourceRepositoryImpl>>()?
            .get_source_by_id(self.source_id)
            .await?
            .into();

        Ok(source)
    }

    async fn manga(&self, ctx: &Context<'_>) -> Result<Manga> {
        let loader = ctx.data::<DataLoader<DatabaseLoader>>()?;
        loader
            .load_one(MangaId(self.manga_id))
            .await?
            .ok_or_else(|| "manga not found".into())
    }

    async fn pages(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "fetch from source", default = false)] _fetch: bool,
        #[graphql(desc = "encrypt url", default = true)] encrypt: bool,
    ) -> Result<Vec<String>> {
        let mut pages = ctx
            .data::<ChapterService<ChapterRepositoryImpl>>()?
            .fetch_chapter_pages(
                self.source_id,
                &self.path,
                &self.downloaded_path,
                self.removed_at.is_some(),
            )
            .await?;

        let image_svc =
            ctx.data::<ImageService<ImageCacheRepositoryImpl, ImageRepositoryImpl>>()?;

        if encrypt {
            let secret = &ctx.data::<Config>()?.secret;
            let is_downloaded = self.downloaded_path.is_some();
            pages.par_iter_mut().try_for_each(|p| -> std::result::Result<(), ImageError> {
                *p = if is_downloaded {
                    image_svc.downloaded_link(secret, self.source_id, p)?
                } else {
                    image_svc.link(secret, self.source_id, p)?
                };
                Ok(())
            })?;
        }

        Ok(pages)
    }

    async fn downloaded_path(&self) -> Option<String> {
        self.downloaded_path.clone()
    }

    /// The source no longer lists this chapter. It can only be read if it is
    /// downloaded.
    async fn is_removed(&self) -> bool {
        self.removed_at.is_some()
    }

    async fn download_status(&self, ctx: &Context<'_>) -> Result<Option<DownloadQueueEntry>> {
        let queue = ctx
            .data::<DataLoader<DatabaseLoader>>()?
            .load_one(ChapterDownloadQueueId(self.id))
            .await?;
        let extensions = ctx.data::<ExtensionManager>()?;

        Ok(queue.map(|entry| DownloadQueueEntry::new(entry, extensions)))
    }
}
