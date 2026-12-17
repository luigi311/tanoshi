use std::cmp::Ordering;
use std::fmt::Write as _;
use std::rc::Rc;

use chrono::NaiveDateTime;
use dioxus::core::{Runtime, Task, current_scope_id};
use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen::JsCast;
use web_sys::{Element as WebElement, Event as WebEvent};

use crate::app::AppState;
use crate::common::{
    ChapterSettings, ChapterSettingsSheet, ChapterSort, Filter, Order, SelectCategoryModal,
    SelectTrackMangaModal, Sort, Spinner, icons, snackbar,
};
use crate::fast_dom;
use crate::query;
use crate::route::{Route, SourcePath};
use crate::utils::{
    EventListenerGuard, cover_image_url, detach_report, format_number_title, go_back, is_pending,
    parse_date, report,
};

#[derive(Debug, Clone, Copy, PartialEq)]
struct ReadProgress {
    at: NaiveDateTime,
    last_page: i64,
    is_complete: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Chapter {
    id: i64,
    title: String,
    number: f64,
    scanlator: String,
    uploaded: NaiveDateTime,
    read_progress: Option<ReadProgress>,
    downloaded: bool,
    /// The source no longer lists this chapter.
    removed: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct MangaDetail {
    id: i64,
    source_id: i64,
    source_name: String,
    title: String,
    author: Vec<String>,
    genre: Vec<String>,
    cover_url: String,
    description: Option<String>,
    link: String,
    status: Option<String>,
    is_favorite: bool,
    next_chapter: Option<(i64, i64)>,
    is_tracker_available: bool,
    num_tracked: usize,
    chapters: Vec<Chapter>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SelectState {
    None,
    Category,
    Tracker,
}

#[derive(Debug, Clone, PartialEq)]
enum MangaKey {
    Id(i64),
    SourcePath(i64, String),
}

#[component]
pub fn Manga(manga_id: i64) -> Element {
    rsx! { MangaPage { key: "{manga_id}", lookup: MangaKey::Id(manga_id) } }
}

#[component]
pub fn MangaBySourcePath(source_id: i64, path: SourcePath) -> Element {
    rsx! {
        MangaPage {
            key: "{source_id}-{path}",
            lookup: MangaKey::SourcePath(source_id, path.0.clone()),
        }
    }
}

fn read_progress(at: &str, last_page: i64, is_complete: bool) -> Option<ReadProgress> {
    Some(ReadProgress {
        at: parse_date(at)?,
        last_page,
        is_complete,
    })
}

macro_rules! detail {
    ($id:expr, $source_id:expr, $result:ident) => {
        MangaDetail {
            id: $id,
            source_id: $source_id,
            source_name: $result.source.name,
            title: $result.title,
            author: $result.author,
            genre: $result.genre,
            cover_url: cover_image_url(&$result.cover_url, $source_id),
            description: $result.description,
            link: $result.link,
            status: $result.status,
            is_favorite: $result.is_favorite,
            next_chapter: $result.next_chapter.map(|chapter| {
                let page = chapter.read_progress.map(|p| p.last_page).unwrap_or(0);
                (chapter.id, page)
            }),
            is_tracker_available: !$result.trackers.is_empty(),
            num_tracked: $result
                .trackers
                .iter()
                .filter(|t| t.tracker_manga_id.is_some())
                .count(),
            chapters: $result
                .chapters
                .into_iter()
                .map(|chapter| Chapter {
                    id: chapter.id,
                    title: chapter.title,
                    number: chapter.number,
                    scanlator: chapter.scanlator,
                    uploaded: parse_date(&chapter.uploaded).unwrap_or_default(),
                    read_progress: chapter
                        .read_progress
                        .and_then(|p| read_progress(&p.at, p.last_page, p.is_complete)),
                    downloaded: chapter.downloaded_path.is_some(),
                    removed: chapter.is_removed,
                })
                .collect(),
        }
    };
}

/// Returns what the server already has if a refresh fails.
async fn fetch_detail(lookup: &MangaKey, is_refresh: bool) -> Option<MangaDetail> {
    let result = match lookup {
        MangaKey::Id(id) => {
            let refresh = async {
                query::refresh_chapters(Some(*id), true).await?;
                query::fetch_manga_detail(*id, true).await
            };
            let refreshed = if is_refresh {
                report(refresh.await, "failed to refresh")
            } else {
                None
            };
            match refreshed {
                Some(result) => Ok(result),
                None => query::fetch_manga_detail(*id, false).await,
            }
            .map(|result| detail!(*id, result.source.id, result))
        }
        MangaKey::SourcePath(source_id, path) => {
            query::fetch_manga_by_source_path(*source_id, path.clone())
                .await
                .map(|result| detail!(result.id, *source_id, result))
        }
    };
    report(result, "")
}

fn compare(sort: ChapterSort, a: &Chapter, b: &Chapter) -> Ordering {
    let ordering = match sort.by {
        Sort::Number => a.number.partial_cmp(&b.number).unwrap_or(Ordering::Equal),
        Sort::ReadAt => {
            let read_at = |c: &Chapter| c.read_progress.map(|p| p.at).unwrap_or_default();
            read_at(a).cmp(&read_at(b))
        }
    };
    match sort.order {
        Order::Asc => ordering,
        Order::Desc => ordering.reverse(),
    }
}

fn is_visible(filter: Filter, chapter: &Chapter) -> bool {
    let complete = chapter.read_progress.map(|p| p.is_complete);
    match filter {
        Filter::None => true,
        Filter::Read => complete.unwrap_or(false),
        Filter::Unread => !complete.unwrap_or(false),
    }
}

fn sorted_order(chapters: &[Chapter], sort: ChapterSort) -> Vec<u32> {
    let mut order: Vec<u32> = (0..chapters.len() as u32).collect();
    order.sort_by(|&ia, &ib| compare(sort, &chapters[ia as usize], &chapters[ib as usize]));
    order
}

fn filter_list_class(filter: Filter) -> &'static str {
    match filter {
        Filter::None => "list",
        Filter::Read => "list filter-read",
        Filter::Unread => "list filter-unread",
    }
}

fn pack_chapters(chapters: &[Chapter]) -> (String, Vec<i32>, Vec<u8>) {
    let mut packed = String::with_capacity(chapters.len() * 48);
    let mut pages = Vec::with_capacity(chapters.len());
    let mut flags = Vec::with_capacity(chapters.len());
    for (i, c) in chapters.iter().enumerate() {
        if i > 0 {
            packed.push('\0');
        }
        fast_dom::push_packed(&mut packed, &format_number_title(c.number, &c.title));
        packed.push('\0');
        let _ = write!(&mut packed, "{}", c.uploaded.date());
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &c.scanlator);
        let page = c
            .read_progress
            .filter(|p| p.last_page >= 0)
            .map(|p| p.last_page as i32)
            .unwrap_or(-1);
        pages.push(page);
        let mut f = 0u8;
        match c.read_progress.map(|p| p.is_complete) {
            Some(true) => f |= 1,
            Some(false) => f |= 2,
            None => {}
        }
        if c.downloaded {
            f |= 4;
        }
        if c.removed {
            f |= 8;
        }
        flags.push(f);
    }
    (packed, pages, flags)
}

#[derive(Clone, Copy)]
enum EditAction {
    MarkAsRead,
    MarkAsUnread,
    Download,
    RemoveDownload,
}

#[derive(Default)]
struct ChapterDom {
    nodes: Option<js_sys::Array>,
    ids: Vec<i64>,
    applied_detail_gen: u64,
    applied_sort: Option<ChapterSort>,
    applied_filter: Option<Filter>,
    applied_editing: bool,
}

struct ChapterListListeners {
    _guards: Vec<EventListenerGuard>,
}

impl ChapterListListeners {
    fn attach(
        target: WebElement,
        on_press: impl FnMut() + 'static,
        mut on_release: impl FnMut(usize) + 'static,
        mut on_touch_start: impl FnMut() + 'static,
        mut on_touch_move: impl FnMut() + 'static,
        mut on_touch_end: impl FnMut(usize) + 'static,
    ) -> Self {
        let et: web_sys::EventTarget = target.into();
        let mut on_press = on_press;
        Self {
            _guards: vec![
            EventListenerGuard::new(
                et.clone(),
                "mousedown",
                false,
                false,
                Box::new(move |e: WebEvent| {
                    if let Some(t) = e.target()
                        && fast_dom::closest_idx(t.as_ref(), "li") >= 0
                    {
                        e.prevent_default();
                        on_press();
                    }
                }),
            ),
            EventListenerGuard::new(
                et.clone(),
                "mouseup",
                false,
                false,
                Box::new(move |e: WebEvent| {
                    if let Some(t) = e.target() {
                        let idx = fast_dom::closest_idx(t.as_ref(), "li");
                        if idx >= 0 {
                            e.prevent_default();
                            on_release(idx as usize);
                        }
                    }
                }),
            ),
            EventListenerGuard::new(
                et.clone(),
                "touchstart",
                false,
                false,
                Box::new(move |e: WebEvent| {
                    if let Some(t) = e.target()
                        && fast_dom::closest_idx(t.as_ref(), "li") >= 0
                    {
                        on_touch_start();
                    }
                }),
            ),
            EventListenerGuard::new(
                et.clone(),
                "touchend",
                false,
                false,
                Box::new(move |e: WebEvent| {
                    if let Some(t) = e.target() {
                        let idx = fast_dom::closest_idx(t.as_ref(), "li");
                        if idx >= 0 {
                            e.prevent_default();
                            on_touch_end(idx as usize);
                        }
                    }
                }),
            ),
            EventListenerGuard::new(
                et,
                "touchmove",
                false,
                true,
                Box::new(move |_e: WebEvent| on_touch_move()),
            ),
        ],
        }
    }
}

#[component]
fn MangaPage(lookup: MangaKey) -> Element {
    let app = use_context::<AppState>();
    let scope = use_hook(current_scope_id);
    let mut chapter_settings = use_signal(ChapterSettings::default);
    let mut show_settings = use_signal(|| false);
    let mut is_edit = use_signal(|| false);
    // Bitvec indexed by chapter position: O(1) toggle, zero per-item tree allocs.
    let mut selected = use_hook(|| CopyValue::new(Vec::<bool>::new()));
    let mut selected_count = use_signal(|| 0usize);
    let mut select_state = use_signal(|| SelectState::None);
    let mut long_press = use_hook(|| CopyValue::new(None::<Task>));
    let mut touch_moved = use_hook(|| CopyValue::new(false));
    let mut ul_el = use_signal(|| None::<WebElement>);
    let mut dom = use_hook(|| CopyValue::new(ChapterDom::default()));
    let mut listeners = use_hook(|| CopyValue::new(None::<ChapterListListeners>));
    let mut detail_gen = use_hook(|| CopyValue::new(0u64));

    let lookup = use_hook(|| CopyValue::new(lookup.clone()));
    let mut refresh_next = use_hook(|| CopyValue::new(false));
    let mut resolved_id = use_hook(|| CopyValue::new(None::<i64>));
    let mut last_detail = use_hook(|| CopyValue::new(None::<Rc<MangaDetail>>));
    let mut detail = use_resource(move || {
        let refresh = refresh_next.replace(false);
        let lookup = match *resolved_id.peek() {
            Some(id) => MangaKey::Id(id),
            None => lookup.cloned(),
        };
        async move {
            let result = fetch_detail(&lookup, refresh).await.map(Rc::new);
            if let Some(result) = &result {
                last_detail.set(Some(result.clone()));
                resolved_id.set(Some(result.id));
                chapter_settings.set(ChapterSettings::load(result.id));
                let next = *detail_gen.peek() + 1;
                detail_gen.set(next);
            }
            // A failed request doesn't take away what the page already shows.
            result.or_else(|| last_detail.cloned())
        }
    });
    let manga_id = use_memo(move || match (&*detail.read(), lookup.cloned()) {
        (Some(Some(detail)), _) => detail.id,
        (_, MangaKey::Id(id)) => id,
        (_, MangaKey::SourcePath(..)) => resolved_id.peek().unwrap_or(0),
    });

    // Build, update in place, or reorder the chapter list DOM when `detail` or
    // `sort` changes. Filter toggles are CSS-only on `<ul>`.
    use_effect(move || {
        let settings = *chapter_settings.read();
        let (sort, filter) = (settings.sort, settings.filter);
        let Some(ul) = ul_el.read().clone() else {
            return;
        };
        let detail_guard = detail.read();
        let Some(d) = detail_guard.as_ref().and_then(Option::as_ref) else {
            if detail_guard.is_some() {
                ul.set_inner_html("");
                dom.set(ChapterDom::default());
                selected.set(Vec::new());
                selected_count.set(0);
            }
            return;
        };
        let cur_gen = *detail_gen.peek();
        let chapters = &d.chapters;
        let editing = *is_edit.peek();
        let mut cd = dom.write();
        if cd.applied_filter != Some(filter) {
            ul.set_class_name(filter_list_class(filter));
            cd.applied_filter = Some(filter);
        }
        let same_ids = cd.nodes.is_some()
            && cd.ids.len() == chapters.len()
            && cd.ids.iter().zip(chapters.iter()).all(|(a, b)| *a == b.id);
        if same_ids {
            let sort_changed = cd.applied_sort != Some(sort);
            let data_changed = cd.applied_detail_gen != cur_gen;
            if !sort_changed && !data_changed {
                return;
            }
            let nodes = cd.nodes.as_ref().unwrap().clone();
            if data_changed {
                let (packed, pages, flags) = pack_chapters(chapters);
                fast_dom::chapters_update(&nodes, &packed, &pages, &flags);
                cd.applied_detail_gen = cur_gen;
            }
            if sort_changed || (data_changed && sort.by == Sort::ReadAt) {
                let order = sorted_order(chapters, sort);
                fast_dom::covers_replace(&ul, &nodes, &order);
                cd.applied_sort = Some(sort);
            }
        } else {
            let order = sorted_order(chapters, sort);
            let (packed, pages, flags) = pack_chapters(chapters);
            let nodes = fast_dom::chapters_build(&ul, &packed, &pages, &flags, &order, editing);
            cd.ids = chapters.iter().map(|c| c.id).collect();
            cd.nodes = Some(nodes);
            cd.applied_detail_gen = cur_gen;
            cd.applied_sort = Some(sort);
            cd.applied_editing = editing;
            selected.set(vec![false; chapters.len()]);
            selected_count.set(0);
        }
    });

    use_effect(move || {
        let editing = is_edit();
        let mut cd = dom.write();
        if cd.applied_editing != editing
            && let Some(nodes) = &cd.nodes
        {
            fast_dom::chapters_edit_op(nodes, u8::from(editing), 0, &[]);
            cd.applied_editing = editing;
        }
    });

    use_drop(move || {
        listeners.set(None);
        if let Some(task) = long_press.take() {
            task.cancel();
        }
        dom.set(ChapterDom::default());
    });

    let mut hide_write_spinner = use_signal(|| false);
    let mut edit = use_action(move |action: EditAction| {
        hide_write_spinner.set(false);
        let (submitted_mask, mut ids, skipped) = {
            let mask = selected.peek().clone();
            let mut ids = Vec::new();
            let mut skipped = 0;
            if let Some(Some(d)) = &*detail.peek() {
                for (_, chapter) in d
                    .chapters
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| mask.get(i).copied().unwrap_or(false))
                {
                    // The source no longer has these, so there is nothing to fetch.
                    if matches!(action, EditAction::Download) && chapter.removed {
                        skipped += 1;
                    } else {
                        ids.push(chapter.id);
                    }
                }
            }
            (mask, ids, skipped)
        };
        async move {
            let write = async move {
                match action {
                    EditAction::MarkAsRead => query::mark_chapter_as_read(&ids).await,
                    EditAction::MarkAsUnread => query::mark_chapter_as_unread(&ids).await,
                    EditAction::Download => {
                        ids.sort_by(|a, b| b.cmp(a));
                        if !ids.is_empty() {
                            query::download_chapters(&ids).await?;
                        }
                        if skipped > 0 {
                            snackbar::show(format!(
                                "{skipped} no longer available from the source and can't be downloaded"
                            ));
                        }
                        Ok(())
                    }
                    EditAction::RemoveDownload => query::remove_downloaded_chapters(&ids).await,
                }
            };
            detach_report(write, "").await;
            if *selected.peek() == submitted_mask {
                is_edit.set(false);
                selected.write().fill(false);
                selected_count.set(0);
            }
            detail.restart();
            dioxus::Ok(())
        }
    });

    let mut set_favorite = use_action(move |category_ids: Option<Vec<i64>>| {
        hide_write_spinner.set(false);
        async move {
            let id = *manga_id.peek();
            if id != 0 {
                let write = async move {
                    match category_ids {
                        Some(ids) => query::add_to_library(id, ids).await,
                        None => query::delete_from_library(id).await,
                    }
                };
                if detach_report(write, "").await.is_some() {
                    detail.restart();
                }
            }
            dioxus::Ok(())
        }
    });

    let mut cancel_press = move || {
        if let Some(task) = long_press.take() {
            task.cancel();
        }
    };
    let mut press = move || {
        cancel_press();
        if !*is_edit.peek() {
            let task = Runtime::current().spawn(scope, async move {
                TimeoutFuture::new(1_000).await;
                long_press.set(None);
                is_edit.set(true);
            });
            long_press.set(Some(task));
        }
    };
    let nav = navigator();
    let mut release_idx = move |idx: usize| {
        if *is_edit.peek() {
            let (now_checked, delta) = {
                let mut mask = selected.write();
                if idx >= mask.len() {
                    return;
                }
                let next = !mask[idx];
                mask[idx] = next;
                (next, if next { 1isize } else { -1isize })
            };
            if let Some(nodes) = &dom.peek().nodes {
                fast_dom::chapters_edit_op(nodes, 2, idx as u32, &[u32::from(now_checked)]);
            }
            let next_count = (*selected_count.peek() as isize + delta).max(0) as usize;
            selected_count.set(next_count);
        } else if let Some(task) = long_press.take() {
            task.cancel();
            let detail_guard = detail.peek();
            if let Some(Some(d)) = &*detail_guard
                && let Some(chapter) = d.chapters.get(idx)
            {
                if chapter.removed && !chapter.downloaded {
                    snackbar::show(
                        "This chapter is no longer available from the source and was not downloaded"
                            .to_string(),
                    );
                    return;
                }
                let page = chapter.read_progress.map(|p| p.last_page).unwrap_or(0);
                let chapter_id = chapter.id;
                drop(detail_guard);
                nav.push(Route::chapter(chapter_id, page));
            }
        }
    };

    let detail_guard = detail.read();
    let detail_ref = detail_guard.as_ref().and_then(Option::as_ref);
    let title = detail_ref
        .as_ref()
        .map(|d| d.title.clone())
        .unwrap_or_default();
    let is_favorite = detail_ref.as_ref().is_some_and(|d| d.is_favorite);
    let action_style = "display: flex; padding: 0.5rem; margin-left: 0.5rem; margin-top: 0.5rem; margin-bottom: 0.5rem; align-items: center;";
    let favorite_style = format!(
        "{action_style} background-color: var(--primary-color) !important; color: white !important;"
    );

    rsx! {
        div { style: "display: flex; flex-direction: column;",
            MangaTopBar {
                title: title.clone(),
                link: detail_ref.as_ref().map(|d| d.link.clone()).unwrap_or_default(),
                is_edit,
                selected_count,
                on_refresh: move |_| {
                    if *manga_id.peek() != 0 {
                        refresh_next.set(true);
                        detail.restart();
                    }
                },
                on_toggle_all: move |_| {
                    let detail_guard = detail.peek();
                    let Some(Some(d)) = &*detail_guard else {
                        return;
                    };
                    let filter = chapter_settings.peek().filter;
                    if *selected_count.peek() == 0 {
                        let mut mask = selected.write();
                        if mask.len() != d.chapters.len() {
                            mask.resize(d.chapters.len(), false);
                        }
                        if filter == Filter::None {
                            mask.fill(true);
                            if let Some(nodes) = &dom.peek().nodes {
                                fast_dom::chapters_edit_op(nodes, 3, 1, &[]);
                            }
                            selected_count.set(mask.len());
                        } else {
                            let mut indices = Vec::new();
                            for (i, c) in d.chapters.iter().enumerate() {
                                let vis = is_visible(filter, c);
                                mask[i] = vis;
                                if vis {
                                    indices.push(i as u32);
                                }
                            }
                            if let Some(nodes) = &dom.peek().nodes {
                                fast_dom::chapters_edit_op(nodes, 4, 1, &indices);
                            }
                            selected_count.set(indices.len());
                        }
                    } else {
                        selected.write().fill(false);
                        if let Some(nodes) = &dom.peek().nodes {
                            fast_dom::chapters_edit_op(nodes, 3, 0, &[]);
                        }
                        selected_count.set(0);
                    }
                },
                on_select_previous: move |_| {
                    if *selected_count.peek() != 1 {
                        return;
                    }
                    let Some(sel_idx) = selected.peek().iter().position(|&b| b) else {
                        return;
                    };
                    let detail_guard = detail.peek();
                    let Some(Some(d)) = &*detail_guard else {
                        return;
                    };
                    let filter = chapter_settings.peek().filter;
                    let Some(number) = d.chapters.get(sel_idx).filter(|c| is_visible(filter, c)).map(|c| c.number) else {
                        return;
                    };
                    let mut mask = selected.write();
                    if mask.len() != d.chapters.len() {
                        mask.resize(d.chapters.len(), false);
                    }
                    let mut indices = Vec::new();
                    for (i, c) in d.chapters.iter().enumerate() {
                        let pick = is_visible(filter, c) && c.number <= number;
                        mask[i] = pick;
                        if pick {
                            indices.push(i as u32);
                        }
                    }
                    let count = indices.len();
                    if let Some(nodes) = &dom.peek().nodes {
                        fast_dom::chapters_edit_op(nodes, 3, 0, &[]);
                        fast_dom::chapters_edit_op(nodes, 4, 1, &indices);
                    }
                    selected_count.set(count);
                },
                on_cancel_edit: move |_| {
                    is_edit.set(false);
                    selected.write().fill(false);
                    selected_count.set(0);
                },
            }
            div { class: "topbar-spacing" }
            div { class: "content",
                div { class: "manga-detail",
                    div {
                        class: "manga-detail-header",
                        id: "detail",
                        style: "margin-top: 0.5rem; margin-left: 0.5rem;",
                        div { style: "display: flex",
                            div {
                                if let Some(detail) = detail_ref {
                                    img {
                                        style: "border-radius: 0.375rem; width: 8rem; height: auto;",
                                        src: "{detail.cover_url}",
                                    }
                                }
                            }
                            div { style: "display: flex; flex-direction: column;",
                                div { style: "margin-left: 0.5rem; margin-bottom: 0.5rem; font-size: larger; font-weight: bold;",
                                    "{title}"
                                }
                                div { style: "margin-left: 0.5rem; margin-bottom: 0.5rem;",
                                    for author in detail_ref.iter().flat_map(|d| d.author.iter()) {
                                        span { style: "margin-right: 0.5rem", "{author}" }
                                    }
                                }
                                {
                                    let status = detail_ref.as_ref().and_then(|d| d.status.clone());
                                    rsx! {
                                        div {
                                            style: "margin-left: 0.5rem; margin-bottom: 0.5rem;",
                                            class: if status.is_none() { "skeleton" },
                                            {status.clone().unwrap_or_default()}
                                        }
                                    }
                                }
                                {
                                    let source_name = detail_ref.as_ref().map(|d| d.source_name.clone()).unwrap_or_default();
                                    rsx! {
                                        div {
                                            style: "margin-left: 0.5rem; margin-top: 0.5rem;",
                                            class: if source_name.is_empty() { "skeleton" },
                                            "{source_name}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { style: "display: flex; width: 100%;",
                        if is_favorite {
                            button {
                                class: "action-button",
                                style: favorite_style,
                                onclick: move |_| {
                                    set_favorite.call(None);
                                },
                                icons::Solid { paths: icons::S_BOOKMARK, class: "icon-sm" }
                                span { style: "margin-left: 0.5rem", "In Library" }
                            }
                        } else {
                            button {
                                class: "action-button",
                                style: action_style,
                                onclick: move |_| select_state.set(SelectState::Category),
                                icons::Solid { paths: icons::S_BOOKMARK, class: "icon-sm" }
                                span { style: "margin-left: 0.5rem", "Add to Library" }
                            }
                        }
                        if let Some((chapter_id, page)) = detail_ref.as_ref().and_then(|d| d.next_chapter) {
                            button {
                                class: "action-button",
                                style: action_style,
                                onclick: move |_| {
                                    navigator().push(Route::chapter(chapter_id, page));
                                },
                                icons::Solid { paths: icons::S_BOOK_OPEN, class: "icon-sm" }
                                span { style: "margin-left: 0.5rem", "Read" }
                            }
                        }
                        if let Some(num_tracked) = detail_ref.as_ref().filter(|d| d.is_tracker_available).map(|d| d.num_tracked) {
                            button {
                                class: "action-button",
                                style: action_style,
                                onclick: move |_| select_state.set(SelectState::Tracker),
                                icons::Solid { paths: icons::S_PAPER_AIRPLANE, class: "icon-sm" }
                                span { style: "margin-left: 0.5rem",
                                    if num_tracked > 0 { "{num_tracked} Tracked" } else { "Track" }
                                }
                            }
                        }
                    }
                    div {
                        id: "description",
                        style: "display: flex; flex-direction: column; margin: 0.5rem;",
                        span { class: "header", "Description" }
                        match detail_ref.as_ref().and_then(|d| d.description.clone()) {
                            Some(description) => rsx! {
                                p { style: "white-space: pre-wrap", "{description}" }
                            },
                            None => rsx! {
                                div { class: "flex flex-col",
                                    for _ in 0..3 {
                                        div { class: "w-full h-6 mb-2 rounded bg-gray-200 dark:bg-gray-800" }
                                    }
                                }
                            },
                        }
                        div { style: "display: flex; flex-wrap: wrap;",
                            for genre in detail_ref.iter().flat_map(|d| d.genre.iter()) {
                                span { class: "chip", "{genre}" }
                            }
                        }
                    }
                    div { style: "height: 2.5rem" }
                }
                div {
                    class: "chapter-list",
                    id: "chapters",
                    oncontextmenu: move |e| e.prevent_default(),
                    div { style: "display: flex; justify-content: space-between;",
                        span { class: "header", style: "margin-left: 0.5rem", "Chapters" }
                        div {
                            button {
                                style: "margin: 0.25rem",
                                onclick: move |_| show_settings.toggle(),
                                icons::Outline { d: icons::FILTER }
                            }
                        }
                    }
                    ChapterListUl {
                        on_mount: move |el: WebElement| {
                            let l = ChapterListListeners::attach(
                                el.clone(),
                                move || press(),
                                move |idx| release_idx(idx),
                                move || {
                                    touch_moved.set(false);
                                    press();
                                },
                                move || {
                                    touch_moved.set(true);
                                    cancel_press();
                                },
                                move |idx| {
                                    if !touch_moved.replace(false) {
                                        release_idx(idx);
                                    }
                                },
                            );
                            listeners.set(Some(l));
                            ul_el.set(Some(el));
                        },
                    }
                    div { style: "height: env(safe-area-inset-bottom)" }
                }
                if is_edit() {
                    div { class: "edit-action-spacing" }
                }
                ChapterSettingsSheet {
                    settings: chapter_settings,
                    show: show_settings,
                    manga_id,
                    on_change: move |next: ChapterSettings| {
                        let Some(ul) = ul_el.peek().clone() else {
                            return;
                        };
                        let mut cd = dom.write();
                        if cd.applied_filter != Some(next.filter) {
                            ul.set_class_name(filter_list_class(next.filter));
                            cd.applied_filter = Some(next.filter);
                        }
                        if cd.applied_sort != Some(next.sort)
                            && let Some(nodes) = cd.nodes.clone()
                            && let Some(Some(d)) = &*detail.peek()
                        {
                            let order = sorted_order(&d.chapters, next.sort);
                            fast_dom::covers_replace(&ul, &nodes, &order);
                            cd.applied_sort = Some(next.sort);
                        }
                    },
                }
                match select_state() {
                    SelectState::Tracker => rsx! {
                        SelectTrackMangaModal {
                            manga_id: manga_id(),
                            title: title.clone(),
                            on_tracked: move |_| detail.restart(),
                            on_close: move |_| {
                                select_state.set(SelectState::None);
                                detail.restart();
                            },
                        }
                    },
                    SelectState::Category => rsx! {
                        SelectCategoryModal {
                            on_select: move |ids| {
                                select_state.set(SelectState::None);
                                set_favorite.call(Some(ids));
                            },
                            on_close: move |_| select_state.set(SelectState::None),
                        }
                    },
                    SelectState::None => rsx! {},
                }
                if is_edit() {
                    div { class: "edit-action",
                        button {
                            id: "mark-as-read",
                            style: "margin: auto",
                            onclick: move |_| {
                                edit.call(EditAction::MarkAsRead);
                            },
                            icons::Solid { paths: icons::S_EYE, class: "icon-sm" }
                        }
                        button {
                            id: "mark-as-unread",
                            style: "margin: auto",
                            onclick: move |_| {
                                edit.call(EditAction::MarkAsUnread);
                            },
                            icons::Solid { paths: icons::S_EYE_OFF, class: "icon-sm" }
                        }
                        button {
                            id: "download",
                            style: "margin: auto",
                            onclick: move |_| {
                                edit.call(EditAction::Download);
                            },
                            icons::Solid { paths: icons::S_CLOUD_DOWNLOAD, class: "icon-sm" }
                        }
                        // Other users share the downloads, so only admins delete them.
                        if app.server_status().is_some_and(|status| status.is_admin) {
                            button {
                                id: "remove-download",
                                style: "margin: auto",
                                onclick: move |_| {
                                    edit.call(EditAction::RemoveDownload);
                                },
                                icons::Solid { paths: icons::S_TRASH, class: "icon-sm" }
                            }
                        }
                    }
                }
            }
            if (edit.pending() || set_favorite.pending()) && !hide_write_spinner() {
                Spinner {
                    fullscreen: true,
                    on_cancel: move |_| hide_write_spinner.set(true),
                }
            } else if is_pending(&detail) {
                Spinner { fullscreen: true, on_cancel: move |_| detail.cancel() }
            }
        }
    }
}

#[component]
fn ChapterListUl(on_mount: EventHandler<WebElement>) -> Element {
    rsx! {
        ul {
            class: "list",
            onmounted: move |e| {
                if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                    on_mount.call(el);
                }
            },
        }
    }
}

#[component]
fn MangaTopBar(
    title: String,
    link: String,
    is_edit: Signal<bool>,
    selected_count: Signal<usize>,
    on_refresh: EventHandler,
    on_toggle_all: EventHandler,
    on_select_previous: EventHandler,
    on_cancel_edit: EventHandler,
) -> Element {
    if is_edit() {
        let count = selected_count();
        rsx! {
            div { class: "topbar",
                button {
                    style: "display: flex; align-items: center;",
                    onclick: move |_| on_toggle_all.call(()),
                    if count > 0 { "Deselect all" } else { "Select all" }
                }
                button {
                    style: "display: flex; align-items: center;",
                    onclick: move |_| on_select_previous.call(()),
                    if count == 1 { "Select previous" } else { " " }
                }
                div { style: "display: flex; align-items: center;",
                    span { "{count} Selected" }
                }
                button {
                    style: "display: flex; align-items: center;",
                    onclick: move |_| on_cancel_edit.call(()),
                    "Cancel"
                }
            }
        }
    } else {
        rsx! {
            div { class: "topbar",
                button {
                    style: "display: flex; align-items: center;",
                    onclick: move |_| go_back(),
                    icons::Outline { d: icons::CHEVRON_LEFT }
                }
                span { style: "overflow: hidden; text-overflow: ellipsis; white-space: nowrap; margin-left: 0.5rem; margin-right: 0.5rem;",
                    "{title}"
                }
                div { style: "min-width: 5.5rem",
                    button {
                        id: "refresh-btn",
                        style: "padding: 0.25rem",
                        onclick: move |_| on_refresh.call(()),
                        icons::Outline { d: icons::REFRESH }
                    }
                    a {
                        class: "button",
                        href: link,
                        target: "_blank",
                        style: "padding: 0.5rem",
                        icons::Solid { paths: icons::S_EXTERNAL_LINK }
                    }
                }
            }
        }
    }
}
