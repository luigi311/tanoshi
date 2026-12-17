use chrono::NaiveDateTime;

/// How often a page, or the list of a chapter's pages, may fail.
pub const MAX_ATTEMPTS: u32 = 12;

#[derive(Debug, Clone)]
pub struct DownloadQueue {
    pub id: i64,
    pub source_id: i64,
    pub source_name: String,
    pub manga_id: i64,
    pub manga_title: String,
    pub chapter_id: i64,
    pub chapter_title: String,
    pub rank: i64,
    pub url: String,
    pub priority: i64,
    /// How often this page failed.
    pub failures: u32,
    pub date_added: NaiveDateTime,
}

/// A chapter that isn't in the queue yet, or that failed there. Its source has
/// to list the pages first.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub chapter_id: i64,
    /// How often it failed in a row.
    pub attempts: u32,
    /// In seconds since 1970.
    pub retry_at: i64,
}

/// A chapter in the queue, or one that is requested. The latter has no pages
/// yet, so its total is 0, and is due at `date_added`.
#[derive(Debug, Clone)]
pub struct DownloadQueueEntry {
    pub source_id: i64,
    /// Empty for a requested chapter.
    pub source_name: String,
    pub manga_id: i64,
    pub manga_title: String,
    pub chapter_id: i64,
    pub chapter_title: String,
    pub downloaded: i64,
    /// Why the last attempt failed, until the next one.
    pub error: Option<String>,
    pub total: i64,
    pub priority: i64,
    pub date_added: NaiveDateTime,
}

/// A snapshot or a batch of absolute queue states. Versions belong to the
/// current group of subscribers; every new subscription starts with a snapshot.
#[derive(Debug, Clone)]
pub struct DownloadQueueUpdate {
    pub snapshot: bool,
    pub from_version: i64,
    pub version: i64,
    pub updates: Vec<DownloadQueueEntry>,
    pub removed_ids: Vec<i64>,
    pub resync_required: bool,
}

impl DownloadQueueUpdate {
    pub fn resync_required() -> Self {
        Self {
            snapshot: false,
            from_version: 0,
            version: 0,
            updates: vec![],
            removed_ids: vec![],
            resync_required: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadedChapter {
    pub id: i64,
    pub source_id: i64,
    pub manga_id: i64,
    pub title: String,
    pub path: String,
    pub number: f64,
    pub scanlator: String,
    pub uploaded: NaiveDateTime,
    pub date_added: NaiveDateTime,
    pub downloaded_path: Option<String>,
    pub removed_at: Option<NaiveDateTime>,
}

impl DownloadedChapter {
    pub fn cursor(&self) -> DownloadedChapterCursor {
        DownloadedChapterCursor {
            date_added: self.date_added,
            id: self.id,
        }
    }
}

/// The position of a downloaded chapter. It has everything they are sorted by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DownloadedChapterCursor {
    pub date_added: NaiveDateTime,
    pub id: i64,
}
