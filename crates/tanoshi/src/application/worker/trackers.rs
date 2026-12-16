//! Tells the trackers which chapters were read.

use std::time::Duration;

use tokio::{task::JoinHandle, time::timeout};

use crate::domain::{repositories::tracker::TrackerRepository, services::tracker::TrackerService};

/// How long to wait after a tracker refused or didn't answer. Doubles each
/// time, up to the last.
pub const FIRST_RETRY: Duration = Duration::from_secs(60);
const LAST_RETRY: Duration = Duration::from_secs(60 * 60);

/// Starts a worker for each tracker, so that one that is down doesn't hold up
/// the others.
pub fn start<R>(tracker_svc: &TrackerService<R>, first_retry: Duration) -> Vec<JoinHandle<()>>
where
    R: TrackerRepository + Clone + 'static,
{
    tracker_svc
        .trackers()
        .into_iter()
        .map(|tracker| tokio::spawn(run(tracker_svc.clone(), tracker, first_retry)))
        .collect()
}

async fn run<R>(tracker_svc: TrackerService<R>, tracker: &'static str, first_retry: Duration)
where
    R: TrackerRepository,
{
    let mut new_progress = tracker_svc.new_progress();
    let mut retry = first_retry;
    loop {
        // This can't fail, as the service holds the sender.
        if tracker_svc.send_progress(tracker).await {
            retry = first_retry;
            let _ = new_progress.changed().await;
        } else {
            // More to send is worth a try, but doesn't make the next one later.
            if timeout(retry, new_progress.changed()).await.is_err() {
                retry = (retry * 2).min(LAST_RETRY);
            }
        }
    }
}
