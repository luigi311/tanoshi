use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use gloo_timers::future::TimeoutFuture;
use serde::{Deserialize, Serialize};
use wasm_bindgen::JsCast;
use web_sys::Element as WebElement;

use crate::account;
use crate::common::{Cover, Input, InputListSheet, Spinner, build_cover_nodes, icons, snackbar};
use crate::fast_dom;
use crate::migration;
use crate::query;
use crate::route::{CatalogueQuery, Route};
use crate::utils::{detach_report, go_back, load_json, replace_url, save_json};

pub const STORAGE_KEY: &str = "catalogue";

/// A source's manga, kept in local storage so going back from a manga shows
/// the same page of results.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
struct CatalogueState {
    /// Whose favorites the covers show. The catalogue is not kept for anyone
    /// else.
    user_id: Option<i64>,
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
            user_id: account::user_id(),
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
    fn load() -> Self {
        load_json::<Self>(STORAGE_KEY)
            .filter(|state| account::is_current(state.user_id))
            .unwrap_or_default()
    }

    /// Does nothing if the account changed while the page was open.
    fn save(&self) {
        if account::is_current(self.user_id) {
            save_json(STORAGE_KEY, self);
        }
    }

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

async fn fetch_page(
    source_id: i64,
    page: i64,
    keyword: Option<String>,
    is_filter: bool,
    latest: bool,
    filters: Vec<Input>,
) -> Result<(String, Vec<Cover>), String> {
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
    let result = if let Some(keyword) = keyword {
        query::fetch_manga_from_source(source_id, page, Some(keyword), None)
            .await
            .map(|data| covers!(data.browse_source))
    } else if is_filter {
        query::fetch_manga_from_source(source_id, page, None, Some(filters))
            .await
            .map(|data| covers!(data.browse_source))
    } else if latest {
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

#[derive(Default)]
struct CatalogueGridState {
    rendered_len: usize,
    rendered_gen: u64,
    rendered_migration: bool,
}

#[component]
fn CataloguePage(source_id: i64, latest: bool, query: Option<String>) -> Element {
    let mut migration_state = use_signal(|| migration::take(source_id));
    // Plain CopyValue holds the cover list and filter draft without cloning
    // hundreds of covers on every signal update.
    let mut state = use_hook(|| {
        let mut st = CatalogueState::load();
        if st.source_id != source_id || migration_state.peek().is_some() {
            st = CatalogueState {
                filters: if st.source_id == source_id {
                    std::mem::take(&mut st.filters)
                } else {
                    Vec::new()
                },
                ..Default::default()
            };
        }
        let cached_url = st.url();
        st.source_id = source_id;
        st.is_search = query.is_some();
        st.keyword = query.clone();
        st.latest = latest;
        if st.url() != cached_url {
            st.cover_list.clear();
            st.page = 0;
            st.is_filter = false;
        }
        CopyValue::new(st)
    });
    let mut source_name = use_signal(|| state.peek().source_name.clone());
    let mut is_search = use_signal(|| state.peek().is_search);
    // Incremented on full clear/replace; `covers_ver` increments on any change.
    let mut covers_reset_gen = use_signal(|| 0u64);
    let mut covers_ver = use_signal(|| 0u64);

    let mut filters = use_hook(|| CopyValue::new(state.peek().filters.clone()));
    let mut filters_ver = use_signal(|| 0u64);
    let mut show_filters = use_signal(|| false);
    let mut search_text = use_signal(|| query.clone().unwrap_or_default());
    let mut pending_migration = use_signal(|| None::<Cover>);
    let mut dirty_save = use_hook(|| CopyValue::new(false));

    let mut schedule_save = move || {
        if dirty_save.replace(true) {
            return;
        }
        spawn(async move {
            TimeoutFuture::new(0).await;
            if dirty_save.try_write().is_ok_and(|mut d| std::mem::take(&mut *d)) {
                state.peek().save();
            }
        });
    };

    let mut fetch_mangas = use_action(move |page: i64| {
        let (sid, keyword, is_filter, latest_mode, applied_filters, url) = {
            let st = state.peek();
            let mut copy = CatalogueState {
                source_id: st.source_id,
                keyword: st.keyword.clone(),
                latest: st.latest,
                ..Default::default()
            };
            copy.page = page;
            (
                st.source_id,
                st.keyword.clone(),
                st.is_filter,
                st.latest,
                if st.is_filter {
                    st.filters.clone()
                } else {
                    Vec::new()
                },
                copy.url(),
            )
        };
        replace_url(&url);
        async move {
            match fetch_page(sid, page, keyword, is_filter, latest_mode, applied_filters).await {
                Ok((name, covers)) => {
                    {
                        let mut st = state.write();
                        if st.source_name != name {
                            st.source_name = name.clone();
                            source_name.set(name);
                        }
                        st.page = page;
                        if page == 1 {
                            st.cover_list = covers;
                            Cover::dedup(&mut st.cover_list);
                            covers_reset_gen += 1;
                        } else {
                            Cover::extend_dedup(&mut st.cover_list, covers);
                        }
                    }
                    covers_ver += 1;
                }
                Err(e) => snackbar::show(e),
            }
            schedule_save();
            dioxus::Ok(())
        }
    });

    let mut restart = move |update: &dyn Fn(&mut CatalogueState)| {
        {
            let mut st = state.write();
            st.cover_list.clear();
            st.page = 0;
            update(&mut st);
        }
        covers_reset_gen += 1;
        covers_ver += 1;
        fetch_mangas.call(1);
    };

    use_hook(move || {
        if state.peek().page == 0 {
            fetch_mangas.call(1);
        } else {
            replace_url(&state.peek().url());
        }
    });

    use_drop(move || {
        if dirty_save.replace(false) {
            state.peek().save();
        }
    });

    let mut open_filters = use_hook(|| CopyValue::new(false));
    let mut fetch_filters = use_action(move || async move {
        match query::fetch_source_filters(source_id).await {
            Ok(data) => {
                filters.set(data.source.filters);
                filters_ver += 1;
                if open_filters.take() {
                    show_filters.set(true);
                }
            }
            Err(e) => snackbar::show(format!("Fetch manga from source failed: {e}")),
        }
        dioxus::Ok(())
    });

    let mut migrate = use_action(move |from_manga_id: i64, to_cover: Cover| async move {
        let write = query::migrate_manga(from_manga_id, source_id, to_cover.path);
        if let Some(result) = detach_report(write, "Migration failed").await {
            snackbar::show(migration::summary(
                result.matched_chapters,
                result.read_chapters,
                result.ambiguous_chapters,
                &result.replaced_trackers,
            ));
            migration_state.set(None);
            navigator().push(Route::Manga {
                manga_id: result.manga_id,
            });
        }
        dioxus::Ok(())
    });
    let loading = fetch_mangas.pending() || fetch_filters.pending() || migrate.pending();

    let from_title = migration_state
        .read()
        .as_ref()
        .map(|s| s.from_title.clone());

    rsx! {
        div {
            div { class: "topbar",
                if is_search() {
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
                            is_search.set(false);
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
                    span { class: "title", "{source_name}" }
                    div { style: "min-width: 5rem; display: flex; justify-content: flex-end;",
                        button {
                            id: "search",
                            onclick: move |_| {
                                open_filters.set(false);
                                state.write().is_search = true;
                                is_search.set(true);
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
                        opacity: if migrate.pending() { "0.5" },
                        disabled: migrate.pending(),
                        onclick: move |_| migration_state.set(None),
                        "Cancel"
                    }
                }
            }
            div { style: "padding: 0.5rem",
                CatalogueGrid {
                    state,
                    covers_ver,
                    covers_reset_gen,
                    is_migration: from_title.is_some(),
                    on_select_migration: move |idx: usize| {
                        if !migrate.pending()
                            && let Some(cover) = state.peek().cover_list.get(idx).cloned()
                        {
                            pending_migration.set(Some(cover));
                        }
                    },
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
                version: filters_ver,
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
fn CatalogueGrid(
    state: CopyValue<CatalogueState>,
    covers_ver: Signal<u64>,
    covers_reset_gen: Signal<u64>,
    is_migration: bool,
    on_select_migration: EventHandler<usize>,
) -> Element {
    let mut grid_el = use_signal(|| None::<WebElement>);
    let mut gs = use_hook(|| CopyValue::new(CatalogueGridState::default()));

    use_effect(use_reactive!(|is_migration| {
        let _ver = covers_ver();
        let reset_gen = covers_reset_gen();
        let Some(grid) = grid_el.read().clone() else {
            return;
        };
        let st = state.peek();
        let covers = &st.cover_list;
        let mut g = gs.write();
        let full_rebuild = g.rendered_gen != reset_gen
            || g.rendered_migration != is_migration
            || covers.len() < g.rendered_len;
        if full_rebuild {
            grid.set_inner_html("");
            if !covers.is_empty() {
                let nodes = build_cover_nodes(covers, is_migration);
                fast_dom::covers_append(&grid, &nodes, 0);
            }
            g.rendered_len = covers.len();
            g.rendered_gen = reset_gen;
            g.rendered_migration = is_migration;
        } else if covers.len() > g.rendered_len {
            let new_slice = &covers[g.rendered_len..];
            let nodes = build_cover_nodes(new_slice, is_migration);
            let offset = if is_migration { g.rendered_len as u32 } else { 0 };
            fast_dom::covers_append(&grid, &nodes, offset);
            g.rendered_len = covers.len();
        }
    }));

    rsx! {
        div {
            class: "manga-grid",
            onmounted: move |e| {
                if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                    grid_el.set(Some(el));
                }
            },
            onclick: move |e| {
                if is_migration {
                    let raw = e.data().as_web_event();
                    if let Some(target) = raw.target() {
                        let idx = fast_dom::closest_idx(target.as_ref(), "button.manga-cover");
                        if idx >= 0 {
                            on_select_migration.call(idx as usize);
                        }
                    }
                } else {
                    fast_dom::handle_delegated_link_click(&e);
                }
            },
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
