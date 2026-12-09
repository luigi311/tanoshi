use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::common::{Cover, CoverCard, Input, InputListSheet, Spinner, icons, snackbar};
use crate::migration;
use crate::query;
use crate::route::{CatalogueQuery, Route};
use crate::utils::{detach_report, go_back, load_json, replace_url, save_json};

pub const STORAGE_KEY: &str = "catalogue";

/// A source's manga, kept in local storage so going back from a manga shows
/// the same page of results.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
struct CatalogueState {
    source_id: i64,
    source_name: String,
    keyword: Option<String>,
    latest: bool,
    /// The last page loaded, 0 before the first. Older versions saved the
    /// page requested as `page`, even if it failed, so their caches lack
    /// this field and are discarded.
    #[serde(rename = "loaded_page")]
    page: i64,
    is_search: bool,
    is_filter: bool,
    cover_list: Vec<Cover>,
    filters: Vec<Input>,
}

impl Default for CatalogueState {
    fn default() -> Self {
        Self {
            source_id: 0,
            source_name: "Catalogue".to_string(),
            keyword: None,
            latest: false,
            page: 0,
            is_search: false,
            is_filter: false,
            cover_list: Vec::new(),
            filters: Vec::new(),
        }
    }
}

impl CatalogueState {
    /// A search started from Latest stays on the Latest route, so reloading
    /// it and cancelling it go back to Latest.
    fn url(&self) -> String {
        let query = CatalogueQuery(self.keyword.clone());
        let route = if self.latest {
            Route::CatalogueLatest {
                source_id: self.source_id,
                query,
            }
        } else {
            Route::Catalogue {
                source_id: self.source_id,
                query,
            }
        };
        route.to_string()
    }
}

/// `/catalogue/:source_id`, popular manga or a search.
#[component]
pub fn Catalogue(source_id: i64, query: CatalogueQuery) -> Element {
    let query = query.0;
    rsx! {
        CataloguePage { key: "{source_id}-{query:?}", source_id, latest: false, query }
    }
}

/// `/catalogue/:source_id/latest`, or a search started from Latest.
#[component]
pub fn CatalogueLatest(source_id: i64, query: CatalogueQuery) -> Element {
    let query = query.0;
    rsx! {
        CataloguePage { key: "{source_id}-latest-{query:?}", source_id, latest: true, query }
    }
}

fn to_covers<'a>(
    source_id: i64,
    items: impl Iterator<Item = (i64, &'a str, &'a str, &'a str, bool)>,
) -> Vec<Cover> {
    items
        .map(|(id, path, title, cover_url, is_favorite)| {
            Cover::new(
                id,
                source_id,
                path.to_string(),
                title.to_string(),
                cover_url.to_string(),
                is_favorite,
                None,
                0,
            )
        })
        .collect()
}

async fn fetch_page(state: &CatalogueState) -> Result<(String, Vec<Cover>), String> {
    let (source_id, page) = (state.source_id, state.page);
    macro_rules! covers {
        ($data:ident . $field:ident) => {
            (
                $data.source.name,
                to_covers(
                    source_id,
                    $data.$field.iter().map(|m| {
                        (
                            m.id,
                            m.path.as_str(),
                            m.title.as_str(),
                            m.cover_url.as_str(),
                            m.is_favorite,
                        )
                    }),
                ),
            )
        };
    }
    let result = if let Some(keyword) = state.keyword.clone() {
        query::fetch_manga_from_source(source_id, page, Some(keyword), None)
            .await
            .map(|data| covers!(data.browse_source))
    } else if state.is_filter {
        query::fetch_manga_from_source(source_id, page, None, Some(state.filters.clone()))
            .await
            .map(|data| covers!(data.browse_source))
    } else if state.latest {
        query::get_latest_manga(source_id, page)
            .await
            .map(|data| covers!(data.get_latest_manga))
    } else {
        query::get_popular_manga(source_id, page)
            .await
            .map(|data| covers!(data.get_popular_manga))
    };
    result.map_err(|e| format!("Fetch manga from source failed: {e}"))
}

#[component]
fn CataloguePage(source_id: i64, latest: bool, query: Option<String>) -> Element {
    // Consumed once, so a later visit doesn't restore it. Cancel and a
    // finished migration clear it too.
    let mut migration_state = use_signal(|| {
        let ms = migration::get().filter(|s| s.to_source_id == source_id);
        if ms.is_some() {
            migration::clear();
        }
        ms
    });
    let mut state = use_signal(|| {
        let mut state = load_json::<CatalogueState>(STORAGE_KEY).unwrap_or_default();
        // Don't flash another source's results, and don't let a cached grid
        // shadow the migration's prefilled search.
        if state.source_id != source_id || migration_state.peek().is_some() {
            state = CatalogueState {
                filters: if state.source_id == source_id {
                    std::mem::take(&mut state.filters)
                } else {
                    Vec::new()
                },
                ..Default::default()
            };
        }
        let cached_url = state.url();
        state.source_id = source_id;
        state.is_search = query.is_some();
        state.keyword = query.clone();
        state.latest = latest;
        if state.url() != cached_url {
            // Results cached for another search or mode of this source.
            state.cover_list.clear();
            state.page = 0;
            state.is_filter = false;
        }
        state
    });
    // The sheet's draft. The applied filters are `state.filters`, which
    // Apply copies it to.
    let mut filters = use_signal(|| state.peek().filters.clone());
    let mut show_filters = use_signal(|| false);
    let mut search_text = use_signal(|| query.clone().unwrap_or_default());
    let mut pending_migration = use_signal(|| None::<Cover>);

    // Fetches `page`, replacing the results on the first page. `state.page`
    // only advances once its covers arrive, so a failed page is retried.
    let mut fetch_mangas = use_action(move |page: i64| {
        let mut snapshot = state.peek().clone();
        snapshot.page = page;
        replace_url(&snapshot.url());
        async move {
            match fetch_page(&snapshot).await {
                Ok((source_name, covers)) => {
                    let mut state = state.write();
                    state.source_name = source_name;
                    state.page = page;
                    if page == 1 {
                        state.cover_list = covers;
                    } else {
                        state.cover_list.extend(covers);
                    }
                    Cover::dedup(&mut state.cover_list);
                }
                Err(e) => snackbar::show(e),
            }
            save_json(STORAGE_KEY, &*state.peek());
            dioxus::Ok(())
        }
    });
    // Start a new search or browse from the first page.
    let mut restart = move |update: &dyn Fn(&mut CatalogueState)| {
        {
            let mut state = state.write();
            state.cover_list.clear();
            state.page = 0;
            update(&mut state);
        }
        fetch_mangas.call(1);
    };
    use_hook(move || {
        // An empty page that loaded is kept; one that failed is retried.
        if state.peek().page == 0 {
            fetch_mangas.call(1);
        } else {
            replace_url(&state.peek().url());
        }
    });

    // Opens the sheet once the filters arrive, so Apply can't send an empty
    // draft before then, unless a search was opened meanwhile.
    let mut open_filters = use_hook(|| CopyValue::new(false));
    let mut fetch_filters = use_action(move || async move {
        match query::fetch_source_filters(source_id).await {
            Ok(data) => {
                filters.set(data.source.filters);
                if open_filters.take() {
                    show_filters.set(true);
                }
            }
            Err(e) => snackbar::show(format!("Fetch manga from source failed: {e}")),
        }
        dioxus::Ok(())
    });

    let mut migrate = use_action(move |from_manga_id: i64, to_cover: Cover| async move {
        // By source path: browsed manga may not be in the database yet, so
        // their id can be 0.
        let write = query::migrate_manga(from_manga_id, source_id, to_cover.path);
        if let Some(manga_id) = detach_report(write, "Migration failed").await {
            snackbar::show("Migration complete".to_string());
            migration::clear();
            migration_state.set(None);
            navigator().push(Route::Manga { manga_id });
        }
        dioxus::Ok(())
    });
    let loading = fetch_mangas.pending() || fetch_filters.pending() || migrate.pending();

    let is_search = state.read().is_search;
    let from_title = migration_state
        .read()
        .as_ref()
        .map(|s| s.from_title.clone());

    rsx! {
        div {
            div { class: "topbar",
                if is_search {
                    input {
                        style: "width: 100%",
                        placeholder: "Search",
                        r#type: "text",
                        autofocus: true,
                        value: "{search_text}",
                        oninput: move |e| search_text.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Named(NamedKey::Enter) {
                                e.prevent_default();
                                // A blank search keeps the current results.
                                let text = search_text();
                                if !text.is_empty() {
                                    restart(&|state| state.keyword = Some(text.clone()));
                                }
                            }
                        },
                    }
                    button {
                        id: "cancel",
                        onclick: move |_| {
                            state.write().is_search = false;
                            search_text.set(String::new());
                            if state.peek().keyword.is_some() {
                                restart(&|state| state.keyword = None);
                            }
                        },
                        icons::Outline { d: icons::X }
                    }
                } else {
                    button {
                        style: "display: flex; align-items: center;",
                        onclick: move |_| go_back(),
                        icons::Outline { d: icons::CHEVRON_LEFT }
                        span { "Sources" }
                    }
                    span { class: "title", "{state.read().source_name}" }
                    div { style: "min-width: 5rem; display: flex; justify-content: flex-end;",
                        button {
                            id: "search",
                            onclick: move |_| {
                                open_filters.set(false);
                                state.write().is_search = true;
                            },
                            icons::Outline { d: icons::SEARCH }
                        }
                        button {
                            id: "filter",
                            style: "margin-left: 0.5rem",
                            onclick: move |_| {
                                if filters.peek().is_empty() {
                                    open_filters.set(true);
                                    fetch_filters.call();
                                } else {
                                    show_filters.set(true);
                                }
                            },
                            icons::Outline { d: icons::FILTER }
                        }
                    }
                }
            }
            div { class: "topbar-spacing" }
            if let Some(from_title) = &from_title {
                div { style: "margin: 0.5rem; padding: 0.5rem 0.75rem; border-radius: 0.5rem; background: rgba(255,255,255,0.06); display: flex; justify-content: space-between; align-items: center;",
                    div { style: "display: flex; flex-direction: column;",
                        span { "Migration mode" }
                        span { style: "font-size: 0.875rem; opacity: 0.85;",
                            if migrate.pending() {
                                "Migrating: {from_title}"
                            } else {
                                "Select the destination manga for: {from_title}"
                            }
                        }
                    }
                    button {
                        // The write can't be cancelled once it is sent.
                        opacity: if migrate.pending() { "0.5" },
                        disabled: migrate.pending(),
                        onclick: move |_| {
                            migration::clear();
                            migration_state.set(None);
                        },
                        "Cancel"
                    }
                }
            }
            div { style: "padding: 0.5rem",
                div { class: "manga-grid",
                    for cover in state.read().cover_list.iter() {
                        if from_title.is_some() {
                            MigrationTarget {
                                key: "{cover.id}-{cover.path}",
                                cover: cover.clone(),
                                // No new target while a migration is in flight.
                                onselect: move |cover| {
                                    if !migrate.pending() {
                                        pending_migration.set(Some(cover));
                                    }
                                },
                            }
                        } else {
                            CoverCard { key: "{cover.id}-{cover.path}", cover: cover.clone() }
                        }
                    }
                }
                div { class: "load-more-btn",
                    if loading {
                        Spinner {}
                    } else {
                        button {
                            onclick: move |_| {
                                let next = state.peek().page + 1;
                                fetch_mangas.call(next);
                            },
                            "Load More"
                        }
                    }
                }
            }
            if let Some(to_cover) = pending_migration() {
                ConfirmMigration {
                    from_title: from_title.clone().unwrap_or_default(),
                    to_cover,
                    on_cancel: move |_| pending_migration.set(None),
                    on_confirm: move |cover| {
                        pending_migration.set(None);
                        if let Some(ms) = migration_state()
                            && !migrate.pending()
                        {
                            migrate.call(ms.from_manga_id, cover);
                        }
                    },
                }
            }
            InputListSheet {
                inputs: filters,
                show: show_filters,
                on_apply: move |_| {
                    show_filters.set(false);
                    let applied = filters.peek().clone();
                    restart(&|state| {
                        state.keyword = None;
                        state.latest = false;
                        state.is_filter = true;
                        state.filters = applied.clone();
                    });
                },
            }
        }
    }
}

#[component]
fn MigrationTarget(cover: Cover, onselect: EventHandler<Cover>) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: "manga-cover animate__animated animate__faster animate__fadeIn",
            onclick: {
                let cover = cover.clone();
                move |_| onselect.call(cover.clone())
            },
            img { src: "{cover.cover_url}", alt: "", loading: "lazy" }
            span { class: "title",
                span { "{cover.title}" }
            }
        }
    }
}

/// `window.confirm` doesn't work in the tauri webview (its dialog plugin
/// makes it async), so confirming is an in-app modal.
#[component]
fn ConfirmMigration(
    from_title: String,
    to_cover: Cover,
    on_cancel: EventHandler,
    on_confirm: EventHandler<Cover>,
) -> Element {
    rsx! {
        div { style: "position: fixed; inset: 0; background: rgba(0,0,0,0.5); z-index: 9999;",
            div { style: "background: var(--modal-background-color); color: var(--color); box-shadow: var(--shadow); border-radius: 0.75rem; max-width: 32rem; margin: 10vh auto; padding: 1rem;",
                h3 { style: "margin: 0 0 0.5rem 0", "Confirm migration" }
                div { "From: {from_title}" }
                div { "To: {to_cover.title}" }
                div { style: "display: flex; justify-content: flex-end; gap: 0.5rem; margin-top: 0.75rem;",
                    button { onclick: move |_| on_cancel.call(()), "Cancel" }
                    button { onclick: move |_| on_confirm.call(to_cover.clone()), "Migrate" }
                }
            }
        }
    }
}
