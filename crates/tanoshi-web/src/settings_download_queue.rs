use std::collections::HashMap;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;

use crate::common::{DownloadQueue, DownloadQueueState, icons};
use crate::query;
use crate::utils::{detach_report, report};

const ROW_BUTTON_STYLE: &str = "margin-top: 0.175rem; margin-bottom: 0.175rem;";

/// Rows live in a store keyed by chapter id, so a progress update re-renders
/// only that row, and the list itself only re-renders when rows are added,
/// removed or reordered.
#[component]
pub fn SettingsDownloadQueue() -> Element {
    let mut status = use_signal(|| false);
    // Plain data: applying an update renders nothing by itself.
    let mut queue = use_hook(|| CopyValue::new(DownloadQueueState::default()));
    let rows = use_store(HashMap::<i64, DownloadQueue>::new);
    // Chapter ids in queue order.
    let order = use_signal(Vec::<i64>::new);

    // Keeps the subscription open while the page is shown; leaving the page
    // drops the task and closes the socket.
    use_future(move || async move {
        let mut retry_ms = 250;
        loop {
            queue.write().disconnected();
            let result = query::subscribe_download_queue(|update| {
                let download_status = update.download_status;
                let changed: Vec<i64> = update.updates.iter().map(|row| row.chapter_id).collect();
                let applied = queue.write().apply(update);
                if applied {
                    sync_rows(&queue.peek(), &changed, rows, order);
                    if *status.peek() != download_status {
                        status.set(download_status);
                    }
                    retry_ms = 250;
                }
                applied
            })
            .await;
            if let Err(error) = result {
                log::warn!("Download queue subscription: {error}");
            }
            TimeoutFuture::new(retry_ms).await;
            retry_ms = (retry_ms * 2).min(10_000);
        }
    });

    let toggle_download = move |_| {
        let pause = status();
        async move {
            // Both mutations return true on success, not the new status, so
            // the status is fetched after.
            if pause {
                detach_report(query::pause_download(), "").await;
            } else {
                detach_report(query::resume_download(), "").await;
            }
            if let Some(value) = report(query::download_status().await, "") {
                status.set(value);
            }
        }
    };

    rsx! {
        div { class: "content",
            div { style: "font-size: smaller; display: flex; justify-content: flex-end;",
                button {
                    id: "select-all",
                    style: "display: flex; align-items: center;",
                    onclick: toggle_download,
                    if status() {
                        icons::Solid { paths: icons::S_PAUSE }
                        span { style: "margin: 0.25rem", "Pause" }
                    } else {
                        icons::Solid { paths: icons::S_PLAY }
                        span { style: "margin: 0.25rem", "Resume" }
                    }
                }
            }
            ul { class: "list",
                for chapter_id in order.read().iter().copied() {
                    QueueRow { key: "{chapter_id}", rows, chapter_id }
                }
            }
        }
    }
}

/// Brings the row store and order in line with `state` after an update that
/// changed the rows in `changed`.
fn sync_rows(
    state: &DownloadQueueState,
    changed: &[i64],
    mut rows: Store<HashMap<i64, DownloadQueue>>,
    mut order: Signal<Vec<i64>>,
) {
    let reordered = {
        let order = order.peek();
        order.len() != state.rows().len()
            || order
                .iter()
                .zip(state.rows())
                .any(|(id, entry)| *id != entry.chapter_id)
    };
    if reordered {
        rows.retain(|id, _| state.position(*id).is_some());
    }
    for &chapter_id in changed {
        let Some(entry) = state.position(chapter_id).map(|i| &state.rows()[i]) else {
            continue;
        };
        // Writing one entry wakes only the row that reads it.
        let mut row = rows.get_unchecked(chapter_id);
        match row.try_peek().map(|row| *row == *entry) {
            Ok(true) => {}
            Ok(false) => row.set(entry.clone()),
            Err(_) => rows.insert(chapter_id, entry.clone()),
        }
    }
    if reordered {
        order.set(state.rows().iter().map(|row| row.chapter_id).collect());
    }
}

/// Queue writes are not cancelled when their row or the page goes away.
fn queue_action(
    job: impl std::future::Future<Output = Result<(), Box<dyn std::error::Error>>> + 'static,
) {
    spawn_forever(async move {
        report(job.await, "");
    });
}

#[component]
fn QueueRow(rows: Store<HashMap<i64, DownloadQueue>>, chapter_id: i64) -> Element {
    // Reads only this row; `get` would also track rows being added or
    // removed, rerendering every row.
    let row = rows.get_unchecked(chapter_id);
    let Ok(row) = row.try_read() else {
        return rsx! {};
    };
    let progress = if row.total > 0 {
        row.downloaded as f64 / row.total as f64 * 100.0
    } else {
        0.0
    };

    rsx! {
        li { class: "list-item", style: "display: flex; align-items: center;",
            div { style: "display: flex; flex-direction: column; align-items: center;",
                button {
                    id: "move-up-btn",
                    style: ROW_BUTTON_STYLE,
                    onclick: move |_| queue_action(query::move_chapter_in_queue(chapter_id, true)),
                    icons::Solid { paths: icons::S_CHEVRON_UP }
                }
                button {
                    id: "remove-btn",
                    style: "{ROW_BUTTON_STYLE} color: red;",
                    onclick: move |_| {
                        queue_action(async move { query::remove_chapter_from_queue(&[chapter_id]).await })
                    },
                    icons::Solid { paths: icons::S_X }
                }
                button {
                    id: "move-down-btn",
                    style: ROW_BUTTON_STYLE,
                    onclick: move |_| queue_action(query::move_chapter_in_queue(chapter_id, false)),
                    icons::Solid { paths: icons::S_CHEVRON_DOWN }
                }
            }
            div { style: "display: flex; flex-direction: column; width: 100%; margin: 0.25rem;",
                div { style: "display: flex; justify-content: space-between; width: 100%; margin: 0.25rem;",
                    span { style: "font-weight: 600", "{row.manga_title}" }
                    span { "{row.source_name}" }
                }
                div { style: "display: flex; justify-content: space-between; width: 100%; margin: 0.25rem;",
                    span { "{row.chapter_title}" }
                    span { "{row.downloaded}/{row.total}" }
                }
                div { style: "height: 0.5rem; width: 100%; margin: 0.25rem; background-color: var(--primary-color-300);",
                    div {
                        style: "height: 100%; background-color: var(--primary-color);",
                        width: "{progress}%",
                    }
                }
            }
        }
    }
}
