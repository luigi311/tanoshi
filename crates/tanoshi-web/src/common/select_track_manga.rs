use dioxus::prelude::*;
use dioxus::web::WebEventExt;

use crate::common::{SettingsSheet, SheetHeader, Spinner};
use crate::query;
use crate::utils::{detach, is_pending, report};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct TrackerStatus {
    pub tracker: String,
    pub tracker_manga_id: Option<String>,
    pub tracker_manga_title: Option<String>,
    pub status: Option<String>,
    pub score: Option<i64>,
    pub num_chapters_read: Option<i64>,
    /// Why the status is missing.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct TrackerManga {
    tracker: String,
    tracker_manga_id: String,
    title: String,
    synopsis: String,
    cover_url: String,
}

fn tracker_icon(tracker: &str) -> &'static str {
    match tracker {
        "myanimelist" => "https://myanimelist.net/img/common/pwa/launcher-icon-0-75x.png",
        "anilist" => "https://upload.wikimedia.org/wikipedia/commons/6/61/AniList_logo.svg",
        _ => "",
    }
}

/// Links a manga to tracker entries and edits their status.
#[component]
pub fn SelectTrackMangaModal(
    manga_id: i64,
    title: String,
    /// Called after a manga was linked.
    on_tracked: EventHandler,
    on_close: EventHandler,
) -> Element {
    let show = use_signal(|| true);
    let mut trackers = use_resource(move || async move {
        let res = report(
            query::fetch_manga_tracker_status(manga_id).await,
            "failed to fetch manga tracker status",
        )?;
        let trackers: Vec<TrackerStatus> = res
            .into_iter()
            .map(|t| TrackerStatus {
                tracker: t.tracker,
                tracker_manga_id: t.tracker_manga_id,
                tracker_manga_title: t.tracker_manga_title,
                status: t.status,
                score: t.score,
                num_chapters_read: t.num_chapters_read,
                error: t.error,
            })
            .collect();
        Some(trackers)
    });
    // The tracker being linked, while searching for its manga.
    let mut linking = use_signal(|| None::<String>);
    let list = trackers.read().clone().flatten().unwrap_or_default();

    rsx! {
        div { style: "overflow: initial !important",
            SettingsSheet {
                show,
                style: "max-height: 80vh; min-height: 5vh;".to_string(),
                on_dismiss: move |_| on_close.call(()),
                div {
                    if let Some(tracker) = linking() {
                        MangaSearch {
                            manga_id,
                            tracker,
                            title: title.clone(),
                            on_tracked: move |_| {
                                linking.set(None);
                                trackers.restart();
                                on_tracked.call(());
                            },
                        }
                    } else {
                        ul { class: "list",
                            for tracker in list {
                                TrackerEntry {
                                    key: "{tracker.tracker}",
                                    manga_id,
                                    tracker: tracker.clone(),
                                    on_add: move |name| linking.set(Some(name)),
                                    on_change: move |_| trackers.restart(),
                                }
                            }
                        }
                    }
                    if is_pending(&trackers) {
                        Spinner { fullscreen: true }
                    }
                }
            }
        }
    }
}

/// A change to a linked entry; unset fields stay as they are.
#[derive(Default)]
struct StatusChange {
    status: Option<String>,
    score: Option<i64>,
    chapters: Option<i64>,
}

#[component]
fn TrackerEntry(
    manga_id: i64,
    tracker: TrackerStatus,
    on_add: EventHandler<String>,
    on_change: EventHandler,
) -> Element {
    let name = tracker.tracker.clone();
    let tracker_manga_id = tracker.tracker_manga_id.clone();
    // Writes are detached: closing the modal or changing another field must
    // not cancel them.
    let mut update = use_action({
        let name = name.clone();
        move |change: StatusChange| {
            let (name, tracker_manga_id) = (name.clone(), tracker_manga_id.clone());
            detach(async move {
                if let Some(tracker_manga_id) = tracker_manga_id {
                    report(
                        query::update_tracker_status(
                            name,
                            tracker_manga_id,
                            change.status,
                            change.score,
                            change.chapters,
                            None,
                            None,
                        )
                        .await,
                        "failed to add manga to tracker",
                    );
                }
                dioxus::Ok(())
            })
        }
    });
    let mut untrack = use_action({
        let name = name.clone();
        move || {
            let name = name.clone();
            async move {
                let untracked = detach(async move {
                    report(
                        query::untrack_manga(manga_id, name).await,
                        "failed to add manga to tracker",
                    )
                })
                .await;
                if untracked.is_some() {
                    on_change.call(());
                }
                dioxus::Ok(())
            }
        }
    });
    let status = tracker.status.clone().unwrap_or_default();
    let td_input_style = "background-color: var(--background-color-100) !important; width: 100% !important; padding: initial !important; text-align: center !important;";

    rsx! {
        div {
            div { style: "padding: 0.5rem; display: flex; justify-content: space-between; align-items: center;",
                div { style: "display: flex; align-items: center;",
                    img { style: "width: 20px; height: 20px;", src: tracker_icon(&tracker.tracker) }
                    span { style: "margin-left: 0.5rem",
                        {tracker.tracker_manga_title.clone().unwrap_or_else(|| tracker.tracker.clone())}
                    }
                }
                if tracker.tracker_manga_id.is_some() {
                    button {
                        style: "color: red",
                        onclick: move |_| {
                            untrack.call();
                        },
                        "Remove"
                    }
                } else {
                    button { onclick: move |_| on_add.call(name.clone()), "Add" }
                }
            }
            if let Some(error) = &tracker.error {
                div { style: "padding: 0 0.5rem 0.5rem;", "{error}" }
            } else if tracker.tracker_manga_id.is_some() {
                table { style: "width: 100%; padding: 0.25rem; background-color: var(--background-color-100); border: var(--list-group-border); border-radius: 0.375rem;",
                    tr {
                        for _ in 0..6 {
                            td { style: "width: 16.6%" }
                        }
                    }
                    tr {
                        td { colspan: "2",
                            select {
                                style: "background-color: var(--background-color-100) !important; width: 100% !important; padding: initial !important; text-align: center !important; border: 0px !important; color: var(--color) !important;",
                                onchange: move |e| {
                                    debug!("status {}", e.value());
                                    update.call(StatusChange { status: Some(e.value()), ..Default::default() });
                                },
                                option { value: "", disabled: true, selected: tracker.status.is_none() }
                                for (value, label) in [
                                    ("reading", "Reading"),
                                    ("completed", "Completed"),
                                    ("on_hold", "On hold"),
                                    ("dropped", "Dropped"),
                                    ("plan_to_read", "Plan to read"),
                                ] {
                                    option { value, selected: status == value, "{label}" }
                                }
                            }
                        }
                        td { colspan: "2",
                            input {
                                style: td_input_style,
                                r#type: "number",
                                placeholder: "Chapter",
                                value: tracker.num_chapters_read.map(|n| n.to_string()).unwrap_or_default(),
                                onchange: move |e| {
                                    if let Ok(value) = e.value().parse::<i64>() {
                                        update.call(StatusChange { chapters: Some(value), ..Default::default() });
                                    }
                                },
                            }
                        }
                        td { colspan: "2",
                            input {
                                style: td_input_style,
                                r#type: "number",
                                placeholder: "Score",
                                value: tracker.score.map(|n| n.to_string()).unwrap_or_default(),
                                onchange: move |e| {
                                    if let Ok(value) = e.value().parse::<i64>() {
                                        update.call(StatusChange { score: Some(value), ..Default::default() });
                                    }
                                },
                            }
                        }
                    }
                }
            }
            if update.pending() || untrack.pending() {
                Spinner { fullscreen: true }
            }
        }
    }
}

/// Searches the tracker for the manga to link; a new search starts whenever
/// the title is submitted.
#[component]
fn MangaSearch(manga_id: i64, tracker: String, title: String, on_tracked: EventHandler) -> Element {
    let mut query_title = use_signal(|| title.clone());
    let results = use_resource(use_reactive!(|tracker| async move {
        let title = query_title();
        let res = report(
            query::search_tracker_manga(tracker.clone(), title).await,
            "failed to fetch tracker manga list",
        )?;
        let results: Vec<TrackerManga> = res
            .into_iter()
            .map(|m| TrackerManga {
                tracker: tracker.clone(),
                tracker_manga_id: m.tracker_manga_id,
                title: m.title,
                cover_url: m.cover_url,
                synopsis: m.synopsis,
            })
            .collect();
        Some(results)
    }));
    let mut selected = use_signal(|| None::<TrackerManga>);
    // Linking is detached so closing the modal does not cancel it.
    let mut track = use_action(move |manga: TrackerManga| async move {
        // On failure the search and selection stay, to retry.
        let linked = detach(async move {
            report(
                query::track_manga(manga_id, manga.tracker, manga.tracker_manga_id).await,
                "failed to add manga to tracker",
            )
        })
        .await;
        if linked.is_some() {
            on_tracked.call(());
        }
        dioxus::Ok(())
    });

    rsx! {
        SheetHeader { title: "Select Manga",
            button {
                onclick: move |_| {
                    if let Some(manga) = selected() {
                        track.call(manga);
                    }
                },
                "Track"
            }
        }
        div { style: "display: flex; flex-direction: column;",
            input {
                r#type: "text",
                placeholder: "Manga title",
                initial_value: "{title}",
                onkeydown: move |e| {
                    if e.key() == Key::Named(NamedKey::Enter) {
                        e.prevent_default();
                        if let Some(input) = e.data().as_web_event().target()
                            .and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(t).ok())
                        {
                            query_title.set(input.value());
                        }
                    }
                },
            }
            if is_pending(&results) || track.pending() {
                Spinner { fullscreen: true }
            }
            ul { class: "list", style: "height: 500px; overflow-y: auto;",
                for manga in results.read().clone().flatten().unwrap_or_default() {
                    div {
                        key: "{manga.tracker_manga_id}",
                        style: "display: flex; padding: 0.5rem; border-radius: 0.5rem;",
                        border: if selected.read().as_ref().is_some_and(|s| s.tracker_manga_id == manga.tracker_manga_id) { "var(--list-group-border)" },
                        onclick: {
                            let manga = manga.clone();
                            move |_| selected.set(Some(manga.clone()))
                        },
                        div {
                            img {
                                style: "border-radius: 0.375rem; border-width: 0.375rem; width: 5rem; height: auto;",
                                src: "{manga.cover_url}",
                            }
                        }
                        div { style: "display: flex; flex-direction: column; margin-left: 0.5rem;",
                            span { style: "margin-bottom: 0.5rem; font-weight: bold;", "{manga.title}" }
                            span { style: "display: -webkit-box; -webkit-line-clamp: 5; -webkit-box-orient: vertical; overflow: hidden;",
                                "{manga.synopsis}"
                            }
                        }
                    }
                }
            }
        }
    }
}
