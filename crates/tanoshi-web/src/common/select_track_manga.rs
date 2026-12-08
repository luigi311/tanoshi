use dioxus::prelude::*;
use dioxus::web::WebEventExt;

use crate::common::{SettingsSheet, SheetHeader, Spinner, snackbar};
use crate::query;
use crate::utils::use_loader;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct TrackerStatus {
    pub tracker: String,
    pub tracker_manga_id: Option<String>,
    pub tracker_manga_title: Option<String>,
    pub status: Option<String>,
    pub score: Option<i64>,
    pub num_chapters_read: Option<i64>,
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
    let loader = use_loader();
    let mut trackers = use_signal(Vec::<TrackerStatus>::new);
    // The tracker being linked, while searching for its manga.
    let mut linking = use_signal(|| None::<String>);

    let fetch_trackers = move || {
        loader.load(async move {
            match query::fetch_manga_tracker_status(manga_id).await {
                Ok(res) => trackers.set(
                    res.into_iter()
                        .map(|t| TrackerStatus {
                            tracker: t.tracker,
                            tracker_manga_id: t.tracker_manga_id,
                            tracker_manga_title: t.tracker_manga_title,
                            status: t.status,
                            score: t.score,
                            num_chapters_read: t.num_chapters_read,
                        })
                        .collect(),
                ),
                Err(e) => snackbar::show(format!("failed to fetch manga tracker status {e}")),
            }
        })
    };
    use_hook(fetch_trackers);

    let mut was_shown = use_hook(|| CopyValue::new(true));
    use_effect(move || {
        if !show() && *was_shown.peek() {
            was_shown.set(false);
            on_close.call(());
        }
    });

    rsx! {
        div { style: "overflow: initial !important",
            SettingsSheet { show, style: "max-height: 80vh; min-height: 5vh;".to_string(),
                div {
                    if let Some(tracker) = linking() {
                        MangaSearch {
                            manga_id,
                            tracker,
                            title: title.clone(),
                            on_tracked: move |_| {
                                linking.set(None);
                                fetch_trackers();
                                on_tracked.call(());
                            },
                        }
                    } else {
                        ul { class: "list",
                            for tracker in trackers.read().iter().cloned() {
                                TrackerEntry {
                                    key: "{tracker.tracker}",
                                    manga_id,
                                    tracker: tracker.clone(),
                                    on_add: move |name| linking.set(Some(name)),
                                    on_change: move |_| fetch_trackers(),
                                }
                            }
                        }
                    }
                    if loader.is_loading() {
                        Spinner { fullscreen: true }
                    }
                }
            }
        }
    }
}

#[component]
fn TrackerEntry(
    manga_id: i64,
    tracker: TrackerStatus,
    on_add: EventHandler<String>,
    on_change: EventHandler,
) -> Element {
    let loader = use_loader();
    let name = tracker.tracker.clone();
    let update_status = {
        let name = name.clone();
        let tracker_manga_id = tracker.tracker_manga_id.clone();
        move |status: Option<String>, score: Option<i64>, chapters: Option<i64>| {
            let (Some(tracker_manga_id), name) = (tracker_manga_id.clone(), name.clone()) else {
                return;
            };
            loader.load(async move {
                if let Err(e) = query::update_tracker_status(
                    name,
                    tracker_manga_id,
                    status,
                    score,
                    chapters,
                    None,
                    None,
                )
                .await
                {
                    snackbar::show(format!("failed to add manga to tracker {e}"));
                }
            });
        }
    };
    let update_chapters = update_status.clone();
    let update_score = update_status.clone();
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
                        onclick: {
                            let name = name.clone();
                            move |_| {
                                let name = name.clone();
                                loader.load(async move {
                                    match query::untrack_manga(manga_id, name).await {
                                        Ok(_) => on_change.call(()),
                                        Err(e) => snackbar::show(format!("failed to add manga to tracker {e}")),
                                    }
                                })
                            }
                        },
                        "Remove"
                    }
                } else {
                    button { onclick: move |_| on_add.call(name.clone()), "Add" }
                }
            }
            if tracker.tracker_manga_id.is_some() {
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
                                    update_status(Some(e.value()), None, None);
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
                                        update_chapters(None, None, Some(value));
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
                                        update_score(None, Some(value), None);
                                    }
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn MangaSearch(manga_id: i64, tracker: String, title: String, on_tracked: EventHandler) -> Element {
    let loader = use_loader();
    let mut query_title = use_signal(|| title.clone());
    let mut results = use_signal(Vec::<TrackerManga>::new);
    let mut selected = use_signal(|| None::<TrackerManga>);

    // Search again whenever the title is submitted.
    let tracker_name = tracker.clone();
    use_effect(move || {
        let title = query_title();
        let tracker = tracker_name.clone();
        loader.load(async move {
            match query::search_tracker_manga(tracker.clone(), title).await {
                Ok(res) => results.set(
                    res.into_iter()
                        .map(|m| TrackerManga {
                            tracker: tracker.clone(),
                            tracker_manga_id: m.tracker_manga_id,
                            title: m.title,
                            cover_url: m.cover_url,
                            synopsis: m.synopsis,
                        })
                        .collect(),
                ),
                Err(e) => snackbar::show(format!("failed to fetch tracker manga list {e}")),
            }
        });
    });

    rsx! {
        SheetHeader { title: "Select Manga",
            button {
                onclick: move |_| {
                    let Some(manga) = selected() else {
                        return;
                    };
                    loader.load(async move {
                        if let Err(e) = query::track_manga(manga_id, manga.tracker, manga.tracker_manga_id).await {
                            snackbar::show(format!("failed to add manga to tracker {e}"));
                        }
                        on_tracked.call(());
                    });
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
            ul { class: "list", style: "height: 500px; overflow-y: auto;",
                for manga in results.read().iter().cloned() {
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
