use std::collections::{HashMap, HashSet};

use super::DownloadQueue;

pub struct DownloadQueueUpdate {
    pub snapshot: bool,
    pub from_version: i64,
    pub version: i64,
    pub updates: Vec<DownloadQueue>,
    pub removed_ids: Vec<i64>,
    pub resync_required: bool,
    pub download_status: bool,
}

/// The download queue as plain data, ordered by priority, then date added, then
/// chapter id. Chapters without pages follow in the order their source is asked
/// for them. Rows are found by chapter id through an index, so applying a
/// snapshot of the whole queue stays linear and a progress update is O(1).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DownloadQueueState {
    rows: Vec<DownloadQueue>,
    /// Position of each row in `rows`, by chapter id.
    index: HashMap<i64, usize>,
    version: Option<i64>,
}

fn order(entry: &DownloadQueue) -> (bool, i64, i64, i64) {
    let waiting = entry.total == 0;
    // Sources list the newest chapter first, so the oldest has the last ID.
    let id = if waiting { -entry.chapter_id } else { entry.chapter_id };
    (waiting, entry.priority, entry.date_added, id)
}

impl DownloadQueueState {
    pub fn rows(&self) -> &[DownloadQueue] {
        &self.rows
    }

    /// Where the row for `chapter_id` is in [`Self::rows`].
    pub fn position(&self, chapter_id: i64) -> Option<usize> {
        self.index.get(&chapter_id).copied()
    }

    fn reindex(&mut self) {
        self.index = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| (row.chapter_id, i))
            .collect();
    }

    /// Keep displayed rows during reconnect, but require a new initial snapshot.
    pub fn disconnected(&mut self) {
        self.version = None;
    }

    /// False means the stream must restart with a fresh snapshot. Batches use
    /// absolute states, so overlapping and already-applied batches are safe.
    pub fn apply(&mut self, update: DownloadQueueUpdate) -> bool {
        if update.resync_required || update.from_version < 0 || update.version < update.from_version
        {
            return false;
        }
        if !update.snapshot {
            let Some(version) = self.version else {
                return false;
            };
            if update.version <= version {
                return true;
            }
            if update.from_version > version {
                return false;
            }
        }

        let removed: HashSet<_> = update.removed_ids.into_iter().collect();
        if update.snapshot {
            let retained: HashSet<_> = update.updates.iter().map(|e| e.chapter_id).collect();
            self.rows
                .retain(|row| !removed.contains(&row.chapter_id) && retained.contains(&row.chapter_id));
            self.reindex();
        } else if !removed.is_empty() {
            self.rows.retain(|row| !removed.contains(&row.chapter_id));
            self.reindex();
        }

        let mut ordering_changed = false;
        for entry in update.updates {
            match self.index.get(&entry.chapter_id) {
                Some(&i) => {
                    let row = &mut self.rows[i];
                    ordering_changed |= order(row) != order(&entry);
                    *row = entry;
                }
                None => {
                    self.index.insert(entry.chapter_id, self.rows.len());
                    self.rows.push(entry);
                    ordering_changed = true;
                }
            }
        }
        if ordering_changed {
            self.rows.sort_by_key(order);
            self.reindex();
        }
        self.version = Some(update.version);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: i64, priority: i64) -> DownloadQueue {
        DownloadQueue {
            chapter_id: id,
            priority,
            total: 30,
            date_added: 100 - id,
            ..Default::default()
        }
    }

    fn update(
        snapshot: bool,
        from: i64,
        version: i64,
        entries: Vec<DownloadQueue>,
        removed: Vec<i64>,
    ) -> DownloadQueueUpdate {
        DownloadQueueUpdate {
            snapshot,
            from_version: from,
            version,
            updates: entries,
            removed_ids: removed,
            resync_required: false,
            download_status: true,
        }
    }

    fn ids(state: &DownloadQueueState) -> Vec<i64> {
        state.rows().iter().map(|row| row.chapter_id).collect()
    }

    #[test]
    fn progress_updates_only_that_row() {
        let mut state = DownloadQueueState::default();
        assert!(state.apply(update(true, 0, 0, vec![entry(1, 0), entry(2, 1)], vec![])));
        let second = state.rows()[1].clone();
        let mut progress = entry(1, 0);
        progress.downloaded = 12;
        assert!(state.apply(update(false, 0, 12, vec![progress], vec![])));
        assert_eq!(ids(&state), [1, 2]);
        assert_eq!(state.rows()[0].downloaded, 12);
        assert_eq!(state.rows()[1], second);
    }

    #[test]
    fn overlapping_batches_and_reordering() {
        let mut state = DownloadQueueState::default();
        assert!(state.apply(update(
            true,
            3,
            3,
            vec![entry(1, 0), entry(2, 1), entry(3, 2)],
            vec![]
        )));
        assert!(state.apply(update(false, 0, 5, vec![entry(1, 1), entry(2, 0)], vec![3])));
        assert_eq!(ids(&state), [2, 1]);
        assert_eq!(state.position(1), Some(1));
        assert_eq!(state.position(3), None);
        // Already applied: ignored.
        assert!(state.apply(update(false, 0, 5, vec![entry(3, -1)], vec![])));
        assert_eq!(state.rows().len(), 2);
    }

    #[test]
    fn gaps_require_resync_and_a_fresh_snapshot_accepts_version_zero() {
        let mut state = DownloadQueueState::default();
        assert!(state.apply(update(true, 10, 10, vec![entry(1, 0)], vec![])));
        assert!(!state.apply(update(false, 12, 15, vec![entry(2, 1)], vec![])));
        assert_eq!(state.rows().len(), 1);
        state.disconnected();
        assert!(!state.apply(update(false, 0, 1, vec![entry(2, 1)], vec![])));
        assert!(state.apply(update(true, 0, 0, vec![entry(2, 0)], vec![])));
        assert_eq!(ids(&state), [2]);
        assert_eq!(state.version, Some(0));
    }

    #[test]
    fn ordering_uses_priority_then_date_and_id() {
        let mut state = DownloadQueueState::default();
        assert!(state.apply(update(
            true,
            0,
            0,
            vec![entry(1, 10), entry(2, 0), entry(3, 0)],
            vec![]
        )));
        assert_eq!(ids(&state), [3, 2, 1]);
    }

    #[test]
    fn chapters_without_pages_follow_oldest_first() {
        let waiting = |id| DownloadQueue { total: 0, date_added: 50, ..entry(id, 0) };
        let mut state = DownloadQueueState::default();
        let rows = vec![waiting(1), waiting(2), waiting(3), entry(4, 10)];
        assert!(state.apply(update(true, 0, 0, rows, vec![])));
        assert_eq!(ids(&state), [4, 3, 2, 1]);
    }
}
