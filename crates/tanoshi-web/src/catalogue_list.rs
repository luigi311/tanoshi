use std::collections::BTreeMap;

use dioxus::prelude::*;
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use wasm_bindgen::UnwrapThrowExt;

use crate::common::{Cover, Spinner, icons, snackbar};
use crate::route::Route;
use crate::utils::{is_tauri, local_storage, use_loader};
use crate::{catalogue, query};

pub const STORAGE_KEY: &str = "catalogue_list";
const MAX_CONCURRENT_SOURCE_SEARCHES: usize = 4;

#[derive(Debug, Clone, PartialEq)]
struct Source {
    id: i64,
    name: String,
    icon: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
struct SourceManga {
    name: String,
    covers: Vec<Cover>,
}

/// The global search, kept in local storage so going back from a result
/// shows the same results.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
struct SearchState {
    keyword: String,
    is_search: bool,
    cover_list_map: BTreeMap<i64, SourceManga>,
}

impl SearchState {
    fn load() -> Self {
        local_storage()
            .get(STORAGE_KEY)
            .unwrap_throw()
            .and_then(|state| serde_json::from_str(&state).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let state = serde_json::to_string(self).unwrap_throw();
        local_storage().set(STORAGE_KEY, &state).unwrap_throw();
    }
}

#[component]
pub fn CatalogueList() -> Element {
    use_hook(|| {
        local_storage()
            .delete(catalogue::STORAGE_KEY)
            .unwrap_throw()
    });
    let loader = use_loader();
    let mut state = use_signal(SearchState::load);
    let mut sources = use_resource(|| async {
        match query::fetch_sources().await {
            Ok(result) => result
                .into_iter()
                .map(|s| Source {
                    id: s.id,
                    name: s.name,
                    icon: s.icon,
                })
                .collect(),
            Err(err) => {
                snackbar::show(format!("{err}"));
                Vec::new()
            }
        }
    });

    let mut search = move || {
        let sources = sources.read().clone().unwrap_or_default();
        let keyword = state.peek().keyword.clone();
        {
            let mut state = state.write();
            state.cover_list_map = sources
                .iter()
                .map(|s| {
                    (
                        s.id,
                        SourceManga {
                            name: s.name.clone(),
                            covers: vec![],
                        },
                    )
                })
                .collect();
        }
        loader.load(async move {
            let mut searches = stream::iter(sources)
                .map(|source| {
                    let keyword = keyword.clone();
                    async move {
                        let result =
                            query::fetch_manga_from_source(source.id, 1, Some(keyword), None).await;
                        (source, result)
                    }
                })
                .buffer_unordered(MAX_CONCURRENT_SOURCE_SEARCHES);
            while let Some((source, result)) = searches.next().await {
                match result {
                    Ok(data) => {
                        let covers = data
                            .browse_source
                            .into_iter()
                            .map(|item| {
                                Cover::new(
                                    item.id,
                                    source.id,
                                    item.path,
                                    item.title,
                                    item.cover_url,
                                    item.is_favorite,
                                    None,
                                    0,
                                )
                            })
                            .collect();
                        state.write().cover_list_map.insert(
                            source.id,
                            SourceManga {
                                name: source.name,
                                covers,
                            },
                        );
                    }
                    Err(e) => error!("Fetch manga from source failed: {e}"),
                }
                state.peek().save();
            }
        });
    };

    let is_search = state.read().is_search;
    rsx! {
        div { class: "main",
            div { class: if is_tauri() { "topbar tauri" } else { "topbar" },
                if is_search {
                    input {
                        style: "width: 100%",
                        placeholder: "Search",
                        r#type: "text",
                        autofocus: true,
                        value: "{state.read().keyword}",
                        oninput: move |e| state.write().keyword = e.value(),
                        onkeydown: move |e| {
                            if e.key() == Key::Named(NamedKey::Enter) {
                                e.prevent_default();
                                search();
                            }
                        },
                    }
                    button {
                        id: "cancel",
                        onclick: move |_| {
                            loader.cancel();
                            state.set(SearchState::default());
                            local_storage().delete(STORAGE_KEY).unwrap_throw();
                            sources.restart();
                        },
                        icons::Outline { d: icons::X }
                    }
                } else {
                    div { style: "width: 24px" }
                    span { class: "title", "Catalogue" }
                    button {
                        id: "search",
                        onclick: move |_| state.write().is_search = true,
                        icons::Outline { d: icons::SEARCH }
                    }
                }
            }
            div { class: "topbar-spacing" }
            if is_search {
                div { class: "content", style: "margin: 0.5rem",
                    for (source_id, source_manga) in state.read().cover_list_map.iter() {
                        SourceResults {
                            key: "{source_id}",
                            source_id: *source_id,
                            name: source_manga.name.clone(),
                            covers: source_manga.covers.clone(),
                            loading: loader.is_loading(),
                            on_more: move |source_id| {
                                let state = state.peek();
                                state.save();
                                navigator().push(Route::catalogue(source_id, Some(state.keyword.clone())));
                            },
                        }
                    }
                }
            } else {
                ul { class: "content list",
                    if let Some(sources) = &*sources.read() {
                        span { style: "margin: 0.5rem", "Local Sources" }
                        for source in sources.iter().filter(|s| s.id >= 10000) {
                            SourceItem { key: "{source.id}", source: source.clone() }
                        }
                        span { style: "margin: 0.5rem", "External Sources" }
                        for source in sources.iter().filter(|s| s.id < 10000) {
                            SourceItem { key: "{source.id}", source: source.clone() }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SourceItem(source: Source) -> Element {
    rsx! {
        li { class: "list-item",
            Link { class: "source-item", to: Route::catalogue(source.id, None),
                img { class: if source.icon.is_empty() { "invisible" }, src: "{source.icon}" }
                span { "{source.name}" }
            }
            Link {
                class: "source-action",
                to: Route::CatalogueLatest {
                    source_id: source.id,
                },
                "latest"
            }
        }
    }
}

#[component]
fn SourceResults(
    source_id: i64,
    name: String,
    covers: Vec<Cover>,
    loading: bool,
    on_more: EventHandler<i64>,
) -> Element {
    rsx! {
        div {
            div { style: "display: flex; justify-content: space-between; margin: 0.25rem;",
                span { "{name}" }
                button { onclick: move |_| on_more.call(source_id), "More" }
            }
            div { style: "overflow-x: scroll; overflow-y: hidden; white-space: nowrap; border-radius: 0.375rem;",
                if loading && covers.is_empty() {
                    Spinner {}
                }
                for cover in covers.iter() {
                    Link {
                        key: "{cover.id}-{cover.path}",
                        style: "margin: 0.25rem; position: relative;",
                        to: cover.route(),
                        img {
                            style: "height: 12rem; border-radius: 0.375rem;",
                            src: "{cover.cover_url}",
                        }
                        div { style: "position: absolute; bottom: 0px; left: 0px; font-size: 0.875rem; background-image: linear-gradient(to top, #000000aa, transparent); width: 100%; color: #f7fafc; padding-bottom: 0.25rem; padding-top: 1.75rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; border-bottom-right-radius: 0.375rem; border-bottom-left-radius: 0.375rem;",
                            span { style: "margin: 0.125rem", "{cover.title}" }
                        }
                    }
                }
            }
        }
    }
}
