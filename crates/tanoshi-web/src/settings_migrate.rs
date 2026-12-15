use std::collections::{BTreeMap, HashSet};

use dioxus::prelude::*;

use crate::common::{Cover, Spinner, snackbar};
use crate::route::Route;
use crate::utils::report;
use crate::{migration, query};

#[derive(Debug, Clone, PartialEq)]
struct Source {
    id: i64,
    name: String,
    icon: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Library {
    sources: Vec<Source>,
    /// Library manga by source id, sorted by title.
    grouped: BTreeMap<i64, Vec<Cover>>,
}

async fn fetch_library() -> Library {
    let sources = report(query::fetch_sources().await, "Failed to fetch sources")
        .unwrap_or_default()
        .into_iter()
        .map(|s| Source {
            id: s.id,
            name: s.name,
            icon: s.icon,
        })
        .collect();
    // library(categoryId: null) only returns uncategorized manga, so every
    // category has to be fetched too.
    let mut category_ids = vec![None];
    if let Some(categories) = report(
        query::fetch_categories().await,
        "Failed to fetch categories",
    ) {
        category_ids.extend(categories.iter().filter_map(|c| c.id).map(Some));
    }
    let results = futures::future::join_all(
        category_ids
            .into_iter()
            .map(query::fetch_manga_from_favorite),
    )
    .await;
    let mut grouped: BTreeMap<i64, Vec<Cover>> = BTreeMap::new();
    let mut seen = HashSet::new();
    for result in results {
        for cover in report(result, "Failed to fetch library").unwrap_or_default() {
            if seen.insert(cover.id) {
                grouped.entry(cover.source_id).or_default().push(cover);
            }
        }
    }
    for covers in grouped.values_mut() {
        covers.sort_by(|a, b| a.title.cmp(&b.title));
    }
    Library { sources, grouped }
}

#[component]
pub fn SettingsMigrate() -> Element {
    let library = use_resource(fetch_library);
    let mut selected = use_signal(|| None::<Cover>);

    let library_ref = library.read();
    let source_name = |source_id: i64| {
        library_ref
            .as_ref()
            .and_then(|l| l.sources.iter().find(|s| s.id == source_id))
            .map(|s| s.name.clone())
            .unwrap_or_else(|| format!("Source {source_id}"))
    };

    rsx! {
        div { class: "content", style: "padding: 0.5rem",
            div { style: "margin-bottom: 0.5rem",
                h2 { "Migrate Manga" }
                div { style: "font-size: 0.875rem; opacity: 0.8;",
                    "Pick a manga from your library, then choose the destination source and manga. Categories, read progress, and trackers are carried over. The old manga leaves your library but keeps its reading history."
                }
            }
            if library_ref.is_none() {
                Spinner {}
            }
            div {
                for (source_id, covers) in library_ref.iter().flat_map(|l| l.grouped.iter()) {
                    div { key: "{source_id}", style: "margin-bottom: 1rem",
                        div { style: "display: flex; justify-content: space-between; align-items: center; margin: 0.25rem 0;",
                            h3 { {source_name(*source_id)} }
                            span { style: "font-size: 0.875rem; opacity: 0.8;", "{covers.len()}" }
                        }
                        ul { class: "list group",
                            for cover in covers.iter().cloned() {
                                li {
                                    key: "{cover.id}",
                                    class: "list-item",
                                    style: "display: flex; justify-content: space-between; align-items: center;",
                                    span { style: "overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
                                        "{cover.title}"
                                    }
                                    button {
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            selected.set(Some(cover.clone()));
                                        },
                                        "Migrate"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(cover) = selected() {
                div { style: "position: fixed; inset: 0; background: rgba(0,0,0,0.5); z-index: 9999;",
                    div { style: "background: var(--modal-background-color); color: var(--color); box-shadow: var(--shadow); border-radius: 0.75rem; max-width: 32rem; margin: 10vh auto; padding: 1rem;",
                        h3 { style: "margin: 0 0 0.25rem 0", "Choose destination source" }
                        div { style: "font-size: 0.9rem; opacity: 0.8;", "Migrate: {cover.title}" }
                        div { style: "height: 0.75rem" }
                        ul { class: "list group",
                            for source in library_ref.iter().flat_map(|l| l.sources.iter()).filter(|s| s.id != cover.source_id).cloned() {
                                li {
                                    key: "{source.id}",
                                    class: "list-item",
                                    style: "display: flex; justify-content: space-between; align-items: center;",
                                    div { style: "display: flex; align-items: center;",
                                        img {
                                            style: "width: 1.75rem; height: 1.75rem; margin-right: 0.5rem;",
                                            src: "{source.icon}",
                                            alt: "",
                                        }
                                        span { "{source.name}" }
                                    }
                                    button {
                                        onclick: {
                                            let cover = cover.clone();
                                            move |_| {
                                                // Tells the catalogue it is picking a target.
                                                let saved = migration::set(&migration::MigrationState {
                                                    from_manga_id: cover.id,
                                                    from_source_id: cover.source_id,
                                                    from_title: cover.title.clone(),
                                                    to_source_id: source.id,
                                                });
                                                if let Err(e) = saved {
                                                    snackbar::show(format!("Failed to start migration: {e}"));
                                                    return;
                                                }
                                                selected.set(None);
                                                navigator().push(Route::catalogue(source.id, Some(cover.title.clone())));
                                            }
                                        },
                                        "Select"
                                    }
                                }
                            }
                        }
                        div { style: "display: flex; justify-content: flex-end; margin-top: 0.75rem;",
                            button { onclick: move |_| selected.set(None), "Cancel" }
                        }
                    }
                }
            }
        }
    }
}
