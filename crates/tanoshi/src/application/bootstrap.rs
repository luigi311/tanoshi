//! Shared composition root for the server binary and the desktop app.
//!
//! Wires repositories, services and background workers from a [`Config`] and
//! returns an [`App`] that is ready to [`run`](App::run) on a listener.

use anyhow::{Context, Error, Result, anyhow, ensure};
use axum_server::Handle;
use futures::future::BoxFuture;
use futures::FutureExt;
use std::{net::TcpListener, time::Duration};
use tokio::task::{JoinError, JoinHandle};

use tanoshi_notifier::{gotify::Gotify, pushover::Pushover, telegram::Telegram};
use tanoshi_tracker::{AniList, MyAnimeList};
use tanoshi_vm::{
    extension::{ExtensionManager, ExtensionManagerOptions},
    prelude::Source,
};

use crate::{
    application::worker,
    domain::services::{
        chapter::ChapterService, download::DownloadService, history::HistoryService,
        image::ImageService, library::LibraryService, manga::MangaService, source::SourceService,
        tracker::TrackerService, user::UserService,
    },
    infrastructure::{
        config::{self, Config},
        database,
        domain::repositories::{
            chapter::ChapterRepositoryImpl, download::DownloadRepositoryImpl,
            history::HistoryRepositoryImpl, image::ImageRepositoryImpl,
            image_cache::ImageCacheRepositoryImpl, library::LibraryRepositoryImpl,
            manga::MangaRepositoryImpl, source::SourceRepositoryImpl,
            tracker::TrackerRepositoryImpl, user::UserRepositoryImpl,
        },
        local,
        notification::{Channel, Notification},
    },
    presentation::{graphql::loader::DatabaseLoader, ServerBuilder},
};

/// How long requests may take to finish when the server stops. Docker waits 10
/// seconds before it kills the process.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// A fully wired application: background workers running and every service
/// registered on the [`ServerBuilder`].
pub struct App {
    pub pool: database::Pool,
    pub server_builder: ServerBuilder,
    pub update_worker_handle: JoinHandle<()>,
    pub download_worker_handle: JoinHandle<()>,
    /// One for each tracker. The server works without them.
    pub tracker_worker_handles: Vec<JoinHandle<()>>,
    /// Long-running Telegram bot loop; present when telegram is configured.
    pub telegram_bot: Option<BoxFuture<'static, ()>>,
}

impl App {
    /// Serves on `listener` until `shutdown` completes, then stops everything.
    /// Fails if the server or a worker that it needs stops before that.
    ///
    /// Boxed and out-of-line for the same reason as [`bootstrap`].
    #[inline(never)]
    pub fn run(
        self,
        listener: TcpListener,
        shutdown: BoxFuture<'static, ()>,
    ) -> BoxFuture<'static, Result<()>> {
        self.run_inner(listener, shutdown).boxed()
    }

    async fn run_inner(
        self,
        listener: TcpListener,
        shutdown: BoxFuture<'static, ()>,
    ) -> Result<()> {
        let address = listener.local_addr()?;
        let handle = Handle::new();
        let mut server = tokio::spawn(self.server_builder.serve(listener, handle.clone()));
        let mut update_worker = self.update_worker_handle;
        let mut download_worker = self.download_worker_handle;
        // On its own, as the server works without it.
        let telegram_bot = self.telegram_bot.map(tokio::spawn);
        info!("server listening on {address}");

        let result = tokio::select! {
            result = &mut server => Err(stopped("server", result)),
            result = &mut update_worker => Err(stopped("update worker", result.map(Ok))),
            result = &mut download_worker => Err(stopped("download worker", result.map(Ok))),
            () = shutdown => Ok(()),
        };

        if !server.is_finished() {
            handle.graceful_shutdown(Some(SHUTDOWN_TIMEOUT));
            let _ = server.await;
        }
        // Stop the remaining tasks before closing the pool they hold clones of.
        for task in [update_worker, download_worker]
            .into_iter()
            .chain(self.tracker_worker_handles)
            .chain(telegram_bot)
        {
            // The result of a finished one may already be taken.
            if !task.is_finished() {
                task.abort();
                let _ = task.await;
            }
        }
        info!("closing database...");
        self.pool.close().await;

        result
    }
}

fn stopped(task: &str, result: Result<Result<()>, JoinError>) -> Error {
    let reason = match result {
        Ok(Ok(())) => anyhow!("it ended by itself"),
        Ok(Err(error)) => error,
        Err(error) => error.into(),
    };
    reason.context(format!("the {task} stopped unexpectedly"))
}

/// The address a tracker sends users back to after they sign in. The value
/// isn't shown in errors, as it can hold a password.
fn tracker_base_url<'a>(base_url: Option<&'a str>, tracker: &str) -> Result<&'a str> {
    let base_url = base_url
        .with_context(|| format!("Invalid config: {tracker} tracker needs base_url to login"))?;
    let url = reqwest::Url::parse(base_url);
    ensure!(
        url.is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host()),
        "Invalid config: {tracker} tracker needs base_url to be a full http or https address, such as https://tanoshi.example.com"
    );
    Ok(base_url)
}

/// Wire up the application from `config`.
///
/// The returned future is boxed inside this crate, and this function is kept
/// out-of-line, so the large bootstrap state machine is compiled once here
/// instead of being monomorphized again in every binary that awaits it.
#[inline(never)]
pub fn bootstrap(config: Config) -> BoxFuture<'static, Result<App>> {
    bootstrap_inner(config).boxed()
}

async fn bootstrap_inner(config: Config) -> Result<App> {
    info!("connecting to database at {}", config.database_path);
    let pool = database::establish_connection(&config.database_path, config.create_database)
        .await
        .with_context(|| format!("failed to open the database at {}", config.database_path))?;
    info!("database connected");

    let user_repo = UserRepositoryImpl::new(pool.clone());
    let user_svc = UserService::new(user_repo.clone());

    let extension_manager = ExtensionManager::new_with_options(
        &config.plugin_path,
        ExtensionManagerOptions {
            max_concurrent_calls: config.extension.max_concurrent_calls_per_source,
            metadata_timeout: Duration::from_secs(config.extension.metadata_timeout_secs),
            image_timeout: Duration::from_secs(config.extension.image_timeout_secs),
        },
    );

    info!("loading extensions from {}", config.plugin_path);
    extension_manager.load_all().await?;

    let source_repo = SourceRepositoryImpl::new(extension_manager.clone());
    let source_svc = SourceService::new(source_repo);

    let manga_repo = MangaRepositoryImpl::new(pool.clone());
    let manga_svc = MangaService::new(manga_repo.clone(), extension_manager.clone());

    let chapter_repo = ChapterRepositoryImpl::new(pool.clone());
    let chapter_svc = ChapterService::new(chapter_repo.clone(), extension_manager.clone());

    let library_repo = LibraryRepositoryImpl::new(pool.clone());
    let library_svc = LibraryService::new(library_repo.clone());

    let history_repo = HistoryRepositoryImpl::new(pool.clone());
    let history_svc = HistoryService::new(chapter_repo.clone(), history_repo.clone());

    let folders = match &config.local_path {
        config::LocalFolders::Single(path) => vec![("Local".to_string(), path.as_str())],
        config::LocalFolders::Multiple(folders) => folders
            .iter()
            .map(|folder| (folder.name.clone(), folder.path.as_str()))
            .collect(),
    };
    let paths: Vec<_> = folders.iter().map(|&(_, path)| path).collect();
    let ids = local::source_ids(&pool, &paths).await?;
    for ((name, path), id) in folders.into_iter().zip(ids) {
        extension_manager
            .insert(Source::from(Box::new(local::Local::new(id, name, path))))
            .await?;
    }

    let mut notifier = Notification::new(user_repo.clone(), config.base_url.clone());

    let mut telegram_bot: Option<BoxFuture<'static, ()>> = None;
    if let Some(telegram_config) = config.telegram.clone() {
        let bot = Telegram::new(telegram_config.token);
        telegram_bot = Some(tanoshi_notifier::telegram::run(bot.clone()).boxed());
        notifier.add_channel(Channel::Telegram, bot);
    }

    if let Some(pushover_cfg) = config.pushover.as_ref() {
        let pushover = Pushover::new(pushover_cfg.application_key.clone());
        notifier.add_channel(Channel::Pushover, pushover);
    }

    if let Some(gotify_cfg) = config.gotify.as_ref() {
        notifier.add_channel(Channel::Gotify, Gotify::new(gotify_cfg.base_url.clone()));
    }

    // validate tracker configuration before spawning workers so a config
    // error cannot leave detached workers running against the pool
    let mal_client = if let Some(mal_cfg) = config.myanimelist.as_ref() {
        let base_url = tracker_base_url(config.base_url.as_deref(), "MyAnimeList")?;
        let client = MyAnimeList::new(
            base_url,
            mal_cfg.client_id.clone(),
            mal_cfg.client_secret.clone(),
        )
        .context("Invalid config: MyAnimeList tracker can't use base_url")?;
        info!("MyAnimeList tracker enabled");
        Some(client)
    } else {
        None
    };

    let al_client = if let Some(al_cfg) = config.anilist.as_ref() {
        let base_url = tracker_base_url(config.base_url.as_deref(), "AniList")?;
        let client = AniList::new(
            base_url,
            al_cfg.client_id.clone(),
            al_cfg.client_secret.clone(),
        )
        .context("Invalid config: AniList tracker can't use base_url")?;
        info!("AniList tracker enabled");
        Some(client)
    } else {
        None
    };

    let (download_sender, download_receiver) = worker::downloads::channel();

    let download_repo = DownloadRepositoryImpl::new(pool.clone());
    let (chapter_update_receiver, chapter_update_command_tx, update_worker_handle) =
        worker::updates::start(
            config.update_interval,
            config.max_concurrent_update_sources,
            library_repo.clone(),
            manga_repo.clone(),
            chapter_repo.clone(),
            extension_manager.clone(),
            notifier.clone(),
            config.extension_repository.clone(),
            config
                .auto_download_chapters
                .then(|| DownloadService::new(download_repo.clone(), download_sender.clone())),
            &config.cache_path,
        );

    let download_svc = DownloadService::new(download_repo.clone(), download_sender.clone());

    let download_worker_handle = worker::downloads::start(
        &config.download_path,
        chapter_repo.clone(),
        manga_repo.clone(),
        download_repo.clone(),
        extension_manager.clone(),
        notifier.clone(),
        download_receiver,
    );

    let tracker_repo = TrackerRepositoryImpl::new(pool.clone(), mal_client.clone(), al_client);
    let tracker_svc = TrackerService::new(tracker_repo.clone());
    let tracker_worker_handles =
        worker::trackers::start(&tracker_svc, worker::trackers::FIRST_RETRY);

    let image_repo = ImageRepositoryImpl::new(extension_manager.clone());
    let image_cache_repo = ImageCacheRepositoryImpl::new(&config.cache_path);
    let image_svc = ImageService::new(image_repo, image_cache_repo);

    let loader = DatabaseLoader::new(
        history_repo,
        library_repo,
        manga_repo,
        tracker_repo,
        download_repo,
    );

    let mut server_builder = ServerBuilder::new()
        .with_config(config.clone())
        .with_user_svc(user_svc)
        .with_tracker_svc(tracker_svc)
        .with_source_svc(source_svc)
        .with_manga_svc(manga_svc)
        .with_chapter_svc(chapter_svc)
        .with_image_svc(image_svc)
        .with_library_svc(library_svc)
        .with_history_svc(history_svc)
        .with_download_svc(download_svc)
        .with_ext_manager(extension_manager)
        .with_download_tx(download_sender)
        .with_notifier(notifier)
        .with_chapter_update_receiver(chapter_update_receiver)
        .with_chapter_update_command_tx(chapter_update_command_tx)
        .with_loader(loader);

    if config.enable_playground {
        server_builder = server_builder.enable_playground();
    }

    info!("bootstrap complete");

    Ok(App {
        pool,
        server_builder,
        update_worker_handle,
        download_worker_handle,
        tracker_worker_handles,
        telegram_bot,
    })
}
