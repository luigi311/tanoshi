use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use futures::{StreamExt, channel::mpsc, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use wasm_bindgen::{JsCast, UnwrapThrowExt};
use web_sys::Element as WebElement;

use crate::common::{Cover, Spinner, icons};
use crate::fast_dom;
use crate::route::Route;
use crate::utils::{
    SessionSaveError, is_tauri, load_session_json, local_storage, monotonic_now_ms, report,
    save_session_json, session_storage, use_window_listener,
};
use crate::{account, catalogue, query};

const STORAGE_KEY: &str = "catalogue_list";
const MAX_CONCURRENT_SOURCE_SEARCHES: usize = 4;
const CHECKPOINT_INTERVAL_MS: f64 = 500.0;

thread_local! {
    /// Incremented by [`clear_saved`] so a cleared search is never restored by
    /// a pending `dirty_save` flush during unmount or `pagehide`.
    static SAVE_EPOCH: Cell<u64> = const { Cell::new(0) };
}

fn current_save_epoch() -> u64 {
    SAVE_EPOCH.with(Cell::get)
}

/// Persists `state` to `sessionStorage`. If the combined payload exceeds
/// storage quota, drops the results taking the most space until the rest fits.
/// Dropped sources are saved as unfinished, so a reload searches them again.
/// Does nothing if the account changed while the page was open.
fn save_search_state(state: &SearchState) {
    if !account::is_current(state.user_id) {
        return;
    }
    if !matches!(
        save_session_json(STORAGE_KEY, state),
        Err(SessionSaveError::WriteFailed)
    ) {
        return;
    }
    let mut trimmed = state.clone();
    // Storage quotas count UTF-16 code units.
    let mut by_size: Vec<(usize, i64)> = trimmed
        .cover_list_map
        .iter()
        .filter(|(_, sm)| !sm.covers.is_empty())
        .map(|(&id, sm)| {
            let json = serde_json::to_string(&sm.covers).unwrap_or_default();
            (json.encode_utf16().count(), id)
        })
        .collect();
    by_size.sort_unstable();
    while let Some((_, id)) = by_size.pop() {
        if let Some(sm) = trimmed.cover_list_map.get_mut(&id) {
            sm.covers.clear();
        }
        trimmed.unfinished.insert(id);
        if save_session_json(STORAGE_KEY, &trimmed).is_ok() {
            break;
        }
    }
}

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
    /// Who searched. The results show their favorites, so they are not kept
    /// for anyone else.
    user_id: Option<i64>,
    /// The submitted search, which the results are for.
    keyword: String,
    is_search: bool,
    cover_list_map: BTreeMap<i64, SourceManga>,
    /// Sources not searched yet, resumed when the page is opened again.
    unfinished: BTreeSet<i64>,
    /// Sources whose search failed, which their Retry searches again.
    failed: BTreeSet<i64>,
}

impl SearchState {
    fn new() -> Self {
        Self {
            user_id: account::user_id(),
            ..Default::default()
        }
    }

    fn load() -> Self {
        load_session_json::<Self>(STORAGE_KEY)
            .filter(|state| account::is_current(state.user_id))
            .unwrap_or_else(Self::new)
    }
}

/// Forgets the saved search and invalidates any pending teardown save.
pub fn clear_saved() {
    SAVE_EPOCH.with(|e| e.set(e.get().wrapping_add(1)));
    if let Some(storage) = session_storage() {
        let _ = storage.delete(STORAGE_KEY);
    }
}

fn render_search_strip(el: &WebElement, covers: &[Cover]) {
    if covers.is_empty() {
        el.set_inner_html("");
        return;
    }
    let mut packed = String::with_capacity(covers.len() * 64);
    for (i, c) in covers.iter().enumerate() {
        if i > 0 {
            packed.push('\0');
        }
        fast_dom::push_packed(&mut packed, &c.href());
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &c.cover_url);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &c.title);
    }
    fast_dom::search_set_covers(el, &packed, covers.len() as u32);
}

#[component]
pub fn CatalogueList() -> Element {
    use_hook(|| {
        let storage = local_storage();
        storage.delete(catalogue::STORAGE_KEY).unwrap_throw();
        storage.delete(STORAGE_KEY).unwrap_throw();
    });
    // Plain CopyValue holds all source results; each source row has its own
    // version signal so finishing one source only updates that single row.
    let mut state = use_hook(|| {
        let mut st = SearchState::load();
        for source in st.cover_list_map.values_mut() {
            Cover::dedup(&mut source.covers);
        }
        CopyValue::new(st)
    });
    let mut is_search = use_signal(|| state.peek().is_search);
    let mut source_rows = use_signal(|| {
        state
            .peek()
            .cover_list_map
            .iter()
            .map(|(&id, m)| (id, m.name.clone()))
            .collect::<Vec<_>>()
    });
    let mut row_signals = use_hook(|| CopyValue::new(BTreeMap::<i64, Signal<u64>>::new()));
    let mut strip_els =
        use_hook(|| CopyValue::new(BTreeMap::<i64, (Option<WebElement>, Option<WebElement>)>::new()));
    let mut draft = use_signal(|| state.peek().keyword.clone());
    let mut dirty_save = use_hook(|| CopyValue::new(None::<u64>));
    use_window_listener("pagehide", move |_| {
        if dirty_save.take() == Some(current_save_epoch()) {
            save_search_state(&state.peek());
        }
    });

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
    let loaded = move || {
        *sources.state().read() == UseResourceState::Ready
            && matches!(*sources.read(), Some(Some(_)))
    };
    let failed = move || *sources.state().read() == UseResourceState::Ready && !loaded();

    let mut bump_source = move |source_id: i64| {
        if let Some(&mut mut sig) = row_signals.write().get_mut(&source_id) {
            sig += 1;
        }
    };

    let mut retries = use_hook(|| CopyValue::new(None::<mpsc::UnboundedSender<()>>));
    let mut search = use_action(move |keyword: Option<String>| async move {
        let sources = sources.peek().clone().flatten().unwrap_or_default();
        let keyword = if let Some(keyword) = keyword {
            let prev_failed: Vec<i64>;
            {
                let mut st = state.write();
                prev_failed = st.failed.iter().copied().collect();
                st.keyword = keyword.clone();
                st.cover_list_map = sources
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
                st.unfinished = sources.iter().map(|s| s.id).collect();
                st.failed.clear();
            }
            let next_rows: Vec<(i64, String)> =
                sources.iter().map(|s| (s.id, s.name.clone())).collect();
            source_rows.set(next_rows);
            // Clear existing strips and restore spinners without re-rendering every row.
            for (strip, spin) in strip_els.peek().values() {
                if let Some(strip) = strip {
                    strip.set_inner_html("");
                }
                if let Some(h) = spin.as_ref().and_then(|s| s.dyn_ref::<web_sys::HtmlElement>()) {
                    let _ = h.style().set_property("display", "");
                }
            }
            // Re-render any row that was previously failed (to clear its Retry
            // banner and resync spinner state) or does not yet have both DOM handles.
            for &id in sources.iter().map(|s| &s.id) {
                let has_both = strip_els
                    .peek()
                    .get(&id)
                    .is_some_and(|(s, sp)| s.is_some() && sp.is_some());
                if !has_both || prev_failed.contains(&id) {
                    bump_source(id);
                }
            }
            // Persist immediately so a reload during an active search can resume.
            save_search_state(&state.peek());
            keyword
        } else {
            state.peek().keyword.clone()
        };
        dirty_save.set(Some(current_save_epoch()));
        let mut last_checkpoint_ms = monotonic_now_ms();
        let (retry_sender, mut retried) = mpsc::unbounded();
        retries.set(Some(retry_sender));
        let mut searches = FuturesUnordered::new();
        let mut in_flight = BTreeSet::new();
        loop {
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
            let mut needs_rerender = false;
            {
                let mut st = state.write();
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
                        // Render directly into the already-mounted strip container
                        // and hide the spinner without a Dioxus VDOM rerender.
                        if let Some((Some(strip), Some(spin))) = strip_els.peek().get(&source.id) {
                            render_search_strip(strip, &covers);
                            if let Some(h) = spin.dyn_ref::<web_sys::HtmlElement>() {
                                let _ = h.style().set_property("display", "none");
                            }
                        } else {
                            needs_rerender = true;
                        }
                        st.cover_list_map.insert(
                            source.id,
                            SourceManga {
                                name: source.name,
                                covers,
                            },
                        );
                    }
                    Err(e) => {
                        error!("Fetch manga from source failed: {e}");
                        st.failed.insert(source.id);
                        // Explicitly hide the mounted spinner in case Dioxus skips
                        // a redundant style write after imperative DOM updates.
                        if let Some((_, Some(spin))) = strip_els.peek().get(&source.id)
                            && let Some(h) = spin.dyn_ref::<web_sys::HtmlElement>()
                        {
                            let _ = h.style().set_property("display", "none");
                        }
                        needs_rerender = true;
                    }
                }
                st.unfinished.remove(&source.id);
            }
            let epoch = current_save_epoch();
            let now = monotonic_now_ms();
            if now - last_checkpoint_ms >= CHECKPOINT_INTERVAL_MS {
                save_search_state(&state.peek());
                dirty_save.set(None);
                last_checkpoint_ms = now;
            } else {
                dirty_save.set(Some(epoch));
            }
            if needs_rerender {
                bump_source(source.id);
            }
        }
        if dirty_save.take() == Some(current_save_epoch()) {
            save_search_state(&state.peek());
        }
        dioxus::Ok(())
    });

    let mut queued = use_signal(|| None::<String>);
    let mut resume = use_hook(|| {
        let st = state.peek();
        CopyValue::new(st.is_search && !st.unfinished.is_empty())
    });
    use_effect(move || {
        if !loaded() {
            return;
        }
        if !state.peek().cover_list_map.is_empty() {
            let installed: BTreeSet<i64> = sources
                .peek()
                .iter()
                .flatten()
                .flatten()
                .map(|s| s.id)
                .collect();
            let changed = {
                let mut st = state.write();
                let before = st.cover_list_map.len();
                st.unfinished.retain(|id| installed.contains(id));
                st.failed.retain(|id| installed.contains(id));
                st.cover_list_map.retain(|id, _| installed.contains(id));
                st.cover_list_map.len() != before
            };
            if changed {
                source_rows.set(
                    state
                        .peek()
                        .cover_list_map
                        .iter()
                        .map(|(&id, m)| (id, m.name.clone()))
                        .collect(),
                );
            }
            save_search_state(&state.peek());
        }
        if let Some(keyword) = queued() {
            queued.set(None);
            resume.set(false);
            search.call(Some(keyword));
        } else if resume.take() {
            search.call(None);
        }
    });

    use_drop(move || {
        if dirty_save.take() == Some(current_save_epoch()) {
            save_search_state(&state.peek());
        }
        row_signals.write().clear();
        strip_els.write().clear();
    });

    let installed_ids: BTreeSet<i64> = if loaded() {
        sources
            .read()
            .iter()
            .flatten()
            .flatten()
            .map(|s| s.id)
            .collect()
    } else {
        BTreeSet::new()
    };

    rsx! {
        div { class: "main",
            div { class: if is_tauri() { "topbar tauri" } else { "topbar" },
                if is_search() {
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
                            dirty_save.set(None);
                            state.set(SearchState::new());
                            is_search.set(false);
                            source_rows.set(Vec::new());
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
                        onclick: move |_| {
                            state.write().is_search = true;
                            is_search.set(true);
                        },
                        icons::Outline { d: icons::SEARCH }
                    }
                }
            }
            div { class: "topbar-spacing" }
            if is_search() {
                div { class: "content", style: "margin: 0.5rem",
                    if failed()
                        && (queued.read().is_some() || !state.peek().cover_list_map.is_empty())
                    {
                        RetrySources { sources }
                    } else if queued.read().is_some() {
                        Spinner {}
                    }
                    for (source_id, name) in source_rows.read().iter() {
                        SourceResults {
                            key: "{source_id}",
                            source_id: *source_id,
                            name: name.clone(),
                            state,
                            row_signals,
                            strip_els,
                            installed: installed_ids.contains(source_id),
                            search_pending: search.pending() || (*resume.peek() && !failed()),
                            on_retry: move |source_id| {
                                {
                                    let mut st = state.write();
                                    st.failed.remove(&source_id);
                                    st.unfinished.insert(source_id);
                                }
                                save_search_state(&state.peek());
                                bump_source(source_id);
                                if !search.pending() {
                                    search.call(None);
                                } else if let Some(retries) = &*retries.peek() {
                                    let _ = retries.unbounded_send(());
                                }
                            },
                            on_more: move |source_id| {
                                let st = state.peek();
                                dirty_save.set(None);
                                save_search_state(&st);
                                navigator().push(Route::catalogue(source_id, Some(st.keyword.clone())));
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
    state: CopyValue<SearchState>,
    mut row_signals: CopyValue<BTreeMap<i64, Signal<u64>>>,
    mut strip_els: CopyValue<BTreeMap<i64, (Option<WebElement>, Option<WebElement>)>>,
    installed: bool,
    search_pending: bool,
    on_more: EventHandler<i64>,
    on_retry: EventHandler<i64>,
) -> Element {
    let ver = use_signal(|| 0u64);
    let mut strip_el = use_hook(|| CopyValue::new(None::<WebElement>));
    use_hook(move || {
        row_signals.write().insert(source_id, ver);
    });
    use_effect(move || {
        if ver() == 0 {
            return;
        }
        if let Some(el) = strip_el.peek().clone() {
            if let Some(sm) = state.peek().cover_list_map.get(&source_id) {
                render_search_strip(&el, &sm.covers);
            } else {
                el.set_inner_html("");
            }
        }
    });
    use_drop(move || {
        let _ = row_signals.try_write().map(|mut m| m.remove(&source_id));
        let _ = strip_els.try_write().map(|mut m| m.remove(&source_id));
    });

    let _v = ver();
    let (is_loading, is_failed) = {
        let st = state.peek();
        let covers_empty = st
            .cover_list_map
            .get(&source_id)
            .is_none_or(|m| m.covers.is_empty());
        let loading = st.unfinished.contains(&source_id) && search_pending;
        let failed = st.failed.contains(&source_id);
        (loading && covers_empty, failed)
    };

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
                div {
                    style: if is_loading { "" } else { "display: none;" },
                    onmounted: move |e| {
                        if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                            strip_els.write().entry(source_id).or_default().1 = Some(el);
                        }
                    },
                    Spinner {}
                }
                if is_failed {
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
                div {
                    style: "display: contents;",
                    onmounted: move |e| {
                        if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                            if let Some(sm) = state.peek().cover_list_map.get(&source_id)
                                && !sm.covers.is_empty()
                            {
                                render_search_strip(&el, &sm.covers);
                            }
                            strip_el.set(Some(el.clone()));
                            strip_els.write().entry(source_id).or_default().0 = Some(el);
                        }
                    },
                    onclick: move |e| fast_dom::handle_delegated_link_click(&e),
                }
            }
        }
    }
}
