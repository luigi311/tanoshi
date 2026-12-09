use std::collections::HashSet;

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::fast_dom;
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

    pub fn href(&self) -> String {
        if self.id != 0 {
            format!("/manga/{}", self.id)
        } else {
            self.route().to_string()
        }
    }

    /// Drops repeats, which a source can return within a page or across pages.
    pub fn dedup(covers: &mut Vec<Cover>) {
        let mut seen = HashSet::with_capacity(covers.len());
        covers.retain(|c| seen.insert((c.id, c.path.clone())));
    }

    /// Appends `incoming`, skipping any entry already in `covers` or duplicated
    /// within `incoming`, without cloning paths of existing items.
    pub fn extend_dedup(covers: &mut Vec<Cover>, incoming: Vec<Cover>) -> usize {
        let start = covers.len();
        let existing: HashSet<(i64, &str)> =
            covers.iter().map(|c| (c.id, c.path.as_str())).collect();
        let mut added_keys = HashSet::with_capacity(incoming.len());
        let mut unique = Vec::with_capacity(incoming.len());
        for c in incoming {
            if !existing.contains(&(c.id, c.path.as_str()))
                && added_keys.insert((c.id, c.path.clone()))
            {
                unique.push(c);
            }
        }
        drop(existing);
        covers.extend(unique);
        covers.len() - start
    }
}

/// Builds DOM nodes for a slice of covers in a single JS batch call.
pub fn build_cover_nodes(covers: &[Cover], is_button: bool) -> js_sys::Array {
    let mut packed = String::with_capacity(covers.len() * 64);
    let mut unreads = Vec::with_capacity(covers.len());
    let mut favorites = Vec::with_capacity(covers.len());
    for (i, c) in covers.iter().enumerate() {
        if i > 0 {
            packed.push('\0');
        }
        if !is_button {
            fast_dom::push_packed(&mut packed, &c.href());
        }
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &c.cover_url);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &c.title);
        unreads.push(c.unread_chapter_count as i32);
        favorites.push(u8::from(c.is_favorite));
    }
    fast_dom::covers_create(&packed, &unreads, &favorites, is_button)
}
