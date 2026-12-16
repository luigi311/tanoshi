//! Saves how far chapters were read. A save outlives the reader that started
//! it. They are sent one at a time, as a slow one could otherwise replace a
//! newer one.

use std::{cell::RefCell, pin::pin};

use dioxus::core::spawn_forever;
use futures::future::{Either, FutureExt, LocalBoxFuture, Shared, ready, select};
use gloo_timers::future::TimeoutFuture;

use crate::{account, query, utils::report};

/// How long a save can take, as the next ones wait for it.
const TIMEOUT_MS: u32 = 30_000;

/// Page turns queued during reactivation share its request, even after navigation.
pub type Session = Shared<LocalBoxFuture<'static, i64>>;

pub fn active(id: i64) -> Session {
    ready(id).boxed_local().shared()
}

/// A chapter response can arrive after a newer activation, or while it is in flight.
pub fn with_chapter(current: Session, id: i64) -> Session {
    current
        .map(move |previous| previous.max(id))
        .boxed_local()
        .shared()
}

async fn activate() -> Result<i64, Box<dyn std::error::Error>> {
    // Leave room for a retry and the save within the save timeout.
    let request = pin!(query::reader_session());
    match select(request, TimeoutFuture::new(TIMEOUT_MS / 3)).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err("The server didn't resume your reader in time".into()),
    }
}

pub fn resume(previous: Session) -> Session {
    let session = async move {
        if let Ok(id) = activate().await {
            return id;
        }
        TimeoutFuture::new(250).await;
        match report(activate().await, "") {
            Some(id) => id,
            None => previous.await,
        }
    }
    .boxed_local()
    .shared();
    spawn_forever(session.clone().map(drop));
    session
}

pub struct Progress {
    pub session: Session,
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
    static SEQUENCE: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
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
/// long, as a slow save shouldn't hold up the next page.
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
    // A page unload can flush another turn while both wait for the same ID.
    let sequence = SEQUENCE.replace(SEQUENCE.get() + 1);
    let complete = progress.on_completion_error.is_some();
    let send = move |id| {
        query::update_page_read_at(
            id,
            sequence,
            progress.chapter_id,
            progress.page as i64,
            complete,
        )
    };
    // Dispatch synchronously on page unload whenever we already have the ID.
    let request = match progress.session.clone().now_or_never() {
        Some(id) => Either::Left(send(id)),
        None => Either::Right(async move {
            let id = progress.session.await;
            if !account::is_current(progress.user_id) {
                return Ok(());
            }
            send(id).await
        }),
    };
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
