use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use tanoshi_tracker::{Session, TrackerManga, TrackerStatus, oauth2::PkceCodeVerifier};
use thiserror::Error;

use crate::domain::{
    entities::tracker::{TrackedManga, TrackerStatusUpdate},
    repositories::tracker::{TrackerRepository, TrackerRepositoryError},
};

/// How long a user can take to sign in at a tracker.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Error)]
pub enum TrackerError {
    #[error("this sign in wasn't started by you, took too long or was already used; start again")]
    NoSignIn,
    #[error("repository error: {0}")]
    RepositoryError(#[from] TrackerRepositoryError),
    #[error("other error: {0}")]
    Other(String),
}

struct SignIn {
    state: String,
    pkce_code_verifier: Option<PkceCodeVerifier>,
    started_at: Instant,
}

/// The last sign in that each user started at each tracker. A restart of the
/// server forgets them.
#[derive(Default)]
struct SignIns(Mutex<HashMap<(i64, String), SignIn>>);

impl SignIns {
    fn start(&self, user_id: i64, tracker: &str, session: Session, now: Instant) {
        let sign_in = SignIn {
            state: session.csrf_state.into_secret(),
            pkce_code_verifier: session.pkce_code_verifier,
            started_at: now,
        };
        let mut sign_ins = self.0.lock().unwrap();
        sign_ins.insert((user_id, tracker.to_string()), sign_in);
    }

    /// Can only be done once. Another state doesn't end the sign in, as it can
    /// come from an older tab.
    fn finish(
        &self,
        user_id: i64,
        tracker: &str,
        state: &str,
        now: Instant,
    ) -> Result<SignIn, TrackerError> {
        let key = (user_id, tracker.to_string());
        let mut sign_ins = self.0.lock().unwrap();
        if sign_ins
            .get(&key)
            .is_none_or(|sign_in| sign_in.state != state)
        {
            return Err(TrackerError::NoSignIn);
        }

        sign_ins
            .remove(&key)
            .filter(|sign_in| now.duration_since(sign_in.started_at) < SIGN_IN_TIMEOUT)
            .ok_or(TrackerError::NoSignIn)
    }
}

pub struct TrackerService<R>
where
    R: TrackerRepository,
{
    repo: R,
    sign_ins: SignIns,
}

impl<R> TrackerService<R>
where
    R: TrackerRepository,
{
    pub fn new(repo: R) -> Self {
        Self {
            repo,
            sign_ins: SignIns::default(),
        }
    }

    pub async fn check_tracker_login(
        &self,
        tracker: &str,
        user_id: i64,
    ) -> Result<(), TrackerError> {
        self.repo.get_user_tracker_token(tracker, user_id).await?;

        Ok(())
    }

    pub async fn logout_tracker(&self, user_id: i64, tracker: &str) -> Result<(), TrackerError> {
        self.repo
            .delete_user_tracker_login(tracker, user_id)
            .await?;

        Ok(())
    }

    /// Returns the address where the user can sign in.
    pub fn login_start(&self, user_id: i64, tracker: &str) -> Result<String, TrackerError> {
        let session = self.repo.get_authorize_url(tracker)?;
        let authorize_url = session.authorize_url.clone();
        self.sign_ins
            .start(user_id, tracker, session, Instant::now());

        Ok(authorize_url)
    }

    pub async fn login_end(
        &self,
        user_id: i64,
        tracker: &str,
        code: String,
        state: &str,
    ) -> Result<(), TrackerError> {
        // Otherwise a link could connect the user to someone else's account.
        let sign_in = self
            .sign_ins
            .finish(user_id, tracker, state, Instant::now())?;
        let token = self
            .repo
            .exchange_code(tracker, code, sign_in.pkce_code_verifier)
            .await?;

        self.repo
            .insert_tracker_credential(user_id, tracker, token)
            .await?;

        Ok(())
    }

    pub async fn get_tracked_manga_id(
        &self,
        user_id: i64,
        manga_id: i64,
    ) -> Result<Vec<TrackedManga>, TrackerRepositoryError> {
        let tracked_manga = self.repo.get_tracked_manga_id(user_id, manga_id).await?;

        Ok(tracked_manga)
    }

    pub async fn search_manga(
        &self,
        user_id: i64,
        tracker: &str,
        title: &str,
    ) -> Result<Vec<TrackerManga>, TrackerError> {
        let mut tracker_token = self.repo.get_user_tracker_token(tracker, user_id).await?;

        for _ in 0..2 {
            let search_result = self.repo.search_manga(&tracker_token, tracker, title).await;
            match search_result {
                Ok(manga) => {
                    return Ok(manga);
                }
                Err(TrackerRepositoryError::Unauthorized) => {
                    let token = self
                        .repo
                        .refresh_token(tracker, &tracker_token.refresh_token)
                        .await?;

                    self.repo
                        .insert_tracker_credential(user_id, tracker, token)
                        .await?;

                    tracker_token = self.repo.get_user_tracker_token(tracker, user_id).await?;
                }
                Err(e) => {
                    warn!("search manga '{}' on {} failed: {e}", title, tracker);
                    return Err(e.into());
                }
            }
        }

        Err(TrackerError::Other("failed to search manga".to_string()))
    }

    pub async fn fetch_manga_tracking_status(
        &self,
        user_id: i64,
        manga_id: i64,
    ) -> Result<Vec<TrackerStatus>, TrackerError> {
        let tracked_manga = self.repo.get_tracked_manga_id(user_id, manga_id).await?;

        let mut data: Vec<TrackerStatus> = vec![];
        for manga in tracked_manga {
            let mut tracker_token = self
                .repo
                .get_user_tracker_token(&manga.tracker, user_id)
                .await?;

            let mut status: Option<TrackerStatus> = None;
            if let Some(tracker_manga_id) = manga
                .tracker_manga_id
                .clone()
                .and_then(|id| id.parse::<i64>().ok())
            {
                for _ in 0..2 {
                    let fetch_result = self
                        .repo
                        .fetch_manga_details(
                            &tracker_token.access_token,
                            &manga.tracker,
                            tracker_manga_id,
                        )
                        .await;

                    match fetch_result {
                        Ok(res) => status = res.tracker_status,
                        Err(TrackerRepositoryError::Unauthorized) => {
                            let token = self
                                .repo
                                .refresh_token(&manga.tracker, &tracker_token.refresh_token)
                                .await?;

                            self.repo
                                .insert_tracker_credential(user_id, &manga.tracker, token)
                                .await?;

                            tracker_token = self
                                .repo
                                .get_user_tracker_token(&manga.tracker, user_id)
                                .await?;
                        }
                        Err(e) => {
                            warn!("fetch manga details failed for tracker {}: {e}", manga.tracker);
                            return Err(e.into());
                        }
                    }
                }
            }

            data.push(status.unwrap_or_else(|| TrackerStatus {
                tracker: manga.tracker,
                ..Default::default()
            }));
        }

        Ok(data)
    }

    pub async fn update_manga_tracking_status(
        &self,
        user_id: i64,
        tracker: &str,
        tracker_manga_id: String,
        update: TrackerStatusUpdate,
    ) -> Result<(), TrackerError> {
        let mut tracker_token = self.repo.get_user_tracker_token(tracker, user_id).await?;

        let tracker_manga_id: i64 = tracker_manga_id
            .parse()
            .map_err(|e| TrackerError::Other(format!("{e}")))?;

        for _ in 0..2 {
            let update_result = self
                .repo
                .update_manga_tracking_status(
                    &tracker_token.access_token,
                    tracker,
                    tracker_manga_id,
                    update.clone(),
                )
                .await;

            match update_result {
                Ok(()) => {
                    return Ok(());
                }
                Err(TrackerRepositoryError::Unauthorized) => {
                    let token = self
                        .repo
                        .refresh_token(tracker, &tracker_token.refresh_token)
                        .await?;

                    self.repo
                        .insert_tracker_credential(user_id, tracker, token)
                        .await?;

                    tracker_token = self.repo.get_user_tracker_token(tracker, user_id).await?;
                }
                Err(e) => {
                    warn!("update tracker status for manga {tracker_manga_id} on {tracker} failed: {e}");
                    return Err(e.into());
                }
            }
        }

        Err(TrackerError::Other(
            "failed to update manga tracking".to_string(),
        ))
    }

    pub async fn track_manga(
        &self,
        user_id: i64,
        manga_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
    ) -> Result<(), TrackerError> {
        self.repo
            .update_tracker_manga_id(user_id, manga_id, tracker, tracker_manga_id)
            .await?;

        Ok(())
    }

    pub async fn untrack_manga(
        &self,
        user_id: i64,
        manga_id: i64,
        tracker: &str,
    ) -> Result<(), TrackerError> {
        self.repo
            .delete_tracker_manga_id(user_id, manga_id, tracker)
            .await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tanoshi_tracker::oauth2::CsrfToken;

    fn session(state: &str) -> Session {
        Session {
            authorize_url: String::new(),
            csrf_state: CsrfToken::new(state.into()),
            pkce_code_verifier: None,
        }
    }

    #[test]
    fn a_sign_in_ends_after_a_while() {
        let sign_ins = SignIns::default();
        let start = Instant::now();
        let end = start + SIGN_IN_TIMEOUT;
        for (now, is_ok) in [(end - Duration::from_secs(1), true), (end, false)] {
            sign_ins.start(1, "tracker", session("state"), start);
            let result = sign_ins.finish(1, "tracker", "state", now);
            assert_eq!(result.is_ok(), is_ok);
            assert!(sign_ins.finish(1, "tracker", "state", start).is_err());
        }
    }
}
