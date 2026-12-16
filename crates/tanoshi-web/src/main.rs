#[macro_use]
extern crate log;

mod account;
mod app;
mod catalogue;
mod catalogue_list;
mod common;
mod fast_dom;
mod feed;
mod library;
mod library_list;
mod login;
mod manga;
mod migration;
mod progress;
mod query;
mod reader;
mod route;
mod settings;
mod settings_categories;
mod settings_download_queue;
mod settings_migrate;
mod settings_source;
mod tracker_login;
mod tracker_redirect;
mod utils;

use dioxus::prelude::*;
use utils::{apply_theme_color, initialize_urls, local_storage, window};
use wasm_bindgen::{JsCast, prelude::*};
use web_sys::MediaQueryListEvent;

use route::Route;

fn main() {
    #[cfg(debug_assertions)]
    console_error_panic_hook::set_once();
    wasm_logger::init(wasm_logger::Config::default());

    initialize_urls();

    if utils::is_tauri() {
        utils::body().class_list().add_1("tauri").unwrap_throw();
    }

    utils::apply_theme(local_storage().get("theme").unwrap_throw());

    let closure = Closure::wrap(Box::new(|e: MediaQueryListEvent| {
        let mut status_bar_color = "#5b749b";
        if e.matches() {
            utils::body().class_list().add_1("dark").unwrap_throw();
            status_bar_color = "#090909";
        } else {
            utils::body().class_list().remove_1("dark").unwrap_throw();
        }

        apply_theme_color(status_bar_color).unwrap_throw();
    }) as Box<dyn FnMut(_)>);

    if let Ok(Some(media_query_list)) = window().match_media("(prefers-color-scheme: dark)") {
        media_query_list.set_onchange(Some(closure.as_ref().unchecked_ref()))
    }

    closure.forget();

    // Start initial GraphQL fetches before Dioxus initializes its VirtualDom.
    query::prefetch_initial_route();

    dioxus::launch(App);
}

// Bundled as /assets/styles.css and linked from index.html so styles apply
// before the wasm loads. Ideally this would be
// `AssetOptions::css().with_static_head(true)`, but dx 0.8.0-alpha.4 skips
// the scss compiler when css options are given, and the default options need
// a stable (unhashed) name for index.html to link it.
const _: Asset = asset!(
    "/assets/styles.scss",
    AssetOptions::builder().with_hash_suffix(false)
);

#[component]
fn App() -> Element {
    rsx! { Router::<Route> {} }
}
