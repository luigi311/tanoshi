use chrono::NaiveDateTime;

#[derive(Debug, Clone)]
pub struct Category {
    pub id: Option<i64>,
    pub name: String,
}

impl Default for Category {
    fn default() -> Self {
        Self {
            id: None,
            name: "Default".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LibraryUpdate {
    pub manga_id: i64,
    pub chapter_id: i64,
    pub manga_title: String,
    pub cover_url: String,
    pub chapter_title: String,
    pub uploaded: NaiveDateTime,
    pub source_id: i64,
    pub number: f64,
}

impl LibraryUpdate {
    pub fn cursor(&self) -> LibraryUpdateCursor {
        LibraryUpdateCursor {
            uploaded: self.uploaded,
            number: self.number,
            chapter_id: self.chapter_id,
        }
    }
}

/// The position of an update. It has everything they are sorted by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LibraryUpdateCursor {
    pub uploaded: NaiveDateTime,
    pub number: f64,
    pub chapter_id: i64,
}

/// What carried over when a library entry moved to another manga.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MangaMigration {
    /// Chapters the user had progress on in the old manga.
    pub read_chapters: i64,
    /// How many of those the destination also has.
    pub matched_chapters: i64,
    /// Read chapters skipped because the match was not one-to-one.
    pub ambiguous_chapters: i64,
    /// Trackers linked to a different entry on each manga. The destination's
    /// link was kept.
    pub replaced_trackers: Vec<String>,
}
