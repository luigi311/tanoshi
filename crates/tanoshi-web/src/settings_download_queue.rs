use dioxus::core::spawn_forever;
use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen::JsCast;
use web_sys::Element as WebElement;

use crate::common::{DownloadQueue, DownloadQueueState, icons};
use crate::fast_dom;
use crate::query;
use crate::utils::{detach_report, report};

struct QueueDom {
    ul: Option<WebElement>,
    map: js_sys::Map,
    order: Vec<i64>,
}

/// Manages queue rows directly via `fast_dom` so high-frequency progress
/// updates and reorders touch only the affected DOM nodes with zero VDOM diff.
#[component]
pub fn SettingsDownloadQueue() -> Element {
    let mut status = use_signal(|| false);
    let mut queue = use_hook(|| CopyValue::new(DownloadQueueState::default()));
    let mut dom = use_hook(|| {
        CopyValue::new(QueueDom {
            ul: None,
            map: fast_dom::queue_new_store(),
            order: Vec::new(),
        })
    });

    use_future(move || async move {
        let retry_ms = std::rc::Rc::new(std::cell::Cell::new(250u32));
        loop {
            queue.write().disconnected();
            let retry_ref = retry_ms.clone();
            let result = query::subscribe_download_queue(move |update| {
                let download_status = update.download_status;
                // New labels mean the id was reused, which needs a full row sync.
                let single_update = match update.updates.as_slice() {
                    [row]
                        if !update.snapshot
                            && update.removed_ids.is_empty()
                            && same_labels(&queue.peek(), row) =>
                    {
                        Some(row.chapter_id)
                    }
                    _ => None,
                };
                let changed: Vec<i64> = if single_update.is_some() {
                    Vec::new()
                } else {
                    update.updates.iter().map(|row| row.chapter_id).collect()
                };
                let applied = queue.write().apply(update);
                if applied {
                    if let Some(cid) = single_update {
                        sync_single(&queue.peek(), cid, &mut dom.write());
                    } else {
                        sync_dom(&queue.peek(), &changed, &mut dom.write());
                    }
                    if *status.peek() != download_status {
                        status.set(download_status);
                    }
                    retry_ref.set(250);
                }
                applied
            })
            .await;
            if let Err(error) = result {
                log::warn!("Download queue subscription: {error}");
            }
            let wait = retry_ms.get();
            TimeoutFuture::new(wait).await;
            retry_ms.set((wait * 2).min(10_000));
        }
    });

    use_drop(move || {
        dom.write().map.clear();
        dom.write().ul = None;
    });

    let toggle_download = move |_| {
        let pause = status();
        async move {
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
            ul {
                class: "list queue-list",
                onmounted: move |e| {
                    if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                        let mut d = dom.write();
                        d.ul = Some(el);
                        let q = queue.peek();
                        if !q.rows().is_empty() {
                            let all_ids: Vec<i64> = q.rows().iter().map(|r| r.chapter_id).collect();
                            sync_dom(&q, &all_ids, &mut d);
                        }
                    }
                },
                onclick: move |e| {
                    let raw = e.data().as_web_event();
                    let Some(target) = raw.target() else {
                        return;
                    };
                    let Some(btn_id) = fast_dom::closest_attr(target.as_ref(), "button[id]", "id")
                    else {
                        return;
                    };
                    let Some(cid_str) =
                        fast_dom::closest_attr(target.as_ref(), "li[data-cid]", "data-cid")
                    else {
                        return;
                    };
                    let Ok(chapter_id) = cid_str.parse::<i64>() else {
                        return;
                    };
                    match btn_id.as_str() {
                        "move-up-btn" => {
                            queue_action(query::move_chapter_in_queue(chapter_id, true))
                        }
                        "retry-btn" => queue_action(async move {
                            query::download_chapters(&[chapter_id]).await
                        }),
                        "remove-btn" => queue_action(async move {
                            query::remove_chapter_from_queue(&[chapter_id]).await
                        }),
                        "move-down-btn" => {
                            queue_action(query::move_chapter_in_queue(chapter_id, false))
                        }
                        _ => {}
                    }
                },
            }
        }
    }
}

/// Whether the row already shown for this chapter, if any, has the same labels.
fn same_labels(state: &DownloadQueueState, new: &DownloadQueue) -> bool {
    state.position(new.chapter_id).is_none_or(|i| {
        let old = &state.rows()[i];
        old.manga_title == new.manga_title
            && old.source_name == new.source_name
            && old.chapter_title == new.chapter_title
            && old.error == new.error
    })
}

/// O(1) fast path for single-chapter progress updates or single-chapter moves.
fn sync_single(state: &DownloadQueueState, chapter_id: i64, dom: &mut QueueDom) {
    let Some(ul) = dom.ul.as_ref() else {
        return;
    };
    let rows = state.rows();
    if dom.order.len() == rows.len()
        && let Some(new_pos) = state.position(chapter_id)
    {
        let entry = &rows[new_pos];
        if dom.order.get(new_pos) == Some(&chapter_id) {
            if fast_dom::queue_set_progress(
                &dom.map,
                chapter_id as f64,
                entry.downloaded as i32,
                entry.total as i32,
            ) {
                return;
            }
        } else if let Some(old_pos) = dom.order.iter().position(|&id| id == chapter_id) {
            // Single item moved within the same list of IDs. Check that moving
            // only this item reproduces `rows` before mutating `dom.order` or DOM.
            let matches_after_move = rows.iter().enumerate().all(|(i, row)| {
                let expected = if i == new_pos {
                    chapter_id
                } else if old_pos < new_pos {
                    if i < old_pos || i > new_pos {
                        dom.order[i]
                    } else {
                        dom.order[i + 1]
                    }
                } else if i < new_pos || i > old_pos {
                    dom.order[i]
                } else {
                    dom.order[i - 1]
                };
                row.chapter_id == expected
            });
            if matches_after_move
                && fast_dom::queue_move(
                    ul,
                    &dom.map,
                    chapter_id as f64,
                    new_pos as u32,
                    entry.downloaded as i32,
                    entry.total as i32,
                )
            {
                let id = dom.order.remove(old_pos);
                dom.order.insert(new_pos, id);
                return;
            }
        }
    }
    sync_dom(state, &[chapter_id], dom);
}

fn sync_dom(state: &DownloadQueueState, changed: &[i64], dom: &mut QueueDom) {
    let Some(ul) = dom.ul.as_ref() else {
        return;
    };
    let rows = state.rows();
    let reordered = dom.order.len() != rows.len()
        || dom
            .order
            .iter()
            .zip(rows)
            .any(|(id, entry)| *id != entry.chapter_id);

    let mut ids = Vec::with_capacity(changed.len());
    let mut packed = String::with_capacity(changed.len() * 48);
    let mut downloaded = Vec::with_capacity(changed.len());
    let mut total = Vec::with_capacity(changed.len());

    for &chapter_id in changed {
        let Some(entry): Option<&DownloadQueue> = state.position(chapter_id).map(|i| &rows[i])
        else {
            continue;
        };
        if !ids.is_empty() {
            packed.push('\0');
        }
        ids.push(entry.chapter_id as f64);
        fast_dom::push_packed(&mut packed, &entry.manga_title);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &entry.source_name);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &entry.chapter_title);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, entry.error.as_deref().unwrap_or_default());
        downloaded.push(entry.downloaded as i32);
        total.push(entry.total as i32);
    }

    let order_ids: Vec<f64> = if reordered {
        dom.order.clear();
        dom.order.extend(rows.iter().map(|r| r.chapter_id));
        rows.iter().map(|r| r.chapter_id as f64).collect()
    } else {
        Vec::new()
    };

    fast_dom::queue_sync(
        ul,
        &dom.map,
        &ids,
        &packed,
        &downloaded,
        &total,
        &order_ids,
        reordered,
    );
}

/// Queue writes are not cancelled when their row or the page goes away.
fn queue_action(
    job: impl std::future::Future<Output = Result<(), Box<dyn std::error::Error>>> + 'static,
) {
    spawn_forever(async move {
        report(job.await, "");
    });
}
