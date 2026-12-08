use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;

use crate::common::{DownloadQueue, DownloadQueueState, icons, snackbar};
use crate::query;

const ROW_BUTTON_STYLE: &str = "margin-top: 0.175rem; margin-bottom: 0.175rem;";

#[component]
pub fn SettingsDownloadQueue() -> Element {
    let mut status = use_signal(|| false);
    let mut queue = use_signal(DownloadQueueState::default);

    // Keeps the subscription open while the page is shown; leaving the page
    // drops the task and closes the socket.
    use_hook(move || {
        spawn(async move {
            let mut retry_ms = 250;
            loop {
                queue.write().disconnected();
                let result = query::subscribe_download_queue(|update| {
                    let download_status = update.download_status;
                    let applied = queue.write().apply(update);
                    if applied {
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
        })
    });

    let toggle_download = move |_| {
        let pause = status();
        spawn(async move {
            let result = if pause {
                query::pause_download().await
            } else {
                query::resume_download().await
            };
            for result in [result, query::download_status().await] {
                match result {
                    Ok(value) => status.set(value),
                    Err(err) => snackbar::show(format!("{err}")),
                }
            }
        });
    };
    let pause: &'static [(&'static str, bool)] = &[(icons::S_PAUSE, true)];
    let play: &'static [(&'static str, bool)] = &[(icons::S_PLAY, true)];

    rsx! {
        div { class: "content",
            div { style: "font-size: smaller; display: flex; justify-content: flex-end;",
                button {
                    id: "select-all",
                    style: "display: flex; align-items: center;",
                    onclick: toggle_download,
                    if status() {
                        icons::Solid { paths: pause }
                        span { style: "margin: 0.25rem", "Pause" }
                    } else {
                        icons::Solid { paths: play }
                        span { style: "margin: 0.25rem", "Resume" }
                    }
                }
            }
            ul { class: "list",
                for row in queue.read().rows().iter() {
                    QueueRow { key: "{row.chapter_id}", row: row.clone() }
                }
            }
        }
    }
}

fn queue_action(
    job: impl std::future::Future<Output = Result<(), Box<dyn std::error::Error>>> + 'static,
) {
    spawn(async move {
        if let Err(err) = job.await {
            snackbar::show(format!("{err}"));
        }
    });
}

#[component]
fn QueueRow(row: DownloadQueue) -> Element {
    let chapter_id = row.chapter_id;
    let progress = if row.total > 0 {
        row.downloaded as f64 / row.total as f64 * 100.0
    } else {
        0.0
    };
    let up: &'static [(&'static str, bool)] = &[(icons::S_CHEVRON_UP, true)];
    let remove: &'static [(&'static str, bool)] = &[(icons::S_X, true)];
    let down: &'static [(&'static str, bool)] = &[(icons::S_CHEVRON_DOWN, true)];

    rsx! {
        li { class: "list-item", style: "display: flex; align-items: center;",
            div { style: "display: flex; flex-direction: column; align-items: center;",
                button {
                    id: "move-up-btn",
                    style: ROW_BUTTON_STYLE,
                    onclick: move |_| queue_action(query::move_chapter_in_queue(chapter_id, true)),
                    icons::Solid { paths: up }
                }
                button {
                    id: "remove-btn",
                    style: "{ROW_BUTTON_STYLE} color: red;",
                    onclick: move |_| {
                        queue_action(async move { query::remove_chapter_from_queue(&[chapter_id]).await })
                    },
                    icons::Solid { paths: remove }
                }
                button {
                    id: "move-down-btn",
                    style: ROW_BUTTON_STYLE,
                    onclick: move |_| queue_action(query::move_chapter_in_queue(chapter_id, false)),
                    icons::Solid { paths: down }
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
