use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    path::Path,
    str::FromStr,
    time::Duration,
};

use futures::{StreamExt, TryStreamExt};
use rayon::prelude::*;
use serde::Deserialize;

use tanoshi_lib::prelude::Version;
use tanoshi_vm::extension::{ExtensionError, ExtensionManager, RequestPriority};

use crate::{
    domain::{
        entities::{chapter::Chapter, manga::Manga},
        repositories::{
            chapter::{ChapterRepository, ChapterRepositoryError},
            library::LibraryRepository,
            manga::MangaRepository,
        },
        services::download::DownloadService,
    },
    infrastructure::{
        domain::repositories::{
            download::DownloadRepositoryImpl, image_cache::ImageCacheRepositoryImpl,
            user::UserRepositoryImpl,
        },
        notification::Notification,
    },
};
use tokio::{
    sync::Notify,
    task::JoinHandle,
    time::{self, Instant},
};

#[cfg(test)]
#[path = "updates_tests.rs"]
mod tests;

const SOURCE_UPDATE_FAILURE_THRESHOLD: usize = 3;
/// How many new chapters a web client can be behind before it misses some.
const UPDATE_BUFFER: usize = 1_000;
/// How often to look for chapters that were saved without the worker.
const ANNOUNCE_INTERVAL: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(60)
};
/// How often release builds may check the library at most.
const MIN_UPDATE_PERIOD: Duration = Duration::from_secs(3600);
const UPDATE_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const UPDATE_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

enum MangaUpdateOutcome {
    Success,
    ItemFailure(anyhow::Error),
    SourceFailure(anyhow::Error),
}

#[derive(Debug, Default)]
struct SourceUpdateSummary {
    checked: usize,
    succeeded: usize,
    failed: usize,
    skipped: usize,
}

struct SourceUpdateResult {
    summary: SourceUpdateSummary,
    first_error: Option<anyhow::Error>,
}

/// How often to check the library, if at all: `update_interval` is 0 to turn
/// it off.
fn update_period(seconds: u64, release: bool) -> Option<Duration> {
    let period = Duration::from_secs(seconds);
    match seconds {
        0 => None,
        _ if release => Some(period.max(MIN_UPDATE_PERIOD)),
        _ => Some(period),
    }
}

fn is_operational_source_failure(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<ExtensionError>().is_some())
        || error.chain().any(|cause| {
            cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|error| {
                    error.is_connect()
                        || error.is_request()
                        || error.is_status()
                        || error.is_timeout()
                })
        })
}

fn handle_chapter_repository_error(
    manga: &Manga,
    operation: &'static str,
    error: ChapterRepositoryError,
) -> Result<MangaUpdateOutcome, anyhow::Error> {
    error!(
        "error {operation} for {}, source {}, reason: {error}",
        manga.title, manga.source_id
    );
    if matches!(&error, ChapterRepositoryError::DbError(_)) {
        Err(anyhow::anyhow!(
            "chapter repository {operation} failed for manga {}: {error}",
            manga.id
        ))
    } else {
        Ok(MangaUpdateOutcome::ItemFailure(error.into()))
    }
}

#[derive(Debug, Clone)]
pub struct ChapterUpdate {
    pub manga: Manga,
    pub chapter: Chapter,
    pub users: HashSet<i64>,
}

pub type ChapterUpdateReceiver = tokio::sync::broadcast::Receiver<ChapterUpdate>;
pub type ChapterUpdateSender = tokio::sync::broadcast::Sender<ChapterUpdate>;

pub enum ChapterUpdateCommand {
    All(tokio::sync::oneshot::Sender<Result<(), anyhow::Error>>),
    Manga(i64, tokio::sync::oneshot::Sender<Result<(), anyhow::Error>>),
    Library(i64, tokio::sync::oneshot::Sender<Result<(), anyhow::Error>>),
}

impl Display for ChapterUpdateCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChapterUpdateCommand::All(_) => write!(f, "ChapterUpdateCommand::All"),
            ChapterUpdateCommand::Manga(id, _) => write!(f, "ChapterUpdateCommand::Manga({id})"),
            ChapterUpdateCommand::Library(id, _) => {
                write!(f, "ChapterUpdateCommand::Library({id})")
            }
        }
    }
}

pub type ChapterUpdateCommandReceiver = flume::Receiver<ChapterUpdateCommand>;
pub type ChapterUpdateCommandSender = flume::Sender<ChapterUpdateCommand>;

#[derive(Debug, Clone, Deserialize)]
pub struct SourceInfo {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub version: String,
    pub icon: String,
    pub nsfw: bool,
}

struct UpdatesWorker<C, M, L>
where
    C: ChapterRepository + 'static,
    M: MangaRepository + 'static,
    L: LibraryRepository + 'static,
{
    period: Option<Duration>,
    max_concurrent_sources: usize,
    client: reqwest::Client,
    library_repo: L,
    manga_repo: M,
    chapter_repo: C,
    extensions: ExtensionManager,
    notifier: Notification<UserRepositoryImpl>,
    extension_repository: String,
    image_cache: ImageCacheRepositoryImpl,
    broadcast_tx: ChapterUpdateSender,
    /// Set if new chapters are downloaded.
    auto_download: Option<DownloadService<DownloadRepositoryImpl>>,
    command_rx: ChapterUpdateCommandReceiver,
    /// Wakes `announce`.
    new_chapters: Notify,
}

impl<C, M, L> UpdatesWorker<C, M, L>
where
    C: ChapterRepository + 'static,
    M: MangaRepository + 'static,
    L: LibraryRepository + 'static,
{
    #[allow(clippy::too_many_arguments)]
    fn new<P: AsRef<Path>>(
        period: u64,
        max_concurrent_sources: usize,
        library_repo: L,
        manga_repo: M,
        chapter_repo: C,
        extensions: ExtensionManager,
        notifier: Notification<UserRepositoryImpl>,
        extension_repository: String,
        broadcast_tx: ChapterUpdateSender,
        auto_download: Option<DownloadService<DownloadRepositoryImpl>>,
        cache_path: P,
    ) -> (Self, ChapterUpdateCommandSender) {
        let period = update_period(period, cfg!(not(debug_assertions)));
        match period {
            Some(period) => info!("checking the library every {} seconds", period.as_secs()),
            None => info!("not checking the library by itself, as update_interval is 0"),
        }
        let max_concurrent_sources = max_concurrent_sources.max(1);
        info!("updating up to {max_concurrent_sources} sources concurrently");
        let client = reqwest::Client::builder()
            .connect_timeout(UPDATE_HTTP_CONNECT_TIMEOUT)
            .timeout(UPDATE_HTTP_TIMEOUT)
            .build()
            .expect("failed to build update worker HTTP client");

        let (command_tx, command_rx) = flume::bounded(0);

        (
            Self {
                period,
                max_concurrent_sources,
                client,
                library_repo,
                manga_repo,
                chapter_repo,
                extensions,
                notifier,
                extension_repository,
                image_cache: ImageCacheRepositoryImpl::new(cache_path),
                broadcast_tx,
                auto_download,
                command_rx,
                new_chapters: Notify::new(),
            },
            command_tx,
        )
    }

    /// Checks the library of one user, or of all.
    async fn check_library(
        &self,
        user_id: Option<i64>,
        run_kind: &str,
        priority: RequestPriority,
    ) -> Result<(), anyhow::Error> {
        let mangas = match user_id {
            Some(user_id) => self.library_repo.get_manga_from_user_library_stream(user_id),
            None => self.library_repo.get_manga_from_all_users_library_stream(),
        };
        self.check_chapter_update(mangas.try_collect().await?, run_kind, priority)
            .await
    }

    async fn check_manga(&self, manga_id: i64) -> Result<(), anyhow::Error> {
        let manga = self.manga_repo.get_manga_by_id(manga_id).await?;
        let run_kind = format!("manual-manga:{manga_id}");
        self.check_chapter_update(vec![manga], &run_kind, RequestPriority::High)
            .await
    }

    /// An error if any manga couldn't be checked, after checking the others.
    async fn check_chapter_update(
        &self,
        mangas: Vec<Manga>,
        run_kind: &str,
        priority: RequestPriority,
    ) -> Result<(), anyhow::Error> {
        let mut mangas_by_source: HashMap<i64, Vec<Manga>> = HashMap::new();
        for manga in mangas {
            mangas_by_source
                .entry(manga.source_id)
                .or_default()
                .push(manga);
        }

        let mut source_updates = futures::stream::iter(mangas_by_source)
            .map(|(source_id, mangas)| async move {
                let result = self.check_source_updates(source_id, mangas, priority).await;
                (source_id, result)
            })
            .buffer_unordered(self.max_concurrent_sources);
        let mut first_error = None;
        let mut source_summaries = Vec::new();

        while let Some((source_id, result)) = source_updates.next().await {
            source_summaries.push((source_id, result.summary));
            first_error = first_error.or(result.first_error);
        }

        source_summaries.sort_unstable_by_key(|(source_id, _)| *source_id);
        let mut run_summary = SourceUpdateSummary::default();
        for (source_id, summary) in source_summaries {
            info!(
                "UPDATE SOURCE SUMMARY: mode={run_kind} source_id={source_id} checked={} succeeded={} failed={} skipped={}",
                summary.checked, summary.succeeded, summary.failed, summary.skipped
            );
            run_summary.checked += summary.checked;
            run_summary.succeeded += summary.succeeded;
            run_summary.failed += summary.failed;
            run_summary.skipped += summary.skipped;
        }
        info!(
            "UPDATE RUN SUMMARY: mode={run_kind} checked={} succeeded={} failed={} skipped={}",
            run_summary.checked,
            run_summary.succeeded,
            run_summary.failed,
            run_summary.skipped
        );

        let total = run_summary.checked + run_summary.skipped;
        match first_error {
            None => Ok(()),
            Some(error) if total <= 1 => Err(error),
            Some(error) => {
                let failed = run_summary.failed + run_summary.skipped;
                Err(error.context(format!("{failed} of {total} manga couldn't be checked")))
            }
        }
    }

    async fn check_source_updates(
        &self,
        source_id: i64,
        mangas: Vec<Manga>,
        priority: RequestPriority,
    ) -> SourceUpdateResult {
        let manga_count = mangas.len();
        let mut consecutive_failures = 0;
        let mut first_error = None;
        let mut summary = SourceUpdateSummary::default();

        for (index, manga) in mangas.into_iter().enumerate() {
            summary.checked += 1;
            let outcome = match self.check_manga_update(manga, priority).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    error!("update scan stopped for source {source_id}: {error}");
                    summary.failed += 1;
                    summary.skipped = manga_count.saturating_sub(index + 1);
                    first_error.get_or_insert(error);
                    break;
                }
            };
            match outcome {
                MangaUpdateOutcome::Success => {
                    summary.succeeded += 1;
                    consecutive_failures = 0;
                }
                MangaUpdateOutcome::ItemFailure(error) => {
                    summary.failed += 1;
                    first_error.get_or_insert(error);
                    consecutive_failures = 0;
                }
                MangaUpdateOutcome::SourceFailure(error) => {
                    summary.failed += 1;
                    first_error.get_or_insert(error);
                    consecutive_failures += 1;
                    if consecutive_failures >= SOURCE_UPDATE_FAILURE_THRESHOLD {
                        let skipped = manga_count.saturating_sub(index + 1);
                        summary.skipped = skipped;
                        error!(
                            "UPDATE SOURCE CIRCUIT OPEN: source_id={source_id} consecutive_operational_failures={consecutive_failures}; skipping {skipped} remaining manga for this run"
                        );
                        break;
                    }
                }
            }
        }

        SourceUpdateResult {
            summary,
            first_error,
        }
    }

    async fn check_manga_update(
        &self,
        manga: Manga,
        priority: RequestPriority,
    ) -> Result<MangaUpdateOutcome, anyhow::Error> {
        debug!("Checking updates: {}", manga.title);

        let chapters: Vec<Chapter> = match self
            .extensions
            .clone()
            .with_priority(priority)
            .get_chapters(manga.source_id, manga.path.clone())
            .await
        {
            Ok(chapters) => chapters
                .into_par_iter()
                .map(|ch| {
                    let mut c: Chapter = ch.into();
                    c.manga_id = manga.id;
                    c
                })
                .collect(),
            Err(e) => {
                error!("error fetch new chapters for {}, source {}, reason: {e}", manga.title, manga.source_id);
                let is_source_failure = is_operational_source_failure(&e);
                let error = anyhow::anyhow!("failed to get the chapters from the source: {e}");
                return Ok(if is_source_failure {
                    MangaUpdateOutcome::SourceFailure(error)
                } else {
                    MangaUpdateOutcome::ItemFailure(error)
                });
            }
        };

        let changes = match self
            .chapter_repo
            .sync_chapters(manga.source_id, manga.id, &chapters)
            .await
        {
            Ok(changes) => changes,
            Err(error) => return handle_chapter_repository_error(&manga, "sync_chapters", error),
        };
        if changes.removed > 0 {
            info!(
                "{} chapters of {} are no longer listed by source {}",
                changes.removed, manga.title, manga.source_id
            );
        }

        if changes.added == 0 {
            debug!("{} has no new chapters", manga.title);
        } else {
            info!("{} has {} new chapters", manga.title, changes.added);
            self.new_chapters.notify_one();
        }

        Ok(MangaUpdateOutcome::Success)
    }

    /// Announces new chapters next to the scan, which doesn't have to wait for
    /// the users to be told.
    async fn announce(&self) {
        // The server may have stopped before this was done, so start with it.
        loop {
            if let Err(e) = self.announce_new_chapters().await {
                error!("failed to announce new chapters: {e}");
            }
            let _ = time::timeout(ANNOUNCE_INTERVAL, self.new_chapters.notified()).await;
        }
    }

    /// Tells the users and the download worker about the new chapters. A
    /// chapter stays new until this is done.
    async fn announce_new_chapters(&self) -> Result<(), anyhow::Error> {
        let chapters = self.chapter_repo.get_new_chapters().await?;
        if chapters.is_empty() {
            return Ok(());
        }
        if let Some(downloads) = &self.auto_download {
            // Others may have been saved since. They belong to the next round.
            let ids: Vec<_> = chapters.iter().map(|chapter| chapter.id).collect();
            downloads.download_new_chapters(&ids).await?;
        }

        for chapter in chapters {
            let manga = self.manga_repo.get_manga_by_id(chapter.manga_id).await?;
            let users = self.library_repo.get_users_by_manga_id(manga.id).await?;
            if let Err(e) = self.broadcast_tx.send(ChapterUpdate {
                manga: manga.clone(),
                chapter: chapter.clone(),
                users: users.iter().map(|user| user.id).collect(),
            }) {
                // the send error hands the unsent update back
                error!(
                    "error broadcasting new chapter '{}' for manga '{}': {e}",
                    e.0.chapter.title, e.0.manga.title
                );
            }
            self.notifier
                .send_chapter_notification(&users, &manga.title, &chapter.title, chapter.id)
                .await;
            self.chapter_repo.delete_new_chapter(chapter.id).await?;
        }

        Ok(())
    }

    async fn check_extension_update(&self) -> Result<(), anyhow::Error> {
        let url = format!("{}/index.json", self.extension_repository);

        let available_sources_map = self
            .client
            .get(&url)
            .send()
            .await?
            .json::<Vec<SourceInfo>>()
            .await?
            .into_par_iter()
            .map(|source| (source.id, source))
            .collect::<HashMap<i64, SourceInfo>>();

        let installed_sources = self.extensions.list().await?;

        for source in installed_sources {
            if available_sources_map
                .get(&source.id)
                .and_then(|index| Version::from_str(&index.version).ok())
                .is_some_and(|v| v > Version::from_str(&source.version).unwrap_or_default())
            {
                let message = format!("{} extension update available", source.name);
                if let Err(e) = self.notifier.send_to_admins(&message).await {
                    error!("failed to send extension update to admin, {e}");
                }
            }
        }

        Ok(())
    }

    async fn check_server_update(&self) -> Result<(), anyhow::Error> {
        #[derive(Debug, Deserialize)]
        struct Release {
            pub tag_name: String,
            pub body: String,
        }

        let release: Release = self
            .client
            .get("https://api.github.com/repos/luigi311/tanoshi/releases/latest")
            .header(
                "User-Agent",
                format!("Tanoshi/{}", env!("CARGO_PKG_VERSION")).as_str(),
            )
            .send()
            .await?
            .json()
            .await?;

        if Version::from_str(&release.tag_name[1..])?
            > Version::from_str(env!("CARGO_PKG_VERSION"))?
        {
            info!("new server update found!");
            let message = format!("Tanoshi {} Released\n{}", release.tag_name, release.body);
            if let Err(e) = self.notifier.send_to_admins(&message).await {
                error!("failed to send server update notification to admin, {e}");
            }
        } else {
            info!("no tanoshi update found");
        }

        Ok(())
    }

    async fn run(self) {
        tokio::join!(self.scan(), self.announce(), self.check_releases());
    }

    /// Tells the admins once a day what can be updated.
    async fn check_releases(&self) {
        let mut interval = time::interval(time::Duration::from_secs(86400));
        loop {
            interval.tick().await;

            debug!("check server update");
            if let Err(e) = self.check_server_update().await {
                error!("failed check server update: {e}");
            }

            debug!("check extension update");
            if let Err(e) = self.check_extension_update().await {
                error!("failed check extension update: {e}");
            }
        }
    }

    async fn scan(&self) {
        let mut chapter_update_interval = time::interval(self.period.unwrap_or(MIN_UPDATE_PERIOD));
        let mut clear_cache_interval = time::interval(time::Duration::from_secs(3 * 86400));

        loop {
            tokio::select! {
                Ok(cmd) = self.command_rx.recv_async() => {
                    info!("received command: {cmd}");
                    match cmd {
                        ChapterUpdateCommand::All(tx) => {
                            let res = self.check_library(None, "manual-all", RequestPriority::High).await;
                            if tx.send(res).is_err() {
                                debug!("chapter update result receiver dropped (All)");
                            }
                        },
                        ChapterUpdateCommand::Manga(manga_id, tx) => {
                            let res = self.check_manga(manga_id).await;
                            if tx.send(res).is_err() {
                                debug!("chapter update result receiver dropped (Manga {manga_id})");
                            }
                        },
                        ChapterUpdateCommand::Library(user_id, tx) => {
                            let run_kind = format!("manual-library:{user_id}");
                            let res = self.check_library(Some(user_id), &run_kind, RequestPriority::High).await;
                            if tx.send(res).is_err() {
                                debug!("chapter update result receiver dropped (Library user {user_id})");
                            }
                        }
                    }
                }
                start = chapter_update_interval.tick() => {
                    if self.period.is_none() {
                        continue;
                    }

                    info!("start periodic updates");

                    let check_chapter_result =
                        self.check_library(None, "periodic", RequestPriority::Low).await;
                    if let Err(e) = check_chapter_result {
                        error!("failed check chapter update: {e:#}");
                    }

                    info!("periodic updates done in {:?}", Instant::now() - start);
                }
                _ = clear_cache_interval.tick() => {
                    let clear_result = self.image_cache.remove_expired().await;
                    if let Err(e) = clear_result {
                        error!("failed clear cache: {e}");
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn start<C, M, L, P>(
    period: u64,
    max_concurrent_sources: usize,
    library_repo: L,
    manga_repo: M,
    chapter_repo: C,
    extensions: ExtensionManager,
    notifier: Notification<UserRepositoryImpl>,
    extension_repository: String,
    auto_download: Option<DownloadService<DownloadRepositoryImpl>>,
    cache_path: P,
) -> (
    ChapterUpdateReceiver,
    ChapterUpdateCommandSender,
    JoinHandle<()>,
)
where
    C: ChapterRepository + 'static,
    M: MangaRepository + 'static,
    L: LibraryRepository + 'static,
    P: AsRef<Path>,
{
    let (broadcast_tx, broadcast_rx) = tokio::sync::broadcast::channel(UPDATE_BUFFER);
    let (worker, command_tx) = UpdatesWorker::new(
        period,
        max_concurrent_sources,
        library_repo,
        manga_repo,
        chapter_repo,
        extensions,
        notifier,
        extension_repository,
        broadcast_tx,
        auto_download,
        cache_path,
    );

    let handle = tokio::spawn(worker.run());

    (broadcast_rx, command_tx, handle)
}
