use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures::future::join_all;
use tanoshi_tracker::{Session, TrackerManga, TrackerStatus, oauth2::PkceCodeVerifier};
use thiserror::Error;
use tokio::sync::{self, watch};

use crate::domain::{
    entities::tracker::{MangaTracker, PendingProgress, Token, TrackedManga, TrackerStatusUpdate},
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
    fn start(&self, account_id: i64, tracker: &str, session: Session, now: Instant) {
        let sign_in = SignIn {
            state: session.csrf_state.into_secret(),
            pkce_code_verifier: session.pkce_code_verifier,
            started_at: now,
        };
        let mut sign_ins = self.0.lock().unwrap();
        sign_ins.insert((account_id, tracker.to_string()), sign_in);
    }

    /// Can only be done once. Another state doesn't end the sign in, as it can
    /// come from an older tab.
    fn finish(
        &self,
        account_id: i64,
        tracker: &str,
        state: &str,
        now: Instant,
    ) -> Result<SignIn, TrackerError> {
        let key = (account_id, tracker.to_string());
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

fn parse_tracker_manga_id(id: &str) -> Result<i64, TrackerError> {
    id.parse().map_err(|e| TrackerError::Other(format!("{e}")))
}

/// What can only be done once at a time for a user at a tracker.
#[derive(Default)]
struct Locks {
    /// A tracker can accept each refresh token only once.
    refresh: sync::Mutex<()>,
    /// Progress that is being sent can't replace a correction by the user, or
    /// go to an account that signs in meanwhile.
    change: sync::Mutex<()>,
}

type UserLocks = Mutex<HashMap<(i64, &'static str), Arc<Locks>>>;

#[derive(Clone)]
pub struct TrackerService<R>
where
    R: TrackerRepository,
{
    repo: R,
    sign_ins: Arc<SignIns>,
    new_progress: watch::Sender<()>,
    locks: Arc<UserLocks>,
}

impl<R> TrackerService<R>
where
    R: TrackerRepository,
{
    pub fn new(repo: R) -> Self {
        Self {
            repo,
            sign_ins: Arc::default(),
            new_progress: watch::Sender::default(),
            locks: Arc::default(),
        }
    }

    fn locks(&self, user_id: i64, tracker: &str) -> Result<Arc<Locks>, TrackerRepositoryError> {
        let mut trackers = self.repo.trackers().into_iter();
        let tracker = trackers
            .find(|name| *name == tracker)
            .ok_or(TrackerRepositoryError::NoTracker)?;
        let mut locks = self.locks.lock().unwrap();

        Ok(locks.entry((user_id, tracker)).or_default().clone())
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
    pub fn login_start(&self, account_id: i64, tracker: &str) -> Result<String, TrackerError> {
        let session = self.repo.get_authorize_url(tracker)?;
        let authorize_url = session.authorize_url.clone();
        self.sign_ins
            .start(account_id, tracker, session, Instant::now());

        Ok(authorize_url)
    }

    pub async fn login_end(
        &self,
        user_id: i64,
        account_id: i64,
        tracker: &str,
        code: String,
        state: &str,
    ) -> Result<(), TrackerError> {
        // Otherwise a link could connect the user to someone else's account.
        let sign_in = self
            .sign_ins
            .finish(account_id, tracker, state, Instant::now())?;
        let token = self
            .repo
            .exchange_code(tracker, code, sign_in.pkce_code_verifier)
            .await?;

        // This can be another account, with other progress than was just read.
        let locks = self.locks(user_id, tracker)?;
        let _lock = locks.change.lock().await;
        self.repo
            .insert_tracker_credential(account_id, tracker, token)
            .await?;
        // What was read while signed out is sent to whichever account signs in.
        self.notify_new_progress();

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
        self.with_token(user_id, tracker, |token| async move {
            self.repo.search_manga(&token, tracker, title).await
        })
        .await
        .inspect_err(|e| warn!("search manga '{title}' on {tracker} failed: {e}"))
    }

    /// Calls the tracker with the user's token, and once more with a new token
    /// if it refused the first.
    async fn with_token<T, F>(
        &self,
        user_id: i64,
        tracker: &str,
        call: impl Fn(Token) -> F,
    ) -> Result<T, TrackerError>
    where
        F: Future<Output = Result<T, TrackerRepositoryError>>,
    {
        let (account_id, token) = self.repo.get_user_tracker_token(tracker, user_id).await?;
        let refused = token.access_token.clone();
        match call(token).await {
            Err(TrackerRepositoryError::Unauthorized) => {}
            result => return Ok(result?),
        }

        let locks = self.locks(user_id, tracker)?;
        let lock = locks.refresh.lock().await;
        // Another request can have refreshed it already.
        let (current, mut token) = self.repo.get_user_tracker_token(tracker, user_id).await?;
        if current != account_id {
            return Err(TrackerRepositoryError::Unauthorized.into());
        }
        if token.access_token == refused {
            let new = self
                .repo
                .refresh_token(tracker, &token.refresh_token)
                .await?;
            // Fails if the user signed out meanwhile. A new sign in is kept.
            let (current, saved) = self.repo.get_user_tracker_token(tracker, user_id).await?;
            if current != account_id {
                return Err(TrackerRepositoryError::Unauthorized.into());
            }
            token = saved;
            if token.access_token == refused {
                token = new;
                self.repo
                    .insert_tracker_credential(account_id, tracker, token.clone())
                    .await?;
            }
        }
        drop(lock);

        Ok(call(token).await?)
    }

    async fn fetch_tracker_status(
        &self,
        user_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
    ) -> Result<Option<TrackerStatus>, TrackerError> {
        let tracker_manga_id = parse_tracker_manga_id(tracker_manga_id)?;
        let manga = self
            .with_token(user_id, tracker, |token| async move {
                self.repo
                    .fetch_manga_details(&token.access_token, tracker, tracker_manga_id)
                    .await
            })
            .await?;

        Ok(manga.tracker_status)
    }

    /// One tracker that fails doesn't hide the others.
    pub async fn fetch_manga_tracking_status(
        &self,
        user_id: i64,
        manga_id: i64,
    ) -> Result<Vec<MangaTracker>, TrackerError> {
        let tracked_manga = self.repo.get_tracked_manga_id(user_id, manga_id).await?;

        let trackers = tracked_manga.into_iter().map(|manga| async move {
            let unknown = TrackerStatus {
                tracker: manga.tracker.clone(),
                tracker_manga_id: manga.tracker_manga_id.clone(),
                ..Default::default()
            };
            let Some(id) = manga.tracker_manga_id else {
                return MangaTracker {
                    status: unknown,
                    error: None,
                };
            };

            match self
                .fetch_tracker_status(user_id, &manga.tracker, &id)
                .await
            {
                Ok(status) => MangaTracker {
                    status: status.unwrap_or(unknown),
                    error: None,
                },
                Err(e) => {
                    warn!("fetch manga details failed for tracker {}: {e}", manga.tracker);
                    let error = match e {
                        TrackerError::RepositoryError(TrackerRepositoryError::Unauthorized) => {
                            "Sign in to this tracker again. Chapters you read are sent after that."
                        }
                        _ => "This tracker isn't working right now. Chapters you read are sent later.",
                    };
                    MangaTracker {
                        status: unknown,
                        error: Some(error.to_string()),
                    }
                }
            }
        });

        Ok(join_all(trackers).await)
    }

    /// The trackers that the server is set up for.
    pub fn trackers(&self) -> Vec<&'static str> {
        self.repo.trackers()
    }

    /// Wakes the workers that send the progress.
    pub fn notify_new_progress(&self) {
        self.new_progress.send_replace(());
    }

    pub fn new_progress(&self) -> watch::Receiver<()> {
        self.new_progress.subscribe()
    }

    /// Sends the chapters read here to a tracker. Returns if it has them all.
    pub async fn send_progress(&self, tracker: &str) -> bool {
        let pending = match self.repo.get_pending_progress(tracker).await {
            Ok(pending) => pending,
            Err(e) => {
                warn!("failed to get the progress to send to {tracker}: {e}");
                return false;
            }
        };

        let mut is_sent = true;
        for progress in pending {
            let manga = &progress.tracker_manga_id;
            if let Err(e) = self.send_manga_progress(tracker, &progress).await {
                warn!("failed to send the progress of manga {manga} to {tracker}: {e}");
                is_sent = false;
            }
        }
        is_sent
    }

    /// Never lowers the progress at the tracker, such as when rereading.
    async fn send_manga_progress(
        &self,
        tracker: &str,
        pending: &PendingProgress,
    ) -> Result<(), TrackerError> {
        let (user_id, manga_id) = (pending.user_id, &pending.tracker_manga_id);
        let locks = self.locks(user_id, tracker)?;
        let _lock = locks.change.lock().await;
        let status = self
            .fetch_tracker_status(user_id, tracker, manga_id)
            .await?;
        let sent = status.as_ref().and_then(|status| status.num_chapters_read);
        if sent.is_none_or(|sent| sent < pending.progress) {
            // A correction or unlink may have superseded this item.
            if !self.repo.is_pending(tracker, pending).await? {
                return Ok(());
            }
            let update = TrackerStatusUpdate {
                previous: status,
                progress: Some(pending.progress),
                ..Default::default()
            };
            self.update_tracker_status(user_id, tracker, manga_id, update)
                .await?;
        }

        self.repo.clear_pending_progress(tracker, pending).await?;
        Ok(())
    }

    /// A change that the user made. It can also lower the progress, and
    /// replaces progress that wasn't sent yet.
    pub async fn update_manga_tracking_status(
        &self,
        user_id: i64,
        tracker: &str,
        tracker_manga_id: String,
        update: TrackerStatusUpdate,
    ) -> Result<(), TrackerError> {
        let locks = self.locks(user_id, tracker)?;
        let _lock = locks.change.lock().await;
        // A chapter that is finished during the change is still sent.
        let correcting = update.progress.is_some();
        if correcting {
            self.repo
                .begin_correction(user_id, tracker, &tracker_manga_id)
                .await?;
        }
        self.update_tracker_status(user_id, tracker, &tracker_manga_id, update)
            .await
            .inspect_err(|e| {
                warn!("update tracker status for manga {tracker_manga_id} on {tracker} failed: {e}")
            })?;
        if correcting {
            self.repo
                .finish_correction(user_id, tracker, &tracker_manga_id)
                .await?;
            // A worker may already have read the old pending value before
            // it waited for this correction to release the lock.
            self.notify_new_progress();
        }

        Ok(())
    }

    async fn update_tracker_status(
        &self,
        user_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
        update: TrackerStatusUpdate,
    ) -> Result<(), TrackerError> {
        let tracker_manga_id = parse_tracker_manga_id(tracker_manga_id)?;
        self.with_token(user_id, tracker, |token| {
            let update = update.clone();
            async move {
                self.repo
                    .update_manga_tracking_status(
                        &token.access_token,
                        tracker,
                        tracker_manga_id,
                        update,
                    )
                    .await
            }
        })
        .await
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
