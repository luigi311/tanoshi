use std::cmp::Ordering;
use std::collections::BTreeSet;

use chrono::NaiveDateTime;
use dioxus::core::Task;
use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;

use crate::common::{
    ChapterSettings, ChapterSettingsSheet, ChapterSort, Filter, Order, SelectCategoryModal,
    SelectTrackMangaModal, Sort, Spinner, icons, snackbar,
};
use crate::query;
use crate::route::{Route, SourcePath};
use crate::utils::{
    detach_report, format_number_title, go_back, is_pending, parse_date, proxied_image_url, report,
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
    /// The chapter to continue from, and its last read page.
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

/// How a manga is looked up: by id, or by source and path for manga that
/// came from browsing and may not be in the database yet.
#[derive(Debug, Clone, PartialEq)]
enum MangaKey {
    Id(i64),
    SourcePath(i64, String),
}

/// `/manga/:manga_id`
#[component]
pub fn Manga(manga_id: i64) -> Element {
    rsx! { MangaPage { key: "{manga_id}", lookup: MangaKey::Id(manga_id) } }
}

/// `/manga/:source_id/:path`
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

/// Both lookups return the same fields under different generated types.
macro_rules! detail {
    ($id:expr, $source_id:expr, $result:ident) => {
        MangaDetail {
            id: $id,
            source_id: $source_id,
            source_name: $result.source.name,
            title: $result.title,
            author: $result.author,
            genre: $result.genre,
            cover_url: proxied_image_url(&$result.cover_url, $source_id),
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
                })
                .collect(),
        }
    };
}

async fn fetch_detail(lookup: &MangaKey, refresh: bool) -> Option<MangaDetail> {
    let result = match lookup {
        MangaKey::Id(id) => {
            if refresh && let Err(e) = query::refresh_chapters(Some(*id), true).await {
                snackbar::show(format!("failed to refresh chapter: {e}"));
            }
            query::fetch_manga_detail(*id, refresh)
                .await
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

#[derive(Clone, Copy)]
enum EditAction {
    MarkAsRead,
    MarkAsUnread,
    Download,
    RemoveDownload,
}

#[component]
fn MangaPage(lookup: MangaKey) -> Element {
    let mut chapter_settings = use_signal(ChapterSettings::default);
    let mut show_settings = use_signal(|| false);
    let mut is_edit = use_signal(|| false);
    let mut selected = use_signal(BTreeSet::<i64>::new);
    let mut select_state = use_signal(|| SelectState::None);
    // A pending long press; navigation happens on release if it's still
    // pending, and edit mode starts if it fires.
    let mut long_press = use_hook(|| CopyValue::new(None::<Task>));

    let lookup = use_hook(|| CopyValue::new(lookup.clone()));
    // Set by the refresh button: that fetch also asks the source for new
    // chapters.
    let mut refresh_next = use_hook(|| CopyValue::new(false));
    // The id a source path lookup resolved to, so later fetches go by id.
    let mut resolved_id = use_hook(|| CopyValue::new(None::<i64>));
    let mut detail = use_resource(move || {
        let refresh = refresh_next.replace(false);
        let lookup = match *resolved_id.peek() {
            Some(id) => MangaKey::Id(id),
            None => lookup.cloned(),
        };
        async move {
            let result = fetch_detail(&lookup, refresh).await;
            if let Some(result) = &result {
                resolved_id.set(Some(result.id));
                chapter_settings.set(ChapterSettings::load(result.id));
            }
            result
        }
    });
    // 0 until a manga looked up by source path is resolved.
    let manga_id = use_memo(move || match (&*detail.read(), lookup.cloned()) {
        (Some(Some(detail)), _) => detail.id,
        (_, MangaKey::Id(id)) => id,
        (_, MangaKey::SourcePath(..)) => resolved_id.peek().unwrap_or(0),
    });

    let chapters = use_memo(move || {
        let detail = detail.read();
        let Some(Some(detail)) = &*detail else {
            return Vec::new();
        };
        let settings = chapter_settings.read();
        let mut chapters: Vec<Chapter> = detail
            .chapters
            .iter()
            .filter(|c| is_visible(settings.filter, c))
            .cloned()
            .collect();
        chapters.sort_by(|a, b| compare(settings.sort, a, b));
        chapters
    });

    // Cancel on a write's spinner only hides it: the write is detached and
    // its follow-up still runs when it finishes.
    let mut hide_write_spinner = use_signal(|| false);
    let mut edit = use_action(move |action: EditAction| {
        hide_write_spinner.set(false);
        let submitted = selected.peek().clone();
        let mut ids: Vec<i64> = submitted.iter().copied().collect();
        async move {
            let write = async move {
                match action {
                    EditAction::MarkAsRead => query::mark_chapter_as_read(&ids).await,
                    EditAction::MarkAsUnread => query::mark_chapter_as_unread(&ids).await,
                    EditAction::Download => {
                        // Newest id first, so the oldest chapter downloads first.
                        ids.sort_by(|a, b| b.cmp(a));
                        query::download_chapters(&ids).await
                    }
                    EditAction::RemoveDownload => query::remove_downloaded_chapters(&ids).await,
                }
            };
            detach_report(write, "").await;
            // Leave a selection made since the write started alone.
            if *selected.peek() == submitted {
                is_edit.set(false);
                selected.write().clear();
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
        // A press that ended off the row never released, so its timer is
        // still pending.
        cancel_press();
        if !*is_edit.peek() {
            let task = spawn(async move {
                TimeoutFuture::new(1_000).await;
                long_press.set(None);
                is_edit.set(true);
            });
            long_press.set(Some(task));
        }
    };
    let mut release = move |chapter: &Chapter| {
        if *is_edit.peek() {
            let mut selected = selected.write();
            if !selected.remove(&chapter.id) {
                selected.insert(chapter.id);
            }
        } else if let Some(task) = long_press.take() {
            task.cancel();
            let page = chapter.read_progress.map(|p| p.last_page).unwrap_or(0);
            navigator().push(Route::chapter(chapter.id, page));
        }
    };

    let detail_guard = detail.read();
    let detail_ref = detail_guard.as_ref().and_then(Option::as_ref);
    let title = detail_ref
        .as_ref()
        .map(|d| d.title.clone())
        .unwrap_or_default();
    let is_favorite = detail_ref.as_ref().is_some_and(|d| d.is_favorite);
    let selected_count = selected.read().len();
    let action_style = "display: flex; padding: 0.5rem; margin-left: 0.5rem; margin-top: 0.5rem; margin-bottom: 0.5rem; align-items: center;";
    let favorite_style = format!(
        "{action_style} background-color: var(--primary-color) !important; color: white !important;"
    );

    rsx! {
        div { style: "display: flex; flex-direction: column;",
            if is_edit() {
                div { class: "topbar",
                    button {
                        style: "display: flex; align-items: center;",
                        onclick: move |_| {
                            if selected.peek().is_empty() {
                                // Only the chapters the filter shows.
                                *selected.write() = chapters.read().iter().map(|c| c.id).collect();
                            } else {
                                selected.write().clear();
                            }
                        },
                        if selected_count > 0 { "Deselect all" } else { "Select all" }
                    }
                    button {
                        style: "display: flex; align-items: center;",
                        onclick: move |_| {
                            let Some(&id) = selected.peek().iter().next().filter(|_| selected.peek().len() == 1) else {
                                return;
                            };
                            let chapters = chapters.read();
                            let Some(number) = chapters.iter().find(|c| c.id == id).map(|c| c.number) else {
                                return;
                            };
                            *selected.write() = chapters
                                .iter()
                                .filter(|c| c.number <= number)
                                .map(|c| c.id)
                                .collect();
                        },
                        if selected_count == 1 { "Select previous" } else { " " }
                    }
                    div { style: "display: flex; align-items: center;",
                        span { "{selected_count} Selected" }
                    }
                    button {
                        style: "display: flex; align-items: center;",
                        onclick: move |_| {
                            is_edit.set(false);
                            selected.write().clear();
                        },
                        "Cancel"
                    }
                }
            } else {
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
                            onclick: move |_| {
                                if *manga_id.peek() != 0 {
                                    refresh_next.set(true);
                                    detail.restart();
                                }
                            },
                            icons::Outline { d: icons::REFRESH }
                        }
                        a {
                            class: "button",
                            href: detail_ref.as_ref().map(|d| d.link.clone()).unwrap_or_default(),
                            target: "_blank",
                            style: "padding: 0.5rem",
                            icons::Solid { paths: icons::S_EXTERNAL_LINK }
                        }
                    }
                }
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
                        // `!important` is needed to beat the class's colors, which
                        // per-property styles can't set, and a changed style string
                        // keeps the old properties, so each state is its own element.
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
                    // No context menu, so long presses on mobile don't pop one up.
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
                    ul { class: "list",
                        for chapter in chapters.read().iter() {
                            ChapterRow {
                                key: "{chapter.id}",
                                chapter: chapter.clone(),
                                editing: is_edit(),
                                selected: selected.read().contains(&chapter.id),
                                on_press: move |_| press(),
                                on_release: move |chapter: Chapter| release(&chapter),
                                on_move: move |_| cancel_press(),
                            }
                        }
                    }
                    div { style: "height: env(safe-area-inset-bottom)" }
                }
                if is_edit() {
                    div { class: "edit-action-spacing" }
                }
                ChapterSettingsSheet { settings: chapter_settings, show: show_settings, manga_id }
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
fn ChapterRow(
    chapter: Chapter,
    editing: bool,
    selected: bool,
    on_press: EventHandler,
    on_release: EventHandler<Chapter>,
    on_move: EventHandler,
) -> Element {
    // A touch that moved is a scroll, not a tap. Not rendered, so a plain
    // value: setting it while scrolling must not re-render the row.
    let mut touch_moved = use_hook(|| CopyValue::new(false));
    let release = {
        let chapter = chapter.clone();
        move || on_release.call(chapter.clone())
    };
    let touch_release = release.clone();
    let complete = chapter.read_progress.map(|p| p.is_complete);

    rsx! {
        li {
            class: "list-item",
            onmousedown: move |e| {
                e.prevent_default();
                on_press.call(());
            },
            onmouseup: move |e| {
                e.prevent_default();
                release();
            },
            ontouchstart: move |_| on_press.call(()),
            ontouchend: move |e| {
                e.prevent_default();
                if !touch_moved.replace(false) {
                    touch_release();
                }
            },
            ontouchmove: move |_| {
                touch_moved.set(true);
                on_move.call(());
            },
            if editing {
                input {
                    r#type: "checkbox",
                    // The row toggles the selection; a click or key press on
                    // the box itself would toggle it natively too.
                    style: "height: 0.75rem; width: 0.75rem; margin-left: 0.5rem; margin-right: 0.5rem; margin-top: auto; margin-bottom: auto; pointer-events: none;",
                    tabindex: "-1",
                    checked: selected,
                }
            }
            div {
                style: "display: inline-flex; padding: 0.5rem; width: 100%;",
                opacity: match complete {
                    Some(true) => "0.5",
                    Some(false) => "1",
                    None => "",
                },
                div { style: "display: flex; justify-content: space-between; align-items: center; width: 100%;",
                    div { style: "display: flex; flex-direction: column;",
                        span { style: "font-weight: 500; margin-bottom: 0.5rem;",
                            {format_number_title(chapter.number, &chapter.title)}
                        }
                        div { style: "margin-bottom: 0.5rem",
                            span { style: "font-size: smaller; font-weight: 400; margin-right: 0.5rem;",
                                "{chapter.uploaded.date()}"
                            }
                            span { style: "font-size: small; font-weight: 400; margin-right: 0.5rem;",
                                "{chapter.scanlator}"
                            }
                        }
                        if let Some(progress) = chapter.read_progress.filter(|p| p.last_page >= 0) {
                            span { style: "font-size: smaller; font-weight: 400;",
                                "Page: {progress.last_page + 1}"
                            }
                        }
                    }
                }
            }
            if chapter.downloaded {
                div { style: "align-self: center; padding: 0.25rem;",
                    icons::Solid { paths: icons::S_CHECK_CIRCLE }
                }
            }
        }
    }
}
