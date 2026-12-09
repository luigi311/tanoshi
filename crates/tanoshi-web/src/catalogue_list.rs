use std::collections::{BTreeMap, BTreeSet};

use dioxus::prelude::*;
use futures::{StreamExt, channel::mpsc, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use wasm_bindgen::UnwrapThrowExt;

use crate::common::{Cover, Spinner, icons};
use crate::route::Route;
use crate::utils::{
    is_tauri, load_session_json, local_storage, report, save_session_json, session_storage,
};
use crate::{catalogue, query};

const STORAGE_KEY: &str = "catalogue_list";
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

/// The global search, kept in session storage so going back from a result
/// shows the same results, without tabs replacing each other's.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
struct SearchState {
    /// The submitted search, which the results are for.
    keyword: String,
    is_search: bool,
    cover_list_map: BTreeMap<i64, SourceManga>,
    /// Sources not searched yet, resumed when the page is opened again.
    unfinished: BTreeSet<i64>,
    /// Sources whose search failed, which their Retry searches again.
    failed: BTreeSet<i64>,
}

/// Forgets the saved search.
pub fn clear_saved() {
    if let Some(storage) = session_storage() {
        let _ = storage.delete(STORAGE_KEY);
    }
}

#[component]
pub fn CatalogueList() -> Element {
    use_hook(|| {
        let storage = local_storage();
        storage.delete(catalogue::STORAGE_KEY).unwrap_throw();
        // Older versions saved the search here.
        storage.delete(STORAGE_KEY).unwrap_throw();
    });
    let mut state = use_signal(|| {
        let mut state = load_session_json::<SearchState>(STORAGE_KEY).unwrap_or_default();
        for source in state.cover_list_map.values_mut() {
            Cover::dedup(&mut source.covers);
        }
        state
    });
    // The search box, which only becomes the keyword when submitted.
    let mut draft = use_signal(|| state.peek().keyword.clone());
    // None when loading them failed, which Retry or a search reloads.
    let mut sources = use_resource(|| async {
        report(query::fetch_sources().await, "").map(|sources| {
            sources
                .into_iter()
                .map(|s| Source {
                    id: s.id,
                    name: s.name,
                    icon: s.icon,
                })
                .collect::<Vec<_>>()
        })
    });
    // Searches wait for a successful load, not the old list while reloading.
    let loaded = move || {
        *sources.state().read() == UseResourceState::Ready
            && matches!(*sources.read(), Some(Some(_)))
    };
    let failed = move || *sources.state().read() == UseResourceState::Ready && !loaded();
    // Whether the sources loaded and have this one.
    let installed = move |id: i64| {
        loaded()
            && sources
                .read()
                .iter()
                .flatten()
                .flatten()
                .any(|s| s.id == id)
    };

    // Tells the running search that a source is to be retried.
    let mut retries = use_hook(|| CopyValue::new(None::<mpsc::UnboundedSender<()>>));
    // Searches every source for `keyword`, a few at a time, showing each
    // source's results as they come in. Without a keyword, it resumes the
    // sources left unfinished for the saved keyword, keeping the results so
    // far.
    let mut search = use_action(move |keyword: Option<String>| async move {
        let sources = sources.peek().clone().flatten().unwrap_or_default();
        let keyword = if let Some(keyword) = keyword {
            let mut state = state.write();
            state.keyword = keyword.clone();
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
            state.unfinished = sources.iter().map(|s| s.id).collect();
            state.failed.clear();
            keyword
        } else {
            state.peek().keyword.clone()
        };
        save_session_json(STORAGE_KEY, &*state.peek());
        let (retry_sender, mut retried) = mpsc::unbounded();
        retries.set(Some(retry_sender));
        let mut searches = FuturesUnordered::new();
        let mut in_flight = BTreeSet::new();
        loop {
            // Picked from `unfinished` each time a search finishes or a
            // source is retried, so a retry takes a free slot at once.
            for source in &sources {
                if searches.len() < MAX_CONCURRENT_SOURCE_SEARCHES
                    && state.peek().unfinished.contains(&source.id)
                    && in_flight.insert(source.id)
                {
                    let (source, keyword) = (source.clone(), keyword.clone());
                    searches.push(async move {
                        let result =
                            query::fetch_manga_from_source(source.id, 1, Some(keyword), None).await;
                        (source, result)
                    });
                }
            }
            let (source, result) = futures::select! {
                finished = searches.next() => match finished {
                    Some(finished) => finished,
                    None => break,
                },
                _ = retried.next() => continue,
            };
            in_flight.remove(&source.id);
            match result {
                Ok(data) => {
                    let mut covers = data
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
                    Cover::dedup(&mut covers);
                    state.write().cover_list_map.insert(
                        source.id,
                        SourceManga {
                            name: source.name,
                            covers,
                        },
                    );
                }
                Err(e) => {
                    error!("Fetch manga from source failed: {e}");
                    state.write().failed.insert(source.id);
                }
            }
            state.write().unfinished.remove(&source.id);
            save_session_json(STORAGE_KEY, &*state.peek());
        }
        dioxus::Ok(())
    });
    // A search submitted before the sources arrived runs once they do, for
    // the keyword submitted, not later edits.
    let mut queued = use_signal(|| None::<String>);
    // Leaving the page aborted the saved search, so it resumes once the
    // sources arrive, unless a new search replaces it.
    let mut resume = use_hook(|| {
        let state = state.peek();
        CopyValue::new(state.is_search && !state.unfinished.is_empty())
    });
    use_effect(move || {
        if !loaded() {
            return;
        }
        // Rows saved for sources uninstalled since can't be searched or
        // opened.
        if !state.peek().cover_list_map.is_empty() {
            let installed: BTreeSet<i64> = sources
                .peek()
                .iter()
                .flatten()
                .flatten()
                .map(|s| s.id)
                .collect();
            {
                let mut state = state.write();
                state.unfinished.retain(|id| installed.contains(id));
                state.failed.retain(|id| installed.contains(id));
                state.cover_list_map.retain(|id, _| installed.contains(id));
            }
            save_session_json(STORAGE_KEY, &*state.peek());
        }
        if let Some(keyword) = queued() {
            queued.set(None);
            resume.set(false);
            search.call(Some(keyword));
        } else if resume.take() {
            search.call(None);
        }
    });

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
                        value: "{draft}",
                        oninput: move |e| draft.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Named(NamedKey::Enter) {
                                e.prevent_default();
                                // A blank query can't be kept in the URL More opens.
                                let keyword = draft();
                                if keyword.is_empty() {
                                    return;
                                }
                                if loaded() {
                                    search.call(Some(keyword));
                                } else {
                                    queued.set(Some(keyword));
                                    if failed() {
                                        sources.restart();
                                    }
                                }
                            }
                        },
                    }
                    button {
                        id: "cancel",
                        onclick: move |_| {
                            search.cancel();
                            queued.set(None);
                            draft.set(String::new());
                            state.set(SearchState::default());
                            clear_saved();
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
                    // A queued search needs the sources, and so do saved rows,
                    // to resume, retry or open More.
                    if failed()
                        && (queued.read().is_some() || !state.read().cover_list_map.is_empty())
                    {
                        RetrySources { sources }
                    } else if queued.read().is_some() {
                        Spinner {}
                    }
                    for (source_id, source_manga) in state.read().cover_list_map.iter() {
                        SourceResults {
                            key: "{source_id}",
                            source_id: *source_id,
                            name: source_manga.name.clone(),
                            covers: source_manga.covers.clone(),
                            // Searching, or waiting for the sources to resume.
                            loading: state.read().unfinished.contains(source_id)
                                && (search.pending() || (*resume.peek() && !failed())),
                            failed: state.read().failed.contains(source_id),
                            installed: installed(*source_id),
                            on_retry: move |source_id| {
                                {
                                    let mut state = state.write();
                                    state.failed.remove(&source_id);
                                    state.unfinished.insert(source_id);
                                }
                                save_session_json(STORAGE_KEY, &*state.peek());
                                if !search.pending() {
                                    search.call(None);
                                } else if let Some(retries) = &*retries.peek() {
                                    let _ = retries.unbounded_send(());
                                }
                            },
                            on_more: move |source_id| {
                                let state = state.peek();
                                save_session_json(STORAGE_KEY, &*state);
                                navigator().push(Route::catalogue(source_id, Some(state.keyword.clone())));
                            },
                        }
                    }
                }
            } else {
                ul { class: "content list",
                    if failed() {
                        RetrySources { sources }
                    } else if let Some(Some(sources)) = &*sources.read() {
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
fn RetrySources(sources: Resource<Option<Vec<Source>>>) -> Element {
    rsx! {
        div { class: "load-more-btn",
            button { onclick: move |_| sources.restart(), "Retry" }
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
                    query: Default::default(),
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
    failed: bool,
    installed: bool,
    on_more: EventHandler<i64>,
    on_retry: EventHandler<i64>,
) -> Element {
    rsx! {
        div {
            div { style: "display: flex; justify-content: space-between; margin: 0.25rem;",
                span { "{name}" }
                button {
                    opacity: if !installed { "0.5" },
                    disabled: !installed,
                    onclick: move |_| on_more.call(source_id),
                    "More"
                }
            }
            div { style: "overflow-x: scroll; overflow-y: hidden; white-space: nowrap; border-radius: 0.375rem;",
                if loading && covers.is_empty() {
                    Spinner {}
                } else if failed {
                    div { style: "display: flex; align-items: center; gap: 0.5rem; margin: 0.25rem;",
                        span { "Search failed" }
                        button {
                            opacity: if !installed { "0.5" },
                            disabled: !installed,
                            onclick: move |_| on_retry.call(source_id),
                            "Retry"
                        }
                    }
                }
                for cover in covers.iter() {
                    Link {
                        key: "{cover.id}-{cover.path}",
                        style: "margin: 0.25rem; position: relative;",
                        to: cover.route(),
                        img {
                            style: "height: 12rem; border-radius: 0.375rem;",
                            src: "{cover.cover_url}",
                            alt: "",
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
