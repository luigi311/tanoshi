use std::cmp::Ordering;

use dioxus::prelude::*;

use crate::common::{
    Cover, CoverCard, LibraryFilter, LibraryOrder, LibrarySettings, LibrarySettingsSheet,
    LibrarySort, LibrarySortBy, Spinner, icons, snackbar,
};
use crate::query;
use crate::route::Route;
use crate::utils::is_tauri;

/// `/library`: the default category.
#[component]
pub fn Library() -> Element {
    rsx! { LibraryPage { category_id: None } }
}

/// `/library/:category_id`
#[component]
pub fn CategoryLibrary(category_id: i64) -> Element {
    rsx! { LibraryPage { key: "{category_id}", category_id: Some(category_id) } }
}

#[derive(Clone, PartialEq)]
struct LibraryData {
    category_name: String,
    categories_available: bool,
    covers: Vec<Cover>,
}

async fn fetch_library(category_id: Option<i64>) -> Option<LibraryData> {
    let (category_name, categories_available) = match category_id {
        Some(id) => match query::fetch_category_detail(id).await {
            Ok(res) => (res.name, true),
            Err(e) => {
                snackbar::show(format!("failed to fetch library {e}"));
                return None;
            }
        },
        None => match query::fetch_categories().await {
            Ok(res) => ("Default".to_string(), res.len() > 1),
            Err(e) => {
                snackbar::show(format!("failed to fetch categories {e}"));
                return None;
            }
        },
    };
    match query::fetch_manga_from_favorite(category_id).await {
        Ok(covers) => Some(LibraryData {
            category_name,
            categories_available,
            covers,
        }),
        Err(e) => {
            snackbar::show(format!("failed to fetch library {e}"));
            None
        }
    }
}

fn compare(sort: LibrarySort, a: &Cover, b: &Cover) -> Ordering {
    let ordering = match sort.by {
        LibrarySortBy::Alphabetical => a.title.partial_cmp(&b.title).unwrap_or(Ordering::Equal),
        LibrarySortBy::RecentlyRead => a
            .last_read_at
            .unwrap_or_default()
            .cmp(&b.last_read_at.unwrap_or_default()),
    };
    match sort.order {
        LibraryOrder::Asc => ordering,
        LibraryOrder::Desc => ordering.reverse(),
    }
}

#[component]
fn LibraryPage(category_id: Option<i64>) -> Element {
    let library = use_resource(move || fetch_library(category_id));
    let settings = use_signal(LibrarySettings::load);
    let mut show_settings = use_signal(|| false);
    let mut is_search = use_signal(|| false);
    let mut keyword = use_signal(String::new);

    let covers = use_memo(move || {
        let library = library.read();
        let Some(Some(library)) = &*library else {
            return Vec::new();
        };
        let settings = settings.read();
        let keyword = keyword.read().to_lowercase();
        let mut covers: Vec<Cover> = library
            .covers
            .iter()
            .filter(|cover| keyword.is_empty() || cover.title.to_lowercase().contains(&keyword))
            .filter(|cover| match settings.filter {
                LibraryFilter::None => true,
                LibraryFilter::Read => cover.unread_chapter_count == 0,
                LibraryFilter::Unread => cover.unread_chapter_count > 0,
            })
            .cloned()
            .collect();
        covers.sort_by(|a, b| compare(settings.sort, a, b));
        covers
    });

    let (category_name, categories_available) = match &*library.read() {
        Some(Some(data)) => (data.category_name.clone(), data.categories_available),
        _ => ("Default".to_string(), category_id.is_some()),
    };

    rsx! {
        // No context menu, so long presses on mobile don't pop one up.
        div { oncontextmenu: move |e| e.prevent_default(),
            div { class: if is_tauri() { "topbar tauri" } else { "topbar" },
                if !is_search() {
                    if categories_available {
                        Link {
                            class: "button",
                            style: "display: flex; align-items: center;",
                            to: Route::LibraryList {},
                            icons::Outline { d: icons::CHEVRON_LEFT }
                            span { "Categories" }
                        }
                    } else {
                        div { style: "min-width: 5rem" }
                    }
                }
                if is_search() {
                    input {
                        style: "flex-grow: 1",
                        placeholder: "Search",
                        r#type: "text",
                        autofocus: true,
                        oninput: move |e| keyword.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Named(NamedKey::Enter) {
                                e.prevent_default();
                            }
                        },
                    }
                } else {
                    span { class: "title", "{category_name}" }
                }
                div { style: "min-width: 5rem",
                    button {
                        style: "margin-left: 0.5rem; margin-right: 0.5rem;",
                        onclick: move |_| {
                            if is_search() {
                                is_search.set(false);
                                keyword.set(String::new());
                            } else {
                                is_search.set(true);
                            }
                        },
                        if is_search() {
                            icons::Outline { d: icons::X }
                        } else {
                            icons::Outline { d: icons::SEARCH }
                        }
                    }
                    button {
                        style: "margin-left: 0.5rem; margin-right: 0.5rem;",
                        onclick: move |_| show_settings.toggle(),
                        icons::Outline { d: icons::FILTER }
                    }
                }
            }
            div { class: "topbar-spacing" }
            if library.read().is_none() {
                Spinner { fullscreen: true }
            }
            LibrarySettingsSheet { settings, show: show_settings }
            div { class: "main", style: "padding: 0.5rem",
                div { class: "manga-grid",
                    for cover in covers.read().iter() {
                        CoverCard { key: "{cover.id}", cover: cover.clone() }
                    }
                }
            }
        }
    }
}
