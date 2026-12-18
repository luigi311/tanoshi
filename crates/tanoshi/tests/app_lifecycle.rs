//! What ends a running app, and what it reports.

use std::{net::TcpListener, time::Duration};

use futures::FutureExt;
use tanoshi::{
    application::bootstrap::{App, bootstrap},
    infrastructure::config::{Config, LocalFolders, MyAnimeListConfig},
};

fn config(dir: &std::path::Path) -> Config {
    let path = |name: &str| dir.join(name).display().to_string();
    for name in ["plugins", "manga"] {
        std::fs::create_dir(dir.join(name)).unwrap();
    }
    let mut config = Config::default();
    config.secret = "lifecycle-test-key".into();
    config.database_path = path("test.db");
    config.plugin_path = path("plugins");
    config.local_path = LocalFolders::Single(path("manga"));
    config.download_path = path("downloads");
    config.cache_path = path("cache");
    config.update_interval = 0;
    // Nothing answers there.
    config.extension_repository = "http://127.0.0.1:1".into();
    config
}

async fn app(dir: &std::path::Path) -> App {
    bootstrap(config(dir)).await.unwrap()
}

fn listener() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

#[tokio::test]
async fn a_worker_that_stops_ends_the_app_with_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path()).await;
    let pool = app.pool.clone();
    app.download_worker_handle.abort();
    app.download_worker_handle = tokio::spawn(async { panic!("injected failure") });
    let update_worker = app.update_worker_handle.abort_handle();

    let run = app.run(listener(), std::future::pending().boxed());
    let error = tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .unwrap()
        .unwrap_err();

    let error = format!("{error:#}");
    assert!(
        error.starts_with("the download worker stopped unexpectedly")
            && error.contains("injected failure"),
        "{error}"
    );
    assert!(update_worker.is_finished());
    assert!(pool.read().is_closed());
}

#[tokio::test]
async fn an_idle_connection_does_not_keep_the_app_running() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path()).await;
    let pool = app.pool.clone();
    let listener = listener();
    let address = listener.local_addr().unwrap();
    // This keeps its connection open.
    let client = reqwest::Client::new();
    let health = format!("http://{address}/health");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(app.run(listener, stopped.map(drop).boxed()));
    assert!(
        client
            .get(&health)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );

    stop.send(()).unwrap();

    let result = tokio::time::timeout(Duration::from_secs(3), run).await;
    result.unwrap().unwrap().unwrap();
    assert!(pool.read().is_closed());
    client.get(&health).send().await.unwrap_err();
}

#[tokio::test]
async fn a_tracker_that_cant_be_set_up_stops_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.base_url = Some("localhost:8080".into());
    config.myanimelist = Some(MyAnimeListConfig {
        client_id: "id".into(),
        client_secret: "do-not-show".into(),
    });

    let Err(error) = bootstrap(config).await else {
        panic!("it started");
    };
    let error = format!("{error:#}");
    assert!(
        error.starts_with("Invalid config: MyAnimeList tracker needs base_url to be a full http"),
        "{error}"
    );
    assert!(!error.contains("localhost"), "{error}");
    assert!(!error.contains("do-not-show"), "{error}");
}
