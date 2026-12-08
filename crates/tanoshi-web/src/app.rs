use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen::UnwrapThrowExt;

use crate::{
    common::{Bottombar, LibrarySettings, ServerStatus, Snackbar, snackbar},
    query,
    route::Route,
    utils::{Loader, local_storage, use_loader},
};

/// App wide state, provided by [`AppShell`].
#[derive(Clone, Copy)]
pub struct AppState {
    pub server_status: Signal<Option<ServerStatus>>,
    loader: Loader,
}

impl AppState {
    pub fn refresh_server_status(self) {
        let mut server_status = self.server_status;
        self.loader.load(async move {
            match query::fetch_server_status().await {
                Ok(status) => server_status.set(Some(ServerStatus {
                    activated: status.activated,
                    version: status.version,
                    loggedin: status.loggedin,
                })),
                Err(e) => snackbar::show(format!("error check server status: {e}")),
            }
        });
    }
}

/// Root layout: checks the server status before showing any page, sends
/// signed out users to the login page and owns the bottom navigation.
#[component]
pub fn AppShell() -> Element {
    let route = use_route::<Route>();
    let loader = use_loader();
    let server_status = use_signal(|| None);
    let state = use_context_provider(|| AppState {
        server_status,
        loader,
    });
    use_hook(|| state.refresh_server_status());

    let mut subscribed = use_hook(|| CopyValue::new(false));
    use_effect(move || {
        let Some(status) = server_status() else {
            return;
        };
        trace!("server_status: {status:?}");
        if !status.activated {
            info!("server inactivated, go to login");
            local_storage().delete("token").unwrap_throw();
            navigator().push(Route::Login {});
        } else if !status.loggedin {
            navigator().push(Route::Login {});
        } else if !*subscribed.peek() {
            subscribed.set(true);
            spawn(async {
                loop {
                    debug!("subscribing recent updates");
                    let _ = query::subscribe_recent_updates().await;

                    debug!("reconnecting in 30s..");
                    TimeoutFuture::new(30_000).await;
                }
            });
        }
    });

    rsx! {
        if server_status.read().is_some() {
            Outlet::<Route> {}
        }
        if route.has_bottombar() {
            div { class: "bottombar-spacing" }
            Bottombar {}
        }
        Snackbar {}
    }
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
