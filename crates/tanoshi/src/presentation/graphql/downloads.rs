use super::{
    chapter::Chapter,
    guard::{AdminGuard, UserGuard},
};
use crate::{
    application::worker::downloads::pause_file,
    domain::{
        entities::{download::DownloadedChapterCursor, page::Page},
        services::download::DownloadService,
    },
    infrastructure::{config::Config, domain::repositories::download::DownloadRepositoryImpl},
};
use async_graphql::{
    Context, Error, Object, Result, SimpleObject, Subscription,
    connection::{Connection, Edge, EmptyFields, query},
};
use futures::{Stream, StreamExt};
use tanoshi_vm::extension::ExtensionManager;

#[derive(Debug, SimpleObject)]
pub struct DownloadQueueEntry {
    pub source_id: i64,
    pub source_name: String,
    pub manga_id: i64,
    pub manga_title: String,
    pub chapter_id: i64,
    pub chapter_title: String,
    pub downloaded: i64,
    /// Why the last attempt failed. It is tried again later, or at once if its
    /// download is requested. Only for admins, as it can contain addresses
    /// that a source keeps private.
    #[graphql(guard = "AdminGuard")]
    pub error: Option<String>,
    pub total: i64,
    pub priority: i64,
    pub date_added: i64,
}

impl DownloadQueueEntry {
    pub fn new(
        queue: crate::domain::entities::download::DownloadQueueEntry,
        extensions: &ExtensionManager,
    ) -> Self {
        let source_name = if queue.source_name.is_empty() {
            extensions
                .get_source_info(queue.source_id)
                .map_or_else(|_| String::new(), |source| source.name)
        } else {
            queue.source_name
        };
        Self {
            source_id: queue.source_id,
            source_name,
            manga_id: queue.manga_id,
            manga_title: queue.manga_title,
            chapter_id: queue.chapter_id,
            chapter_title: queue.chapter_title,
            downloaded: queue.downloaded,
            error: queue.error,
            total: queue.total,
            priority: queue.priority,
            date_added: queue.date_added.and_utc().timestamp(),
        }
    }
}

#[derive(SimpleObject)]
pub struct DownloadQueueUpdate {
    pub snapshot: bool,
    pub from_version: i64,
    pub version: i64,
    pub updates: Vec<DownloadQueueEntry>,
    pub removed_ids: Vec<i64>,
    pub resync_required: bool,
    pub download_status: bool,
}

#[derive(Default)]
pub struct DownloadSubscriptionRoot;

#[Subscription(guard = "AdminGuard")]
impl DownloadSubscriptionRoot {
    async fn download_queue_updates(
        &self,
        ctx: &Context<'_>,
    ) -> Result<impl Stream<Item = DownloadQueueUpdate> + use<>> {
        let service = ctx.data::<DownloadService<DownloadRepositoryImpl>>()?;
        let path = pause_file(&ctx.data::<Config>()?.download_path);
        let extensions = ctx.data::<ExtensionManager>()?.clone();
        let stream = service.subscribe_download_queue().await?;
        Ok(stream.map(move |update| {
            let outgoing = DownloadQueueUpdate {
                snapshot: update.snapshot,
                from_version: update.from_version,
                version: update.version,
                updates: update
                    .updates
                    .into_iter()
                    .map(|entry| DownloadQueueEntry::new(entry, &extensions))
                    .collect(),
                removed_ids: update.removed_ids,
                resync_required: update.resync_required,
                download_status: !path.exists(),
            };
            // Formatting and collecting chapter summaries happen only when
            // this log target has debug enabled.
            debug!(
                target: "tanoshi::download_queue",
                "queue outgoing: snapshot={} from_version={} version={} updates={} removed={} download_status={} resync_required={} chapters(id,downloaded,total,priority)={:?} removed_ids={:?}",
                outgoing.snapshot,
                outgoing.from_version,
                outgoing.version,
                outgoing.updates.len(),
                outgoing.removed_ids.len(),
                outgoing.download_status,
                outgoing.resync_required,
                outgoing.updates.iter().map(|row| (row.chapter_id, row.downloaded, row.total, row.priority)).collect::<Vec<_>>(),
                outgoing.removed_ids,
            );
            outgoing
        }))
    }
}

#[derive(Default)]
pub struct DownloadRoot;

#[Object(guard = "AdminGuard")]
impl DownloadRoot {
    async fn download_status(&self, ctx: &Context<'_>) -> Result<bool> {
        let download_path = &ctx.data::<Config>()?.download_path;

        let status = ctx
            .data::<DownloadService<DownloadRepositoryImpl>>()?
            .get_download_status(download_path);

        Ok(status)
    }

    async fn download_queue(&self, ctx: &Context<'_>) -> Result<Vec<DownloadQueueEntry>> {
        let extensions = ctx.data::<ExtensionManager>()?;
        let queue = ctx
            .data::<DownloadService<DownloadRepositoryImpl>>()?
            .get_download_queue(vec![])
            .await?
            .into_iter()
            .map(|entry| DownloadQueueEntry::new(entry, extensions))
            .collect();

        Ok(queue)
    }

    async fn get_downloaded_chapters(
        &self,
        ctx: &Context<'_>,
        after: Option<String>,
        before: Option<String>,
        first: Option<i32>,
        last: Option<i32>,
    ) -> Result<Connection<DownloadedChapterCursor, Chapter, EmptyFields, EmptyFields>> {
        let download_svc = ctx.data::<DownloadService<DownloadRepositoryImpl>>()?;
        query(
            after,
            before,
            first,
            last,
            |after: Option<DownloadedChapterCursor>, before, first, last| async move {
                let edges = download_svc
                    .get_downloaded_chapters(Page::new(after, before, first, last)?)
                    .await?;

                let mut has_previous_page = false;
                if let Some(e) = edges.first() {
                    has_previous_page = !download_svc
                        .get_downloaded_chapters(Page::previous_entry(e.cursor()))
                        .await?
                        .is_empty();
                }

                let mut has_next_page = false;
                if let Some(e) = edges.last() {
                    has_next_page = !download_svc
                        .get_downloaded_chapters(Page::next_entry(e.cursor()))
                        .await?
                        .is_empty();
                }

                let mut connection = Connection::new(has_previous_page, has_next_page);
                connection.edges.extend(edges.into_iter().map(|e| {
                    Edge::new(
                        e.cursor(),
                        Chapter {
                            id: e.id,
                            source_id: e.source_id,
                            manga_id: e.manga_id,
                            title: e.title,
                            path: e.path,
                            number: e.number,
                            scanlator: e.scanlator,
                            uploaded: e.uploaded,
                            date_added: e.date_added,
                            read_progress: None,
                            downloaded_path: e.downloaded_path,
                            removed_at: e.removed_at,
                            next: None,
                            prev: None,
                        },
                    )
                }));

                Ok::<_, Error>(connection)
            },
        )
        .await
    }
}

#[derive(Default)]
pub struct DownloadMutationRoot;

#[Object(guard = "AdminGuard")]
impl DownloadMutationRoot {
    /// Seed bogus queue entries for a manual responsiveness test. Pause downloads first.
    async fn seed_download_queue_repro(
        &self,
        ctx: &Context<'_>,
        run_id: String,
        #[graphql(default = 5000)] chapters: i64,
        #[graphql(default = 30)] pages_per_chapter: i64,
    ) -> Result<Vec<i64>> {
        let service = ctx.data::<DownloadService<DownloadRepositoryImpl>>()?;
        if service.get_download_status(&ctx.data::<Config>()?.download_path) {
            return Err("Pause downloads before seeding a queue test".into());
        }
        Ok(service
            .seed_queue_repro(&run_id, chapters, pages_per_chapter)
            .await?)
    }

    /// Remove the remaining dummy entries belonging to one test run.
    async fn clear_download_queue_repro(&self, ctx: &Context<'_>, run_id: String) -> Result<i64> {
        Ok(ctx
            .data::<DownloadService<DownloadRepositoryImpl>>()?
            .clear_queue_repro(&run_id)
            .await?)
    }

    async fn pause_download(&self, ctx: &Context<'_>) -> Result<bool> {
        let download_path = &ctx.data::<Config>()?.download_path;

        ctx.data::<DownloadService<DownloadRepositoryImpl>>()?
            .change_download_status(download_path, false)
            .await?;

        Ok(true)
    }

    async fn resume_download(&self, ctx: &Context<'_>) -> Result<bool> {
        let download_path = &ctx.data::<Config>()?.download_path;

        ctx.data::<DownloadService<DownloadRepositoryImpl>>()?
            .change_download_status(download_path, true)
            .await?;

        Ok(true)
    }

    /// Returns the chapters that will be downloaded, which the queue now shows.
    /// The others are unknown or not available from their source.
    #[graphql(guard = "UserGuard")]
    async fn download_chapters(&self, ctx: &Context<'_>, ids: Vec<i64>) -> Result<Vec<i64>> {
        Ok(ctx
            .data::<DownloadService<DownloadRepositoryImpl>>()?
            .download_chapters(ids)
            .await?)
    }

    async fn remove_chapters_from_queue(&self, ctx: &Context<'_>, ids: Vec<i64>) -> Result<i64> {
        let len = ids.len() as i64;
        ctx.data::<DownloadService<DownloadRepositoryImpl>>()?
            .remove_chapters_from_queue(ids)
            .await?;

        Ok(len)
    }

    async fn remove_downloaded_chapters(&self, ctx: &Context<'_>, ids: Vec<i64>) -> Result<i64> {
        let len = ids.len() as i64;
        ctx.data::<DownloadService<DownloadRepositoryImpl>>()?
            .remove_downloaded_chapters(ids)
            .await?;

        Ok(len)
    }

    async fn move_chapter_in_queue(&self, ctx: &Context<'_>, id: i64, up: bool) -> Result<bool> {
        ctx.data::<DownloadService<DownloadRepositoryImpl>>()?
            .move_chapter_in_queue(id, up)
            .await?;

        Ok(true)
    }
}
