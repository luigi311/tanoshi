//! The updates and history pages: paged lists of chapters.

use dioxus::prelude::*;

use crate::common::{Spinner, icons, snackbar};
use crate::query;
use crate::route::Route;
use crate::utils::{days_ago, detach, is_tauri, parse_date, proxied_image_url};

#[derive(Clone, Copy, PartialEq)]
enum Feed {
    /// New chapters of library manga.
    Updates,
    /// Recently read chapters.
    History,
}

/// A chapter row in a feed.
#[derive(Debug, Clone, PartialEq)]
struct FeedEntry {
    manga_id: i64,
    manga_title: String,
    /// Already proxied.
    cover_url: String,
    chapter_id: i64,
    chapter_title: String,
    /// 0-based page the chapter opens at.
    page: i64,
    detail: String,
    cursor: String,
}

/// The next page of `feed` after `cursor`, and whether more follow it.
async fn fetch(feed: Feed, cursor: Option<String>) -> Result<(Vec<FeedEntry>, bool), String> {
    let page = match feed {
        Feed::Updates => {
            let updates = query::fetch_recent_updates(cursor)
                .await
                .map_err(|e| e.to_string())?;
            let entries = updates
                .edges
                .into_iter()
                .map(|edge| {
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
                })
                .collect();
            (entries, updates.page_info.has_next_page)
        }
        Feed::History => {
            let histories = query::fetch_histories(cursor)
                .await
                .map_err(|e| e.to_string())?;
            let entries = histories
                .edges
                .into_iter()
                .map(|edge| {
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
                })
                .collect();
            (entries, histories.page_info.has_next_page)
        }
    };
    Ok(page)
}

/// Where a feed's paging stands.
#[derive(Clone, Copy, PartialEq)]
enum Paging {
    /// Not fetched yet, or more pages follow.
    More,
    /// The last request failed; retrying uses the same cursor.
    Failed,
    /// The server reported the last page.
    Done,
}

#[component]
pub fn Updates() -> Element {
    rsx! { FeedPage { feed: Feed::Updates } }
}

#[component]
pub fn Histories() -> Element {
    rsx! { FeedPage { feed: Feed::History } }
}

#[component]
fn FeedPage(feed: Feed) -> Element {
    let mut entries = use_signal(Vec::<FeedEntry>::new);
    let mut paging = use_signal(|| Paging::More);
    let mut fetch_more = use_action(move || async move {
        let cursor = entries.peek().last().map(|e| e.cursor.clone());
        match fetch(feed, cursor).await {
            Ok((page, has_next)) => {
                entries.extend(page);
                paging.set(if has_next { Paging::More } else { Paging::Done });
            }
            Err(err) => {
                snackbar::show(err);
                paging.set(Paging::Failed);
            }
        }
        dioxus::Ok(())
    });
    use_hook(move || {
        fetch_more.call();
    });

    let (title, empty_text) = match feed {
        Feed::Updates => (
            "Updates",
            "No recent updates, favorite manga to see recent updates",
        ),
        Feed::History => (
            "History",
            "No recent histories, favorite manga to see recent histories",
        ),
    };
    let paging = paging();
    let empty = paging == Paging::Done && entries.read().is_empty();
    rsx! {
        div { class: "main",
            div { class: if is_tauri() { "topbar tauri" } else { "topbar" },
                div {}
                span { class: "title", "{title}" }
                if feed == Feed::Updates {
                    div { style: "min-width: 2.25rem",
                        button {
                            id: "refresh-btn",
                            style: "padding: 0.25rem",
                            onclick: move |_| {
                                snackbar::show("Updating chapters...".to_string());
                                detach(async {
                                    if let Err(e) = query::refresh_chapters(None, false).await {
                                        snackbar::show(format!("failed to refresh chapters: {e}"));
                                    }
                                })
                            },
                            icons::Outline { d: icons::REFRESH }
                        }
                    }
                } else {
                    div {}
                }
            }
            div { class: "topbar-spacing" }
            ul { class: "content list",
                for entry in entries.read().iter() {
                    FeedRow { key: "{entry.cursor}", entry: entry.clone() }
                }
            }
            div { class: "load-more-btn",
                if fetch_more.pending() {
                    Spinner {}
                } else if empty {
                    button { class: "disabled", "{empty_text}" }
                } else if paging != Paging::Done {
                    button {
                        onclick: move |_| {
                            fetch_more.call();
                        },
                        if paging == Paging::Failed { "Retry" } else { "Load More" }
                    }
                }
            }
        }
    }
}

#[component]
fn FeedRow(entry: FeedEntry) -> Element {
    let manga_id = entry.manga_id;
    rsx! {
        li { class: "list-item",
            Link { class: "update-item", to: Route::chapter(entry.chapter_id, entry.page),
                div { class: "update-item-thumbnail",
                    img { src: "{entry.cover_url}" }
                }
                div { class: "update-item-detail",
                    span { class: "manga-title", "{entry.manga_title}" }
                    span { class: "last-chapter", "{entry.chapter_title}" }
                    span { class: "date-updated", "{entry.detail}" }
                }
            }
            button {
                style: "padding: 0.5rem",
                onclick: move |_| {
                    navigator().push(Route::Manga { manga_id });
                },
                icons::Outline { d: icons::INFO }
            }
        }
    }
}
