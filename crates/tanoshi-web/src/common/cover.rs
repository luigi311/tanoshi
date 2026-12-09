use std::collections::HashSet;

use chrono::NaiveDateTime;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::route::{Route, SourcePath};
use crate::utils::proxied_image_url;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cover {
    pub id: i64,
    pub source_id: i64,
    pub path: String,
    pub title: String,
    pub cover_url: String,
    pub is_favorite: bool,
    pub last_read_at: Option<NaiveDateTime>,
    pub unread_chapter_count: i64,
}

impl Cover {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: i64,
        source_id: i64,
        path: String,
        title: String,
        cover_url: String,
        is_favorite: bool,
        last_read_at: Option<NaiveDateTime>,
        unread_chapter_count: i64,
    ) -> Self {
        let cover_url = proxied_image_url(&cover_url, source_id);
        Self {
            id,
            source_id,
            path,
            title,
            cover_url,
            is_favorite,
            last_read_at,
            unread_chapter_count,
        }
    }

    pub fn route(&self) -> Route {
        if self.id != 0 {
            Route::Manga { manga_id: self.id }
        } else if self.source_id != 0 && !self.path.is_empty() {
            Route::MangaBySourcePath {
                source_id: self.source_id,
                path: SourcePath(self.path.clone()),
            }
        } else {
            Route::NotFound {
                segments: vec!["notfound".to_string()],
            }
        }
    }

    /// Drops repeats, which a source can return within a page or across
    /// pages. Lists key covers by id and path, so they must be unique.
    pub fn dedup(covers: &mut Vec<Cover>) {
        let mut seen = HashSet::new();
        covers.retain(|c| seen.insert((c.id, c.path.clone())));
    }
}

/// A manga cover in a grid, linking to the manga.
#[component]
pub fn CoverCard(cover: Cover) -> Element {
    rsx! {
        Link {
            to: cover.route(),
            class: if cover.is_favorite { "manga-cover animate__animated animate__faster animate__fadeIn favorite" } else { "manga-cover animate__animated animate__faster animate__fadeIn" },
            // Decorative, as the link has the title.
            img { src: "{cover.cover_url}", alt: "", loading: "lazy" }
            if cover.unread_chapter_count > 0 {
                div { class: "unread-badge",
                    span { "{cover.unread_chapter_count}" }
                }
            }
            div { class: "title",
                span { "{cover.title}" }
            }
        }
    }
}
