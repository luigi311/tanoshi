use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen::UnwrapThrowExt;

use crate::{
    common::{Bottombar, LibrarySettings, ServerStatus, Snackbar},
    query,
    route::Route,
    utils::{local_storage, report},
};

/// App wide state, provided by [`AppShell`].
#[derive(Clone, Copy)]
pub struct AppState {
    /// The latest status request, `Some(None)` when it failed.
    server_status: Resource<Option<ServerStatus>>,
    last_status: CopyValue<Option<ServerStatus>>,
}

impl AppState {
    /// The last successfully fetched server status, `None` until the first
    /// one arrives. A failed refresh keeps the last known status, so the
    /// page (the login page after signing out) stays up.
    pub fn server_status(&self) -> Option<ServerStatus> {
        self.server_status
            .read()
            .clone()
            .flatten()
            .or_else(|| self.last_status.peek().clone())
    }

    pub fn refresh_server_status(mut self) {
        self.server_status.restart();
    }
}

async fn fetch_server_status() -> Option<ServerStatus> {
    let status = report(
        query::fetch_server_status().await,
        "error check server status",
    )?;
    Some(ServerStatus {
        activated: status.activated,
        version: status.version,
        loggedin: status.loggedin,
    })
}

/// Root layout: checks the server status before showing any page, sends
/// signed out users to the login page and owns the bottom navigation.
#[component]
pub fn AppShell() -> Element {
    let route = use_route::<Route>();
    let mut last_status = use_hook(|| CopyValue::new(None::<ServerStatus>));
    let server_status = use_resource(move || async move {
        let status = fetch_server_status().await;
        if status.is_some() {
            last_status.set(status.clone());
        }
        status
    });
    let app = use_context_provider(|| AppState {
        server_status,
        last_status,
    });

    // Only a successful status redirects: a failed refresh says nothing
    // about whether the stored token is valid.
    use_effect(move || {
        let Some(Some(status)) = server_status.read().clone() else {
            return;
        };
        trace!("server_status: {status:?}");
        if !status.activated {
            info!("server inactivated, go to login");
            local_storage().delete("token").unwrap_throw();
            navigator().push(Route::Login {});
        } else if !status.loggedin {
            navigator().push(Route::Login {});
        }
    });

    let status = app.server_status();
    // Read on each status refresh, which signing in and out both do.
    let token = local_storage()
        .get("token")
        .ok()
        .flatten()
        .unwrap_or_default();
    rsx! {
        if let Some(status) = status {
            Outlet::<Route> {}
            if status.activated && status.loggedin && !token.is_empty() {
                RecentUpdatesSubscription { token }
            }
        }
        if route.has_bottombar() {
            div { class: "bottombar-spacing" }
            Bottombar {}
        }
        Snackbar {}
    }
}

/// Keeps the recent updates subscription open, which shows notifications for
/// new chapters, reconnecting every 30 seconds after it drops. The server
/// ties the subscription to the account that opened it, so a new `token`
/// reconnects.
#[component]
fn RecentUpdatesSubscription(token: String) -> Element {
    use_resource(use_reactive!(|token| async move {
        let _ = token;
        loop {
            debug!("subscribing recent updates");
            if let Err(error) = query::subscribe_recent_updates().await {
                warn!("recent updates subscription: {error}");
            }
            debug!("reconnecting in 30s..");
            TimeoutFuture::new(30_000).await;
        }
    }));
    rsx! {}
}

/// `/` opens the default library category, or the category list.
#[component]
pub fn Home() -> Element {
    use_effect(|| {
        let route = match LibrarySettings::load().default_category {
            Some(category) => Route::library(category.id),
            None => Route::LibraryList {},
        };
        navigator().replace(route);
    });
    rsx! {}
}
