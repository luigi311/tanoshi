use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen::{JsCast, UnwrapThrowExt};

use crate::{
    account,
    common::{Bottombar, LibrarySettings, ServerStatus, Snackbar, snackbar},
    progress, query,
    route::Route,
    utils::{document, local_storage, report, use_window_listener},
};

/// App wide state, provided by [`AppShell`].
#[derive(Clone, Copy)]
pub struct AppState {
    /// The latest status request, `Some(None)` when it failed.
    server_status: Resource<Option<ServerStatus>>,
    last_status: CopyValue<Option<ServerStatus>>,
    /// Bumped on sign-in / sign-out so token-gated components update immediately
    /// without waiting for the `server_status` request to complete.
    auth_rev: Signal<u64>,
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
        query::clear_prefetched();
        let next = *self.auth_rev.peek() + 1;
        self.auth_rev.set(next);
        self.server_status.restart();
    }

    /// The server accepted a sign-in, which confirms the session: shows the
    /// pages right away instead of after the refresh.
    pub fn signed_in(mut self) {
        if let Some(mut status) = self.server_status() {
            status.loggedin = true;
            // This may still be the previous account's status.
            status.is_admin = false;
            self.last_status.set(Some(status.clone()));
            self.server_status.set(Some(Some(status)));
        }
        self.refresh_server_status();
    }

    /// Forgets the session, which unmounts the pages and the subscription
    /// until the server confirms the token that is stored now.
    fn recheck_session(mut self) {
        self.last_status.set(None);
        self.server_status.clear();
        self.refresh_server_status();
    }

    /// The last check failed and no earlier one says whether there is a session.
    fn check_failed(&self) -> bool {
        matches!(*self.server_status.read(), Some(None)) && self.server_status().is_none()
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
        is_admin: status.is_admin,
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
    let auth_rev = use_signal(|| 0u64);
    let app = use_context_provider(|| AppState {
        server_status,
        last_status,
        auth_rev,
    });

    let on_login = route == Route::Login {};
    // Follows the route too, as going back from the login page leads to a page
    // that stays closed. A failed refresh says nothing about whether the stored
    // token is valid, so the last known status still counts.
    use_effect(use_reactive!(|on_login| {
        let Some(status) = app.server_status() else {
            return;
        };
        trace!("server_status: {status:?}");
        if status.activated && status.loggedin {
            return;
        }
        if !status.activated {
            info!("server inactivated, go to login");
            local_storage().delete("token").unwrap_throw();
        }
        query::clear_prefetched();
        account::clear_page_data();
        if !on_login {
            snackbar::clear();
            // Replaces the closed page, so going back does not return to it.
            navigator().replace(Route::Login {});
        }
    }));

    // Fires only for changes made by other tabs. No key means they cleared the
    // whole storage.
    use_window_listener("storage", move |e| {
        if e.dyn_ref::<web_sys::StorageEvent>()
            .is_some_and(|e| e.key().is_none_or(|key| key == "token"))
        {
            app.recheck_session();
        }
    });

    // The browser may be about to close the page. Saves can still be waiting
    // after their reader was left.
    use_window_listener("visibilitychange", |_| {
        if document().hidden() {
            progress::send_waiting();
        }
    });

    // A stored token may have expired, so pages wait for the server to confirm
    // the session. Data that is safe to prefetch is on its way meanwhile.
    let show_outlet = app.server_status().is_some_and(|status| {
        (status.activated && status.loggedin) || on_login
    });
    rsx! {
        if show_outlet {
            Outlet::<Route> {}
        } else if app.check_failed() {
            div { class: "load-more-btn",
                div { "Cannot check the server status" }
                button { onclick: move |_| app.recheck_session(), "Retry" }
            }
        }
        UpdatesSubGate {}
        if route.has_bottombar() {
            div { class: "bottombar-spacing" }
            Bottombar {}
        }
        Snackbar {}
    }
}

#[component]
fn UpdatesSubGate() -> Element {
    let app = use_context::<AppState>();
    let _rev = (app.auth_rev)();
    let Some(status) = app.server_status() else {
        return rsx! {};
    };
    let token = local_storage()
        .get("token")
        .ok()
        .flatten()
        .unwrap_or_default();
    if status.activated && status.loggedin && !token.is_empty() {
        rsx! { RecentUpdatesSubscription { token } }
    } else {
        rsx! {}
    }
}

/// Keeps the recent updates subscription open, which shows notifications for
/// new chapters, reconnecting every 30 seconds after it drops. Being open on
/// every page, it also notices when the session ends.
#[component]
fn RecentUpdatesSubscription(token: String) -> Element {
    let app = use_context::<AppState>();
    use_resource(use_reactive!(|token| async move {
        let _ = token;
        loop {
            debug!("subscribing recent updates");
            if let Err(error) = query::subscribe_recent_updates().await {
                warn!("recent updates subscription: {error}");
                if error.to_string().contains(query::SIGNED_OUT) {
                    // Changing the password here ends the session too. Its new
                    // token restarts this before the wait is over.
                    TimeoutFuture::new(1_000).await;
                    app.refresh_server_status();
                }
            }
            debug!("reconnecting in 30s..");
            TimeoutFuture::new(30_000).await;
        }
    }));
    rsx! {}
}

/// `/` opens the default library category, or the category list if none was
/// picked or it is gone.
#[component]
pub fn Home() -> Element {
    use_future(|| async {
        let route = match LibrarySettings::load().default_category {
            Some(category) if category.id.is_none() || category_exists(category.id).await => {
                Route::library(category.id)
            }
            _ => Route::LibraryList {},
        };
        navigator().replace(route);
    });
    rsx! {}
}

/// A failed check says nothing about the category, whose page reports errors.
async fn category_exists(id: Option<i64>) -> bool {
    query::fetch_categories()
        .await
        .map_or(true, |categories| categories.iter().any(|c| c.id == id))
}
