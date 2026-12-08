use dioxus::prelude::*;

use crate::common::{ChapterFeed, FeedEntry, LoadMore, snackbar};
use crate::query;
use crate::utils::{days_ago, is_tauri, parse_date, proxied_image_url, use_loader};

#[component]
pub fn Histories() -> Element {
    let loader = use_loader();
    let mut entries = use_signal(Vec::<FeedEntry>::new);
    let mut fetched = use_signal(|| false);

    let fetch_more = move || {
        let cursor = entries.peek().last().map(|e| e.cursor.clone());
        loader.load(async move {
            match query::fetch_histories(cursor).await {
                Ok(result) => entries.extend(result.edges.into_iter().map(|edge| {
                    let node = edge.node;
                    let read_at = parse_date(&node.read_at).map(days_ago).unwrap_or_default();
                    FeedEntry {
                        manga_id: node.manga_id,
                        manga_title: node.manga_title,
                        cover_url: proxied_image_url(&node.cover_url, node.source_id),
                        chapter_id: node.chapter_id,
                        chapter_title: node.chapter_title,
                        page: node.last_page_read,
                        detail: format!("Page: {} • {read_at}", node.last_page_read + 1),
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
                span { class: "title", "History" }
                div {}
            }
            div { class: "topbar-spacing" }
            ChapterFeed { entries }
            LoadMore {
                loading: loader.is_loading(),
                empty: fetched() && entries.read().is_empty(),
                empty_text: "No recent histories, favorite manga to see recent histories",
                onclick: move |_| fetch_more(),
            }
        }
    }
}
