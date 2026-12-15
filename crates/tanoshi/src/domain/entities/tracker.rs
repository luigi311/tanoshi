#[derive(Clone)]
pub struct Token {
    pub token_type: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

#[derive(Debug, Clone)]
pub struct TrackedManga {
    pub manga_id: i64,
    pub tracker: String,
    pub tracker_manga_id: Option<String>,
}

/// Fields of a tracked manga to update on the remote tracker; `None` fields
/// are left unchanged.
#[derive(Debug, Clone, Default)]
pub struct TrackerStatusUpdate {
    pub status: Option<String>,
    pub score: Option<i64>,
    pub progress: Option<i64>,
    pub started_at: Option<chrono::NaiveDateTime>,
    pub completed_at: Option<chrono::NaiveDateTime>,
}
