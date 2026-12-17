use std::net::{Ipv4Addr, TcpListener};

use futures::FutureExt;
use log::error;
use tauri::{async_runtime::spawn, plugin::Plugin, AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use tanoshi::{application::bootstrap, infrastructure::config::Config};

pub struct Server {
  /// Stays open while the app runs, so the port in the page remains right when
  /// the server starts again. Requests wait until it does.
  listener: TcpListener,
}

impl Server {
  pub fn new() -> Self {
    let listener =
      TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("no free port for the embedded server");
    Self { listener }
  }
}

impl<R: Runtime> Plugin<R> for Server {
  fn name(&self) -> &'static str {
    "graphql"
  }

  fn initialization_script(&self) -> Option<String> {
    let port = self.listener.local_addr().ok()?.port();
    Some(format!("window.__TANOSHI_PORT__ = {port};"))
  }

  fn initialize(
    &mut self,
    app: &AppHandle<R>,
    _config: serde_json::Value,
  ) -> Result<(), Box<dyn std::error::Error + 'static>> {
    let listener = self.listener.try_clone()?;
    let app = app.clone();

    spawn(async move {
      // As a task of its own, so that a panic is shown as well.
      while let Err(error) = async { spawn(run(listener.try_clone()?)).await? }.await {
        error!("embedded server failed: {error:#}");
        if !ask_to_retry(&app, &error).await {
          app.exit(1);
          return;
        }
        // The page may have given up on the requests it sent meanwhile.
        for window in app.webview_windows().values() {
          let _ = window.eval("location.reload()");
        }
      }
      app.exit(0);
    });

    Ok(())
  }
}

/// Runs until Ctrl+C.
async fn run(listener: TcpListener) -> Result<(), anyhow::Error> {
  let config = Config::open::<String>(None)?;
  let app = bootstrap::bootstrap(config).await?;
  let shutdown = tokio::signal::ctrl_c().map(drop).boxed();
  app.run(listener, shutdown).await
}

async fn ask_to_retry<R: Runtime>(app: &AppHandle<R>, error: &anyhow::Error) -> bool {
  let (answer, answered) = tokio::sync::oneshot::channel();
  app
    .dialog()
    .message(format!("{error:#}"))
    .title("Tanoshi can't run")
    .kind(MessageDialogKind::Error)
    .buttons(MessageDialogButtons::OkCancelCustom(
      "Retry".into(),
      "Quit".into(),
    ))
    .show(move |retry| {
      let _ = answer.send(retry);
    });
  answered.await.unwrap_or(false)
}
