//! The updates and history pages: paged lists of chapters.

use std::fmt::Write as _;

use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use wasm_bindgen::JsCast;
use web_sys::Element as WebElement;

use crate::common::{Spinner, icons, snackbar};
use crate::fast_dom;
use crate::query;
use crate::route::Route;
use crate::utils::{
    days_ago_from, detach, is_tauri, parse_date, proxied_image_url, today_utc_date,
};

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
    /// 0-based page the chapter opens at, or `None` if it can't be opened.
    page: Option<i64>,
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
            let today = today_utc_date();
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
                        page: Some(0),
                        detail: parse_date(&node.uploaded)
                            .map(|dt| days_ago_from(today, dt))
                            .unwrap_or_default(),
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
            let today = today_utc_date();
            let entries = histories
                .edges
                .into_iter()
                .map(|edge| {
                    let node = edge.node;
                    let read_at = parse_date(&node.read_at)
                        .map(|dt| days_ago_from(today, dt))
                        .unwrap_or_default();
                    FeedEntry {
                        manga_id: node.manga_id,
                        manga_title: node.manga_title,
                        cover_url: proxied_image_url(&node.cover_url, node.source_id),
                        chapter_id: node.chapter_id,
                        chapter_title: node.chapter_title,
                        page: (!node.is_unavailable).then_some(node.last_page_read),
                        detail: if node.is_unavailable {
                            format!("No longer available • {read_at}")
                        } else {
                            format!("Page: {} • {read_at}", node.last_page_read + 1)
                        },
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

fn append_feed_slice(ul: &WebElement, slice: &[FeedEntry]) {
    if slice.is_empty() {
        return;
    }
    let mut packed = String::with_capacity(slice.len() * 128);
    let mut manga_ids = Vec::with_capacity(slice.len());
    for (i, entry) in slice.iter().enumerate() {
        if i > 0 {
            packed.push('\0');
        }
        let _ = match entry.page {
            Some(page) => write!(&mut packed, "/chapter/{}#{}", entry.chapter_id, page.max(0) + 1),
            None => write!(&mut packed, "/manga/{}", entry.manga_id),
        };
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &entry.cover_url);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &entry.manga_title);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &entry.chapter_title);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &entry.detail);
        manga_ids.push(entry.manga_id as f64);
    }
    fast_dom::feed_append(ul, &packed, &manga_ids);
}

#[component]
fn FeedPage(feed: Feed) -> Element {
    let mut entries = use_hook(|| CopyValue::new(Vec::<FeedEntry>::new()));
    let mut entries_len = use_signal(|| 0usize);
    let mut paging = use_signal(|| Paging::More);
    let mut ul_el = use_signal(|| None::<WebElement>);
    let mut rendered_len = use_hook(|| CopyValue::new(0usize));

    let mut fetch_more = use_action(move || async move {
        let cursor = entries.peek().last().map(|e| e.cursor.clone());
        match fetch(feed, cursor).await {
            Ok((page, has_next)) => {
                let new_len = {
                    let mut list = entries.write();
                    list.extend(page);
                    list.len()
                };
                entries_len.set(new_len);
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

    use_effect(move || {
        let total = entries_len();
        let Some(ul) = ul_el.read().clone() else {
            return;
        };
        let done = *rendered_len.peek();
        if total <= done {
            return;
        }
        append_feed_slice(&ul, &entries.peek()[done..total]);
        rendered_len.set(total);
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
    let empty = paging == Paging::Done && entries_len() == 0;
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
            ul {
                class: "content list",
                onmounted: move |e| {
                    if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                        ul_el.set(Some(el));
                    }
                },
                onclick: move |e| {
                    let raw = e.data().as_web_event();
                    if let Some(target) = raw.target()
                        && let Some(id_str) =
                            fast_dom::closest_attr(target.as_ref(), "button[data-manga]", "data-manga")
                        && let Ok(manga_id) = id_str.parse::<i64>()
                    {
                        navigator().push(Route::Manga { manga_id });
                        return;
                    }
                    fast_dom::handle_delegated_link_click(&e);
                },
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
