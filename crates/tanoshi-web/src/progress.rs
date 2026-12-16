//! Saves how far chapters were read. A save outlives the reader that started
//! it. They are sent one at a time, as a slow one could otherwise replace a
//! newer one.

use std::{cell::RefCell, pin::pin};

use dioxus::core::spawn_forever;
use futures::future::{Either, select};
use gloo_timers::future::TimeoutFuture;

use crate::{account, query, utils::report};

/// How long a save can take, as the next ones wait for it.
const TIMEOUT_MS: u32 = 30_000;

pub struct Progress {
    /// Who read it. Nothing is saved once someone else is signed in.
    pub user_id: Option<i64>,
    pub chapter_id: i64,
    pub page: usize,
    /// Set if the chapter was completed, and runs if that couldn't be saved.
    pub on_completion_error: Option<Box<dyn FnOnce()>>,
}

#[derive(Default)]
struct Saves {
    /// The latest of each user and chapter, oldest first.
    waiting: Vec<Progress>,
    running: usize,
}

thread_local! {
    static SAVES: RefCell<Saves> = RefCell::default();
}

pub fn save(mut progress: Progress) {
    SAVES.with_borrow_mut(|saves| {
        let same = |waiting: &Progress| {
            (waiting.user_id, waiting.chapter_id) == (progress.user_id, progress.chapter_id)
        };
        if let Some(index) = saves.waiting.iter().position(same) {
            let replaced = saves.waiting.remove(index);
            // Going back a page doesn't undo that the chapter was completed.
            progress.on_completion_error = progress
                .on_completion_error
                .or(replaced.on_completion_error);
        }
        saves.waiting.push(progress);
    });
    start_next();
}

/// Sends what is waiting at once, for when the browser may close the page.
pub fn send_waiting() {
    for progress in SAVES.with_borrow_mut(|saves| std::mem::take(&mut saves.waiting)) {
        start(progress);
    }
}

/// Waits for the saves, so that what is loaded next includes them. Not for
/// long, as completing a chapter also updates its trackers.
pub async fn saved() {
    for _ in 0..50 {
        if SAVES.with_borrow(|saves| saves.running == 0) {
            return;
        }
        TimeoutFuture::new(20).await;
    }
}

fn start_next() {
    while let Some(progress) = SAVES.with_borrow_mut(|saves| {
        (saves.running == 0 && !saves.waiting.is_empty()).then(|| saves.waiting.remove(0))
    }) {
        start(progress);
    }
}

fn start(progress: Progress) {
    if !account::is_current(progress.user_id) {
        return;
    }
    SAVES.with_borrow_mut(|saves| saves.running += 1);
    let request = query::update_page_read_at(
        progress.chapter_id,
        progress.page as i64,
        progress.on_completion_error.is_some(),
    );
    spawn_forever(async move {
        let result = match select(pin!(request), TimeoutFuture::new(TIMEOUT_MS)).await {
            Either::Left((result, _)) => result,
            Either::Right(_) => Err("The server didn't save your progress in time".into()),
        };
        if report(result, "").is_none()
            && let Some(on_completion_error) = progress.on_completion_error
        {
            on_completion_error();
        }
        SAVES.with_borrow_mut(|saves| saves.running -= 1);
        start_next();
    });
}
