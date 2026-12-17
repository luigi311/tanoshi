use async_trait::async_trait;
use tanoshi_tracker::{Session, TrackerManga, oauth2::PkceCodeVerifier};
use thiserror::Error;

use crate::domain::entities::tracker::{PendingProgress, Token, TrackedManga, TrackerStatusUpdate};

#[derive(Debug, Error)]
pub enum TrackerRepositoryError {
    #[error("tracker not available")]
    NoTracker,
    #[error("sign in to this tracker again")]
    Unauthorized,
    #[error("database return error: {0}")]
    DbError(#[from] sqlx::Error),
    #[error("other error: {0}")]
    Other(#[from] anyhow::Error),
}

#[async_trait]
pub trait TrackerRepository: Send + Sync {
    /// The trackers that the server is set up for.
    fn trackers(&self) -> Vec<&'static str>;

    fn get_authorize_url(&self, tracker: &str) -> Result<Session, TrackerRepositoryError>;

    async fn exchange_code(
        &self,
        tracker: &str,
        code: String,
        pkce_code_verifier: Option<PkceCodeVerifier>,
    ) -> Result<Token, TrackerRepositoryError>;

    async fn refresh_token(
        &self,
        tracker: &str,
        refresh_token: &str,
    ) -> Result<Token, TrackerRepositoryError>;

    async fn insert_tracker_credential(
        &self,
        account_id: i64,
        tracker: &str,
        token: Token,
    ) -> Result<(), TrackerRepositoryError>;

    async fn get_user_tracker_token(
        &self,
        tracker: &str,
        user_id: i64,
    ) -> Result<(i64, Token), TrackerRepositoryError>;

    async fn delete_user_tracker_login(
        &self,
        tracker: &str,
        user_id: i64,
    ) -> Result<u64, TrackerRepositoryError>;

    async fn search_manga(
        &self,
        token: &Token,
        tracker: &str,
        title: &str,
    ) -> Result<Vec<TrackerManga>, TrackerRepositoryError>;

    async fn get_tracked_manga_id(
        &self,
        user_id: i64,
        manga_id: i64,
    ) -> Result<Vec<TrackedManga>, TrackerRepositoryError>;

    async fn get_tracked_manga_id_by_manga_ids(
        &self,
        user_id: i64,
        manga_ids: &[i64],
    ) -> Result<Vec<TrackedManga>, TrackerRepositoryError>;

    async fn fetch_manga_details(
        &self,
        token: &str,
        tracker: &str,
        tracker_manga_id: i64,
    ) -> Result<TrackerManga, TrackerRepositoryError>;

    async fn update_manga_tracking_status(
        &self,
        token: &str,
        tracker: &str,
        tracker_manga_id: i64,
        update: TrackerStatusUpdate,
    ) -> Result<(), TrackerRepositoryError>;

    /// Leaves out users who signed out of the tracker.
    async fn get_pending_progress(
        &self,
        tracker: &str,
    ) -> Result<Vec<PendingProgress>, TrackerRepositoryError>;

    async fn is_pending(
        &self,
        tracker: &str,
        pending: &PendingProgress,
    ) -> Result<bool, TrackerRepositoryError>;

    /// Start recording completions that arrive during a manual correction.
    async fn begin_correction(
        &self,
        user_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
    ) -> Result<(), TrackerRepositoryError>;

    /// Replace the old pending progress only after the tracker accepts the change.
    async fn finish_correction(
        &self,
        user_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
    ) -> Result<(), TrackerRepositoryError>;

    /// Forgets pending progress, if it is still this chapter.
    async fn clear_pending_progress(
        &self,
        tracker: &str,
        pending: &PendingProgress,
    ) -> Result<(), TrackerRepositoryError>;

    async fn update_tracker_manga_id(
        &self,
        user_id: i64,
        manga_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
    ) -> Result<(), TrackerRepositoryError>;

    async fn delete_tracker_manga_id(
        &self,
        user_id: i64,
        manga_id: i64,
        tracker: &str,
    ) -> Result<(), TrackerRepositoryError>;
}
