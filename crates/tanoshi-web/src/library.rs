use std::cmp::Ordering;

use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use wasm_bindgen::JsCast;
use web_sys::Element as WebElement;

use crate::common::{
    Cover, LibraryFilter, LibraryOrder, LibrarySettings, LibrarySettingsSheet, LibrarySort,
    LibrarySortBy, Spinner, build_cover_nodes, icons,
};
use crate::fast_dom;
use crate::query;
use crate::route::Route;
use crate::utils::{is_tauri, report};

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
    /// Pre-lowercased titles for allocation-free search filtering.
    titles_lower: Vec<String>,
}

async fn fetch_library(category_id: Option<i64>) -> Option<LibraryData> {
    // Fetch category metadata and favorite covers in parallel.
    let (cat_info, covers_res) = match category_id {
        Some(id) => {
            let (cat, covers) = futures::join!(
                query::fetch_category_detail(id),
                query::fetch_manga_from_favorite(Some(id))
            );
            let res = report(cat, "failed to fetch library")?;
            ((res.name, true), covers)
        }
        None => {
            let (cats, covers) = futures::join!(
                query::fetch_categories(),
                query::fetch_manga_from_favorite(None)
            );
            let res = report(cats, "failed to fetch categories")?;
            (("Default".to_string(), res.len() > 1), covers)
        }
    };
    // A failed covers request is reported, and keeps the category navigation.
    let covers = report(covers_res, "failed to fetch library").unwrap_or_default();
    let titles_lower = covers.iter().map(|c| c.title.to_lowercase()).collect();
    Some(LibraryData {
        category_name: cat_info.0,
        categories_available: cat_info.1,
        covers,
        titles_lower,
    })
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
    let mut library_gen = use_hook(|| CopyValue::new(0u64));
    let library = use_resource(move || async move {
        let result = fetch_library(category_id).await;
        let next = *library_gen.peek() + 1;
        library_gen.set(next);
        result
    });
    let settings = use_signal(LibrarySettings::load);
    let mut show_settings = use_signal(|| false);
    let mut is_search = use_signal(|| false);
    let mut keyword = use_signal(String::new);

    let (category_name, categories_available) = match &*library.read() {
        Some(Some(data)) => (data.category_name.clone(), data.categories_available),
        _ => ("Default".to_string(), category_id.is_some()),
    };

    rsx! {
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
                LibraryGrid { library, library_gen, settings, keyword }
            }
        }
    }
}

#[derive(Default)]
struct GridCache {
    /// Cached DOM nodes for the current library dataset so filter, sort, and
    /// search never recreate DOM nodes or re-decode images.
    nodes: Option<js_sys::Array>,
    /// Monotonic generation of the `library` resource used to detect dataset replacement.
    dataset_gen: u64,
}

#[component]
fn LibraryGrid(
    library: Resource<Option<LibraryData>>,
    library_gen: CopyValue<u64>,
    settings: Signal<LibrarySettings>,
    keyword: Signal<String>,
) -> Element {
    let mut grid_el = use_signal(|| None::<WebElement>);
    let mut cache = use_hook(|| CopyValue::new(GridCache::default()));

    use_effect(move || {
        let Some(grid) = grid_el.read().clone() else {
            return;
        };
        let lib_guard = library.read();
        let Some(data) = lib_guard.as_ref().and_then(Option::as_ref) else {
            if lib_guard.is_some() {
                grid.set_inner_html("");
                cache.set(GridCache::default());
            }
            return;
        };
        let settings = settings.read();
        let kw = keyword.read().to_lowercase();

        let cur_gen = *library_gen.peek();
        let len = data.covers.len();
        let nodes = {
            let mut c = cache.write();
            if c.nodes.is_none() || c.dataset_gen != cur_gen {
                let created = build_cover_nodes(&data.covers, false);
                c.nodes = Some(created.clone());
                c.dataset_gen = cur_gen;
                created
            } else {
                c.nodes.as_ref().unwrap().clone()
            }
        };

        let mut indices = Vec::with_capacity(len);
        for (i, cover) in data.covers.iter().enumerate() {
            if !kw.is_empty() && !data.titles_lower[i].contains(&kw) {
                continue;
            }
            let ok = match settings.filter {
                LibraryFilter::None => true,
                LibraryFilter::Read => cover.unread_chapter_count == 0,
                LibraryFilter::Unread => cover.unread_chapter_count > 0,
            };
            if ok {
                indices.push(i as u32);
            }
        }
        indices.sort_by(|&ia, &ib| {
            compare(
                settings.sort,
                &data.covers[ia as usize],
                &data.covers[ib as usize],
            )
        });
        fast_dom::covers_replace(&grid, &nodes, &indices);
    });

    use_drop(move || {
        cache.set(GridCache::default());
    });

    rsx! {
        div {
            class: "manga-grid",
            onmounted: move |e| {
                if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                    grid_el.set(Some(el));
                }
            },
            onclick: move |e| fast_dom::handle_delegated_link_click(&e),
        }
    }
}
