use dioxus::prelude::*;

use crate::common::{ChapterFeed, FeedEntry, LoadMore, icons, snackbar};
use crate::query;
use crate::utils::{days_ago, is_tauri, parse_date, proxied_image_url, use_loader};

#[component]
pub fn Updates() -> Element {
    let loader = use_loader();
    let mut entries = use_signal(Vec::<FeedEntry>::new);
    let mut fetched = use_signal(|| false);

    let fetch_more = move || {
        let cursor = entries.peek().last().map(|e| e.cursor.clone());
        loader.load(async move {
            match query::fetch_recent_updates(cursor).await {
                Ok(result) => entries.extend(result.edges.into_iter().map(|edge| {
                    let node = edge.node;
                    FeedEntry {
                        manga_id: node.manga_id,
                        manga_title: node.manga_title,
                        cover_url: proxied_image_url(&node.cover_url, node.source_id),
                        chapter_id: node.chapter_id,
                        chapter_title: node.chapter_title,
                        page: 0,
                        detail: parse_date(&node.uploaded).map(days_ago).unwrap_or_default(),
                        cursor: edge.cursor,
                    }
                })),
                Err(err) => snackbar::show(format!("{err}")),
            }
            fetched.set(true);
        });
    };
    use_hook(fetch_more);

    rsx! {
        div { class: "main",
            div { class: if is_tauri() { "topbar tauri" } else { "topbar" },
                div {}
                span { class: "title", "Updates" }
                div { style: "min-width: 2.25rem",
                    button {
                        id: "refresh-btn",
                        style: "padding: 0.25rem",
                        onclick: move |_| {
                            snackbar::show("Updating chapters...".to_string());
                            spawn(async {
                                if let Err(e) = query::refresh_chapters(None, false).await {
                                    snackbar::show(format!("failed to refresh chapters: {e}"));
                                }
                            });
                        },
                        icons::Outline { d: icons::REFRESH }
                    }
                }
            }
            div { class: "topbar-spacing" }
            ChapterFeed { entries }
            LoadMore {
                loading: loader.is_loading(),
                empty: fetched() && entries.read().is_empty(),
                empty_text: "No recent updates, favorite manga to see recent updates",
                onclick: move |_| fetch_more(),
            }
        }
    }
}
