use dioxus::prelude::*;

use crate::common::{Spinner, icons};
use crate::route::Route;

/// A chapter row in the updates and history lists.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedEntry {
    pub manga_id: i64,
    pub manga_title: String,
    /// Already proxied.
    pub cover_url: String,
    pub chapter_id: i64,
    pub chapter_title: String,
    /// 0-based page the chapter opens at.
    pub page: i64,
    pub detail: String,
    pub cursor: String,
}

#[component]
pub fn ChapterFeed(entries: ReadSignal<Vec<FeedEntry>>) -> Element {
    rsx! {
        ul { class: "content list",
            for entry in entries.read().iter() {
                FeedRow { key: "{entry.cursor}", entry: entry.clone() }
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

#[component]
pub fn LoadMore(
    loading: bool,
    empty: bool,
    empty_text: &'static str,
    onclick: EventHandler,
) -> Element {
    rsx! {
        div { class: "load-more-btn",
            if loading {
                Spinner {}
            } else {
                button {
                    class: if empty { "disabled" },
                    onclick: move |_| onclick.call(()),
                    if empty { "{empty_text}" } else { "Load More" }
                }
            }
        }
    }
}
