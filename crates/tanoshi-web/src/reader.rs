//! The chapter reader: continuous (vertical scroll) or paged, with single or
//! double page spreads. The page list DOM is managed directly via `fast_dom`
//! with event delegation so scrolling, loading images, toggling settings, and
//! turning pages stay O(1) without per-page component scopes or memos.

use std::rc::Rc;

use dioxus::core::{Runtime, RuntimeGuard, ScopeId, Task, current_scope_id};
use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{
    Element as WebElement, Event as WebEvent, IntersectionObserver, IntersectionObserverEntry,
};

use crate::common::{
    Background, Direction, DisplayMode, Fit, ReaderMode, ReaderSettings, ReaderSettingsSheet,
    Spinner, icons,
};
use crate::progress::{self, Progress};
use crate::{account, fast_dom, query};
use crate::utils::{
    EventListenerGuard, SetNeq, body, document, format_number_title, go_back, is_pending,
    monotonic_now_ms, proxied_image_url, replace_url, report, request_animation_frame,
    use_window_listener, use_window_listener_with, window,
};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Nav {
    None,
    Prev,
    Next,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PageStatus {
    Initial,
    Loaded,
    Error,
}

/// Restoring the bookmarked page in continuous mode waits for the first image.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ContinuousLoaded {
    Initial,
    /// Opened at the current page, with this scroll position. Images that load
    /// above it move it, so it is scrolled to again until the user scrolls.
    Restored(f64),
    Scrolled,
}

#[derive(Clone, PartialEq)]
struct Page {
    url: Rc<str>,
    status: PageStatus,
    /// The image's natural size once loaded, for double page spreads.
    dimensions: Option<(u32, u32)>,
}

#[derive(Clone, Default, PartialEq)]
struct ChapterInfo {
    manga_title: String,
    chapter_title: String,
    prev: Option<i64>,
    next: Option<i64>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct DoublePageLayout {
    current_page: usize,
    current_is_landscape: bool,
    show_second: bool,
    prev_page: Option<usize>,
    next_page: Option<usize>,
}

#[derive(Clone, Copy)]
struct PageTurn {
    user_id: Option<i64>,
    chapter_id: i64,
    page: usize,
    is_complete: bool,
}

#[derive(Clone, Copy)]
struct ZoomAnchor {
    page_index: usize,
    center_ratio: f64,
}

/// Capturing load/error + bubbling click listeners attached to `#page-list`,
/// automatically removed when dropped.
struct PageListListeners {
    _guards: [EventListenerGuard; 3],
}

impl PageListListeners {
    fn attach(
        target: WebElement,
        load_cb: impl FnMut(WebEvent) + 'static,
        error_cb: impl FnMut(WebEvent) + 'static,
        click_cb: impl FnMut(WebEvent) + 'static,
    ) -> Self {
        let et: web_sys::EventTarget = target.into();
        Self {
            _guards: [
                EventListenerGuard::new(et.clone(), "load", true, false, Box::new(load_cb)),
                EventListenerGuard::new(et.clone(), "error", true, false, Box::new(error_cb)),
                EventListenerGuard::new(et, "click", false, false, Box::new(click_cb)),
            ],
        }
    }
}

#[derive(Default)]
struct ContinuousDom {
    nodes: Option<js_sys::Array>,
    src_set: Vec<bool>,
    window: Option<(usize, usize)>,
    applied_style: Option<(Fit, bool, f64)>,
}

#[derive(Default)]
struct PagedDom {
    nodes: Option<js_sys::Array>,
    src_set: Vec<bool>,
    window: Option<(usize, usize)>,
    shown_single: Option<usize>,
    shown_double: Option<DoublePageLayout>,
}

/// Reader state shared by its parts through context.
#[derive(Clone, Copy)]
struct ReaderState {
    session: CopyValue<progress::Session>,
    scope: ScopeId,
    target: Signal<(i64, Nav)>,
    chapter_id: Signal<i64>,
    manga_id: Signal<i64>,
    info: Signal<ChapterInfo>,
    pages: CopyValue<Vec<Page>>,
    pages_len: Signal<usize>,
    pages_gen: Signal<u64>,
    current_page: Signal<usize>,
    continuous_dom: CopyValue<ContinuousDom>,
    paged_dom: CopyValue<PagedDom>,
    /// Direct handle to the page number `<span>` inside `PageIndicator`, so
    /// scrolling/turning pages updates text without VDOM rerenders.
    indicator_span: CopyValue<Option<WebElement>>,
    settings: Signal<ReaderSettings>,
    /// Separate signal so `ReaderPage` only rerenders when `reader_mode`
    /// changes, not on fit/padding/background edits.
    reader_mode: Signal<ReaderMode>,
    display_mode: Signal<DisplayMode>,
    double_layout: Signal<DoublePageLayout>,
    zoom: Signal<f64>,
    is_bar_visible: Signal<bool>,
    show_settings: Signal<bool>,
    pages_loaded: CopyValue<ContinuousLoaded>,
    viewport_update_pending: CopyValue<bool>,
    viewport_update_dirty: CopyValue<bool>,
    is_zooming: CopyValue<bool>,
    completion_sent: CopyValue<bool>,
    progress_task: CopyValue<Option<Task>>,
    /// The last page turn, and when to save it unless another one follows.
    pending_progress: CopyValue<Option<(PageTurn, f64)>>,
    opened: CopyValue<bool>,
    already_read: CopyValue<bool>,
    page_turned: CopyValue<bool>,
}

fn viewport_h() -> f64 {
    document()
        .document_element()
        .map(|el| el.client_height() as f64)
        .unwrap_or_default()
}

fn scroll_y() -> f64 {
    window().scroll_y().unwrap_or_default()
}

fn page_element(index: usize) -> Option<WebElement> {
    document().get_element_by_id(&index.to_string())
}

/// Only ever in continuous mode.
fn chapter_end_in_view() -> bool {
    document()
        .get_element_by_id("chapter-end-sentinel")
        .is_some_and(|sentinel| {
            let rect = sentinel.get_bounding_client_rect();
            rect.top() < viewport_h() && rect.bottom() > 0.0
        })
}

fn continuous_style_parts(
    settings: ReaderSettings,
    zoom: f64,
) -> (&'static str, String, &'static str, String, String) {
    let margin = if settings.padding { "0.25rem" } else { "0" };
    let (max_width, width, height) = match settings.fit {
        Fit::Height => (
            "none".to_string(),
            "initial".to_string(),
            format!("{}vh", 100.0 * zoom),
        ),
        _ => (
            format!("{}px", 768.0 * zoom),
            format!("{}vw", 100.0 * zoom),
            "auto".to_string(),
        ),
    };
    let object_fit = if settings.fit == Fit::All {
        "contain"
    } else {
        "initial"
    };
    (margin, max_width, object_fit, width, height)
}

/// Applies changed settings to the mounted pages, and returns whether that may
/// have moved them.
fn apply_continuous_style(dom: &mut ContinuousDom, settings: ReaderSettings, zoom: f64) -> bool {
    let next = (settings.fit, settings.padding, zoom);
    let (Some(prev), Some(nodes)) = (dom.applied_style, &dom.nodes) else {
        return false;
    };
    if prev == next {
        return false;
    }
    let (margin, max_width, object_fit, width, height) = continuous_style_parts(settings, zoom);
    if prev.1 != next.1 {
        fast_dom::reader_style(nodes, 10, margin, "", "", "", "", -1, false);
    }
    if prev.0 != next.0 || prev.2 != next.2 {
        fast_dom::reader_style(nodes, 0, "", &max_width, object_fit, &width, &height, -1, false);
    }
    dom.applied_style = Some(next);
    true
}

fn single_style_parts(fit: Fit, zoom: f64) -> (String, &'static str, String, String) {
    let max_width = if fit == Fit::Height {
        "none".to_string()
    } else {
        format!("{}%", 100.0 * zoom)
    };
    let object_fit = if fit == Fit::All { "contain" } else { "initial" };
    let width = if fit == Fit::Height {
        "initial".to_string()
    } else {
        format!("{}vw", 100.0 * zoom)
    };
    let height = if fit == Fit::Width {
        "initial".to_string()
    } else {
        format!("{}vh", 100.0 * zoom)
    };
    (max_width, object_fit, width, height)
}

fn double_style_parts(fit: Fit) -> (&'static str, &'static str, &'static str, &'static str) {
    let height = if fit == Fit::Width { "initial" } else { "100%" };
    let max_width = if fit == Fit::Height { "none" } else { "100%" };
    let object_fit = if fit == Fit::All { "contain" } else { "initial" };
    let default_width = if fit == Fit::Height { "initial" } else { "50%" };
    (max_width, object_fit, height, default_width)
}

fn event_img_dims(e: &WebEvent) -> Option<(u32, u32)> {
    let target = e.target()?;
    let val = fast_dom::reader_img_dims(target.as_ref());
    let arr = val.dyn_into::<js_sys::Uint32Array>().ok()?;
    if arr.length() >= 2 {
        Some((arr.get_index(0), arr.get_index(1)))
    } else {
        None
    }
}

fn ensure_window_loaded(
    pages: &[Page],
    nodes: &js_sys::Array,
    src_set: &mut [bool],
    window: Option<&mut Option<(usize, usize)>>,
    start: usize,
    end: usize,
) {
    let len = pages.len().min(src_set.len());
    if len == 0 {
        return;
    }
    let start = start.min(len - 1);
    let end = end.min(len - 1);
    if let Some(prev_win) = window {
        if let Some((ps, pe)) = *prev_win {
            for i in ps.min(len - 1)..=pe.min(len - 1) {
                if (i < start || i > end) && src_set[i] && pages[i].status == PageStatus::Initial {
                    src_set[i] = false;
                    fast_dom::reader_op(nodes, 4, i as u32, "");
                }
            }
        }
        *prev_win = Some((start, end));
    }
    for i in start..=end {
        if !src_set[i] && pages[i].status != PageStatus::Error {
            src_set[i] = true;
            fast_dom::reader_op(nodes, 0, i as u32, &pages[i].url);
        }
    }
}

fn apply_single_page_now(pages: &[Page], dom: &mut PagedDom, current: usize) {
    let Some(nodes) = dom.nodes.clone() else {
        return;
    };
    if dom.shown_single == Some(current) {
        return;
    }
    if let Some(prev) = dom.shown_single
        && prev < pages.len()
    {
        fast_dom::reader_op(&nodes, 2, prev as u32, "none");
    }
    if current < pages.len() {
        let disp = if pages[current].status == PageStatus::Error {
            "flex"
        } else {
            ""
        };
        fast_dom::reader_op(&nodes, 2, current as u32, disp);
        ensure_window_loaded(
            pages,
            &nodes,
            &mut dom.src_set,
            Some(&mut dom.window),
            current.saturating_sub(2),
            current.saturating_add(3),
        );
        dom.shown_single = Some(current);
    } else {
        dom.shown_single = None;
    }
}

impl ReaderState {
    fn is_continuous(self) -> bool {
        self.settings.peek().reader_mode == ReaderMode::Continous
    }

    fn is_double(self) -> bool {
        !self.is_continuous() && *self.display_mode.peek() == DisplayMode::Double
    }

    fn spawn(self, fut: impl std::future::Future<Output = ()> + 'static) -> Task {
        Runtime::current().spawn(self.scope, fut)
    }

    fn sync_indicator(self, page: usize) {
        if let Some(span) = &*self.indicator_span.peek() {
            span.set_text_content(Some(&(page + 1).to_string()));
        }
    }

    fn cancel_progress(mut self) {
        self.pending_progress.set(None);
        if let Some(task) = self.progress_task.take() {
            task.cancel();
        }
    }

    /// Saves the last page turn without waiting for another one.
    fn flush_progress(mut self) {
        let turn = self.pending_progress.take();
        self.cancel_progress();
        if let Some((turn, _)) = turn {
            self.save_progress(turn);
        }
    }

    fn leave_chapter(self) {
        if *self.page_turned.peek() {
            self.flush_progress();
        } else {
            // It was only opened for a moment.
            self.cancel_progress();
        }
    }

    fn save_progress(mut self, turn: PageTurn) {
        let chapter_id = turn.chapter_id;
        if turn.is_complete {
            self.completion_sent.set(true);
        }
        progress::save(Progress {
            session: self.session.peek().clone(),
            user_id: turn.user_id,
            chapter_id,
            page: turn.page,
            on_completion_error: turn.is_complete.then(|| {
                Box::new(move || {
                    if self.chapter_id.try_peek().is_ok_and(|id| *id == chapter_id) {
                        self.completion_sent.set(false);
                    }
                }) as Box<dyn FnOnce()>
            }),
        });
    }

    fn scroll_to_page(mut self, page: usize) {
        if let Some(nodes) = &self.continuous_dom.peek().nodes {
            fast_dom::reader_scroll_to(nodes, page as u32);
        }
        self.pages_loaded.set(ContinuousLoaded::Restored(scroll_y()));
    }

    fn load_chapter(mut self, chapter_id: i64, nav: Nav) {
        self.leave_chapter();
        self.completion_sent.set(false);
        self.chapter_id.set_neq(chapter_id);
        self.pages.write().clear();
        self.pages_len.set_neq(0);
        let next_gen = *self.pages_gen.peek() + 1;
        self.pages_gen.set(next_gen);
        self.pages_loaded.set(ContinuousLoaded::Initial);
        self.target.set((chapter_id, nav));
    }

    async fn fetch_chapter(mut self, chapter_id: i64, nav: Nav) {
        let current_page = *self.current_page.peek();
        let Some((result, progress_failed, session)) =
            report(query::fetch_chapter(chapter_id).await, "")
        else {
            return;
        };
        let current = self.session.peek().clone();
        self.session.set(progress::with_chapter(current, session));
        let settings = if *self.manga_id.peek() != result.manga.id {
            let settings = ReaderSettings::load(result.manga.id);
            self.settings.set(settings);
            self.reader_mode.set_neq(settings.reader_mode);
            self.manga_id.set(result.manga.id);
            settings
        } else {
            *self.settings.peek()
        };
        self.info.set(ChapterInfo {
            manga_title: result.manga.title,
            chapter_title: format_number_title(result.number, &result.title),
            prev: result.prev,
            next: result.next,
        });
        let source_id = result.source.id;
        let len = result.pages.len();
        let past_end = current_page >= len;
        let current_page = current_page.min(len.saturating_sub(1));
        self.pages.set(
            result
                .pages
                .iter()
                .map(|page| Page {
                    url: proxied_image_url(page, source_id).into(),
                    status: PageStatus::Initial,
                    dimensions: None,
                })
                .collect(),
        );
        self.pages_len.set_neq(len);
        let double = settings.reader_mode == ReaderMode::Paged
            && settings.display_mode.get() == DisplayMode::Double;
        let page = match nav {
            Nav::None if double && !past_end => current_page - current_page % 2,
            Nav::None => current_page,
            Nav::Prev if double && len.is_multiple_of(2) => len.saturating_sub(2),
            Nav::Prev => len.saturating_sub(1),
            Nav::Next => 0,
        };
        if progress_failed {
            warn!("read progress of chapter {chapter_id} failed to load");
        }
        self.already_read
            .set(progress_failed || result.read_progress.is_some_and(|p| p.is_complete));
        self.opened.set(true);
        self.current_page.set(page);
        self.sync_indicator(page);
        self.pages_loaded.set(ContinuousLoaded::Initial);
        let next_gen = *self.pages_gen.peek() + 1;
        self.pages_gen.set(next_gen);
        replace_url(&format!("/chapter/{chapter_id}#{}", page + 1));
    }

    fn update_page_read(mut self, page: usize) {
        let opened = self.opened.take();
        let pages_len = self.pages.peek().len();
        if pages_len == 0 {
            return;
        }
        self.page_turned.set(!opened);
        let paged = !self.is_continuous();
        let page = if !opened && self.spread_shows_last_page(page) {
            page + 1
        } else {
            page
        };
        let completion_sent = *self.completion_sent.peek();
        let is_complete = paged
            && !opened
            && !completion_sent
            && !*self.already_read.peek()
            && page + 1 == pages_len;
        let chapter_id = *self.chapter_id.peek();
        replace_url(&format!("/chapter/{chapter_id}#{}", page + 1));
        // The end was saved as the last page, even if another one fills more of
        // the screen.
        if completion_sent && chapter_end_in_view() {
            return;
        }
        let user_id = account::user_id();
        // A quick turn back can replace the pending page before it is saved.
        let is_complete = is_complete
            || self.pending_progress.peek().is_some_and(|(turn, _)| {
                turn.chapter_id == chapter_id && turn.user_id == user_id && turn.is_complete
            });
        let turn = PageTurn {
            user_id,
            chapter_id,
            page,
            is_complete,
        };
        let deadline = monotonic_now_ms() + 500.0;
        self.pending_progress.set(Some((turn, deadline)));
        if self.progress_task.peek().is_some() {
            return;
        }
        let task = self.spawn(async move {
            loop {
                let Some((turn, deadline)) = *self.pending_progress.peek() else {
                    break;
                };
                let wait = deadline - monotonic_now_ms();
                if wait > 1.0 {
                    TimeoutFuture::new(wait.ceil() as u32).await;
                    continue;
                }
                self.pending_progress.set(None);
                self.progress_task.set(None);
                self.save_progress(turn);
                return;
            }
            self.progress_task.set(None);
        });
        self.progress_task.set(Some(task));
    }

    fn spread_shows_last_page(self, page: usize) -> bool {
        if !self.is_double() || page + 2 != self.pages.peek().len() {
            return false;
        }
        self.update_double_page_layout();
        let layout = *self.double_layout.peek();
        layout.current_page == page && layout.show_second
    }

    fn maybe_complete_chapter(self) {
        let last_loaded = self
            .pages
            .peek()
            .last()
            .is_some_and(|page| page.status == PageStatus::Loaded);
        if !last_loaded || !self.is_continuous() {
            return;
        }
        if chapter_end_in_view() {
            self.complete_chapter();
        }
    }

    fn complete_chapter(self) {
        let Some(page) = self.pages.peek().len().checked_sub(1) else {
            return;
        };
        if *self.completion_sent.peek() || *self.already_read.peek() {
            return;
        }
        let chapter_id = *self.chapter_id.peek();
        self.cancel_progress();
        replace_url(&format!("/chapter/{chapter_id}#{}", page + 1));
        self.save_progress(PageTurn {
            user_id: account::user_id(),
            chapter_id,
            page,
            is_complete: true,
        });
    }

    fn update_continuous_page(mut self) {
        if *self.is_zooming.peek() || !self.is_continuous() {
            return;
        }
        if *self.pages_loaded.peek() == ContinuousLoaded::Initial && *self.current_page.peek() > 0 {
            return;
        }
        let pages_len = self.pages.peek().len();
        if pages_len == 0 {
            return;
        }
        let hint = *self.current_page.peek();
        let (page_no, last) = {
            let mut dom = self.continuous_dom.write();
            let Some(nodes) = &dom.nodes else {
                return;
            };
            let vis = fast_dom::reader_find_visible(nodes, viewport_h(), hint as u32);
            let first = vis.get_index(0) as usize;
            let mid = vis.get_index(1) as usize;
            let last = vis.get_index(2) as usize;
            let pages = self.pages.peek();
            let nodes_ref = nodes.clone();
            let ContinuousDom {
                src_set, window, ..
            } = &mut *dom;
            ensure_window_loaded(
                &pages,
                &nodes_ref,
                src_set,
                Some(window),
                first.saturating_sub(3),
                last.saturating_add(4),
            );
            (mid, last)
        };
        if last + 2 >= pages_len {
            self.maybe_complete_chapter();
        }
        // Where the chapter was opened, a later page can be in the middle of the
        // screen. Staying there doesn't turn the page.
        let scrolled = *self.pages_loaded.peek() == ContinuousLoaded::Scrolled;
        let is_last_page = pages_len == hint + 1;
        if scrolled && !(is_last_page && page_no == 0) && page_no != hint {
            self.current_page.set(page_no);
            self.sync_indicator(page_no);
            self.update_page_read(page_no);
            self.is_bar_visible.set_neq(false);
        }
    }

    /// Leading-edge rAF throttle: updates immediately on the first scroll in a
    /// frame (so programmatic `scrollIntoView` jumps update URL + `src` with
    /// zero frame delay), and coalesces any extra events until the next frame.
    fn schedule_continuous_page_update(mut self, immediate: bool) {
        if *self.viewport_update_pending.peek() {
            self.viewport_update_dirty.set(true);
            return;
        }
        self.viewport_update_pending.set(true);
        if immediate {
            self.viewport_update_dirty.set(false);
            self.update_continuous_page();
        } else {
            self.viewport_update_dirty.set(true);
        }
        request_animation_frame(move || {
            let Ok(mut pending) = self.viewport_update_pending.try_write() else {
                return;
            };
            *pending = false;
            drop(pending);
            let dirty = self
                .viewport_update_dirty
                .try_write()
                .is_ok_and(|mut d| std::mem::take(&mut *d));
            if dirty {
                self.update_continuous_page();
            }
        });
    }

    fn zoom_by(mut self, delta: f64) {
        let zoom = (*self.zoom.peek() + delta).max(0.25);
        let anchor = self.is_continuous().then(|| {
            let page_index = *self.current_page.peek();
            let el = page_element(page_index)?;
            let rect = el.get_bounding_client_rect();
            if rect.height() <= 1.0 {
                return None;
            }
            let center_y = viewport_h() / 2.0;
            Some(ZoomAnchor {
                page_index,
                center_ratio: ((center_y - rect.top()) / rect.height()).clamp(0.0, 1.0),
            })
        });
        self.is_zooming.set(true);
        self.zoom.set(zoom);
        request_animation_frame(move || {
            if self.is_zooming.try_peek().is_err() {
                return;
            }
            if let Some(anchor) = anchor.flatten()
                && let Some(el) = page_element(anchor.page_index)
            {
                let rect = el.get_bounding_client_rect();
                if rect.height() > 1.0 {
                    let center = scroll_y() + rect.top() + anchor.center_ratio * rect.height();
                    window().scroll_to_with_x_and_y(0.0, (center - viewport_h() / 2.0).max(0.0));
                }
            }
            self.is_zooming.set(false);
            self.schedule_continuous_page_update(false);
        });
    }

    fn record_loaded(mut self, index: usize, dims: Option<(u32, u32)>) {
        if let Ok(mut pages) = self.pages.try_write()
            && let Some(page) = pages.get_mut(index)
        {
            page.dimensions = dims;
            page.status = PageStatus::Loaded;
        }
    }

    fn record_failed(mut self, index: usize) {
        error!("error loading image for page {index}");
        if let Ok(mut pages) = self.pages.try_write()
            && let Some(page) = pages.get_mut(index)
        {
            page.status = PageStatus::Error;
            page.dimensions = None;
        }
    }

    fn reset_page_initial(mut self, index: usize) {
        if let Ok(mut pages) = self.pages.try_write()
            && let Some(page) = pages.get_mut(index)
        {
            page.status = PageStatus::Initial;
        }
    }

    fn update_double_page_layout(mut self) {
        if !self.is_double() {
            return;
        }
        let current_page = *self.current_page.peek();
        let pages = self.pages.peek();
        let dims = |index: usize| pages.get(index).and_then(|page| page.dimensions);
        let has_error = |index: usize| {
            pages
                .get(index)
                .is_some_and(|page| page.status == PageStatus::Error)
        };
        let is_landscape = |index: usize| dims(index).is_some_and(|(w, h)| w > h);
        let current_is_landscape = is_landscape(current_page);
        let second = current_page + 1;
        let show_second = (dims(current_page).is_some() || has_error(current_page))
            && !current_is_landscape
            && (dims(second).is_some_and(|(w, h)| w < h) || has_error(second));
        let next_page = current_page + if show_second { 2 } else { 1 };
        let prev_step = if current_page == 1
            || is_landscape(current_page.saturating_sub(1))
            || is_landscape(current_page.saturating_sub(2))
        {
            1
        } else {
            2
        };
        let layout = DoublePageLayout {
            current_page,
            current_is_landscape,
            show_second,
            prev_page: current_page.checked_sub(prev_step),
            next_page: (next_page < pages.len()).then_some(next_page),
        };
        drop(pages);
        let prev = *self.double_layout.peek();
        self.double_layout.set_neq(layout);
        if layout.show_second
            && !prev.show_second
            && prev.current_page == current_page
            && layout.next_page.is_none()
            && *self.page_turned.peek()
        {
            self.update_page_read(current_page);
        }
    }

    fn next_page(self) -> Option<usize> {
        if self.is_double() {
            self.update_double_page_layout();
            return self.double_layout.peek().next_page;
        }
        let current = *self.current_page.peek();
        (current + 1 < self.pages.peek().len()).then_some(current + 1)
    }

    fn prev_page(self) -> Option<usize> {
        if self.is_double() {
            self.update_double_page_layout();
            return self.double_layout.peek().prev_page;
        }
        self.current_page.peek().checked_sub(1)
    }

    fn set_paged_current(mut self, page: usize) {
        if *self.current_page.peek() == page {
            return;
        }
        self.current_page.set(page);
        self.sync_indicator(page);
        self.is_bar_visible.set_neq(false);
        if !self.is_continuous() && !self.is_double() {
            let pages = self.pages.peek();
            apply_single_page_now(&pages, &mut self.paged_dom.write(), page);
        }
        self.update_page_read(page);
    }

    fn go_to_next_page(self) {
        if let Some(page) = self.next_page() {
            self.set_paged_current(page);
            return;
        }
        if !self.is_continuous() {
            self.complete_chapter();
        }
        let next = self.info.peek().next;
        if let Some(next) = next {
            self.load_chapter(next, Nav::Next);
        }
    }

    fn go_to_prev_page(self) {
        if let Some(page) = self.prev_page() {
            self.set_paged_current(page);
        } else if let Some(prev) = self.info.peek().prev {
            self.load_chapter(prev, Nav::Prev);
        }
    }

    fn toggle_bar(mut self) {
        self.is_bar_visible.toggle();
    }
}

/// `/chapter/:chapter_id#:page`, with a 1-based page.
#[component]
pub fn Reader(chapter_id: i64, page: i64) -> Element {
    rsx! {
        ReaderPage { key: "{chapter_id}", chapter_id, page: (page.max(1) - 1) as usize }
    }
}

#[component]
fn ReaderPage(chapter_id: i64, page: usize) -> Element {
    let initial_settings = ReaderSettings::load(0);
    let mut reader = use_context_provider(|| ReaderState {
        session: CopyValue::new(progress::active(0)),
        scope: current_scope_id(),
        target: Signal::new((chapter_id, Nav::None)),
        chapter_id: Signal::new(chapter_id),
        manga_id: Signal::new(0),
        info: Signal::new(ChapterInfo::default()),
        pages: CopyValue::new(Vec::new()),
        pages_len: Signal::new(0),
        pages_gen: Signal::new(0),
        current_page: Signal::new(page),
        continuous_dom: CopyValue::new(ContinuousDom::default()),
        paged_dom: CopyValue::new(PagedDom::default()),
        indicator_span: CopyValue::new(None),
        settings: Signal::new(initial_settings),
        reader_mode: Signal::new(initial_settings.reader_mode),
        display_mode: Signal::new(DisplayMode::Single),
        double_layout: Signal::new(DoublePageLayout::default()),
        zoom: Signal::new(1.0),
        is_bar_visible: Signal::new(true),
        show_settings: Signal::new(false),
        pages_loaded: CopyValue::new(ContinuousLoaded::Initial),
        viewport_update_pending: CopyValue::new(false),
        viewport_update_dirty: CopyValue::new(false),
        is_zooming: CopyValue::new(false),
        completion_sent: CopyValue::new(false),
        progress_task: CopyValue::new(None),
        pending_progress: CopyValue::new(None),
        opened: CopyValue::new(false),
        already_read: CopyValue::new(false),
        page_turned: CopyValue::new(false),
    });
    let mut chapter = use_resource(move || {
        let (chapter_id, nav) = (reader.target)();
        reader.fetch_chapter(chapter_id, nav)
    });

    let mut resized = use_signal(|| 0u32);
    use_window_listener("resize", move |_| resized += 1);
    use_effect(move || {
        resized();
        let settings = *reader.settings.read();
        let mut reader_mode = reader.reader_mode;
        reader_mode.set_neq(settings.reader_mode);
        let mut display_mode = reader.display_mode;
        display_mode.set_neq(settings.display_mode.get());
    });
    // Handles initial chapter open and slider-driven page changes; direct
    // scroll/paged turns also call `update_page_read` immediately.
    use_effect(move || {
        let _gen = (reader.pages_gen)();
        let page = *reader.current_page.peek();
        if *reader.opened.peek() {
            reader.update_page_read(page);
            let mut is_bar_visible = reader.is_bar_visible;
            is_bar_visible.set_neq(false);
        }
    });
    use_effect(move || {
        let mode = (reader.reader_mode)();
        let dm = (reader.display_mode)();
        if mode != ReaderMode::Paged || dm != DisplayMode::Double {
            return;
        }
        (reader.current_page)();
        (reader.pages_gen)();
        reader.update_double_page_layout();
    });
    let mut last_bg = use_hook(|| CopyValue::new(None::<Background>));
    use_effect(move || {
        let bg = reader.settings.read().background;
        if *last_bg.peek() == Some(bg) {
            return;
        }
        last_bg.set(Some(bg));
        let color = match bg {
            Background::White => "white",
            Background::Black => "black",
        };
        let _ = body().style().set_property("background-color", color);
    });
    // This has to run before `AppShell` sends what is waiting.
    use_window_listener_with("visibilitychange", true, move |_| {
        if document().hidden() {
            reader.flush_progress();
        } else {
            let previous = reader.session.peek().clone();
            reader.session.set(progress::resume(previous));
        }
    });
    use_drop(move || {
        reader.leave_chapter();
        let _ = body()
            .style()
            .set_property("background-color", "var(--background-color)");
    });

    let reader_mode = (reader.reader_mode)();
    rsx! {
        div {
            id: "this",
            class: "block-long-press",
            oncontextmenu: move |e| e.prevent_default(),
            TopBar {}
            match reader_mode {
                ReaderMode::Continous => rsx! { Continuous {} },
                ReaderMode::Paged => rsx! {
                    div {
                        Navigation {}
                        match (reader.display_mode)() {
                            DisplayMode::Double => rsx! { Double {} },
                            _ => rsx! { Single {} },
                        }
                    }
                },
            }
            PageIndicator {}
            BottomBar {}
            ReaderSettingsSheet {
                settings: reader.settings,
                show: reader.show_settings,
                manga_id: reader.manga_id,
                on_change: move |next: ReaderSettings| {
                    if next.reader_mode == ReaderMode::Continous {
                        let zoom = *reader.zoom.peek();
                        let moved =
                            apply_continuous_style(&mut reader.continuous_dom.write(), next, zoom);
                        if moved {
                            reader.schedule_continuous_page_update(false);
                        }
                    }
                },
            }
            if is_pending(&chapter) {
                Spinner { fullscreen: true, on_cancel: move |_| chapter.cancel() }
            }
        }
    }
}

#[component]
fn TopBar() -> Element {
    let reader = use_context::<ReaderState>();
    let info = reader.info.read();
    let class = if (reader.is_bar_visible)() {
        "topbar animate__animated animate__faster animate__slideInDown"
    } else {
        "topbar animate__animated animate__faster animate__slideOutUp"
    };
    rsx! {
        div { class,
            button { onclick: move |_| go_back(),
                icons::Outline { d: icons::CHEVRON_LEFT }
            }
            div { style: "display: flex; flex-direction: column; min-width: 0; width: 100%;",
                span { style: "flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;",
                    "{info.manga_title}"
                }
                span { style: "flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: smaller;",
                    "{info.chapter_title}"
                }
            }
            button {
                onclick: move |_| {
                    let mut show = reader.show_settings;
                    show.toggle();
                },
                icons::Outline { d: icons::COG, d2: icons::COG_CENTER, path_class: "heroicon-ui" }
            }
        }
    }
}

#[component]
fn BottomBar() -> Element {
    let reader = use_context::<ReaderState>();
    let class = if (reader.is_bar_visible)() {
        "animate__animated animate__faster animate__slideInUp"
    } else {
        "animate__animated animate__faster animate__slideOutDown"
    };
    rsx! {
        div { class, style: "position: fixed; left: 0; right: 0; bottom: 0; z-index: 40;",
            PageSlider {}
            ActionBar {}
        }
    }
}

#[component]
fn PageSlider() -> Element {
    let mut reader = use_context::<ReaderState>();
    let visible = (reader.is_bar_visible)();
    let settings = if visible {
        *reader.settings.read()
    } else {
        *reader.settings.peek()
    };
    let info = reader.info.read();
    let (prev, next) = (info.prev, info.next);
    let len = (reader.pages_len)();
    let current = if visible {
        (reader.current_page)()
    } else {
        *reader.current_page.peek()
    };
    let rtl_paged =
        settings.reader_mode == ReaderMode::Paged && settings.direction == Direction::RightToLeft;
    let (prev_icon, next_icon) = if rtl_paged {
        (icons::ARROW_RIGHT, icons::ARROW_LEFT)
    } else {
        (icons::ARROW_LEFT, icons::ARROW_RIGHT)
    };

    rsx! {
        div { style: "padding-left: 0.125rem; padding-right: 0.125rem; padding-bottom: 0.5rem;",
            div {
                style: "display: flex; height: 2.25rem; padding-top: 0.25rem; padding-bottom: 0.25rem; justify-content: space-between; align-items: center; color: var(--color); align-content: flex-end; border-radius: 5rem; border: 1px solid var(--background-color-100); background-color: var(--bottombar-background-color);",
                direction: if settings.direction == Direction::RightToLeft { "rtl" },
                button {
                    id: "prev-chapter-btn",
                    disabled: prev.is_none(),
                    onclick: move |_| {
                        if let Some(prev) = prev {
                            reader.load_chapter(prev, Nav::Prev);
                        }
                    },
                    icons::Outline { d: prev_icon }
                }
                span { "{current + 1}" }
                div { style: "width: 100%; display: flex; margin: 0.5rem;",
                    input {
                        style: "width: 100%",
                        r#type: "range",
                        min: "0",
                        max: "{len.saturating_sub(1)}",
                        value: "{current}",
                        onchange: move |e| {
                            let page: usize = e.value().parse().unwrap_or(0);
                            if reader.is_continuous() {
                                reader.is_bar_visible.set_neq(false);
                                reader.scroll_to_page(page);
                                reader.current_page.set(page);
                                reader.sync_indicator(page);
                                reader.update_page_read(page);
                            } else {
                                reader.set_paged_current(page);
                            }
                        },
                    }
                }
                span { "{len}" }
                button {
                    id: "next-chapter-btn",
                    style: "border-radius: 100%",
                    disabled: next.is_none(),
                    onclick: move |_| {
                        if let Some(next) = next {
                            reader.load_chapter(next, Nav::Next);
                            if reader.is_continuous() {
                                window().scroll_to_with_x_and_y(0.0, 0.0);
                            }
                        }
                    },
                    icons::Outline { d: next_icon }
                }
            }
        }
    }
}

#[component]
fn ActionBar() -> Element {
    let reader = use_context::<ReaderState>();
    let zoom = (reader.zoom)();
    rsx! {
        div { style: "left: 0; right: 0; bottom: 0; z-index: 40; display: flex; width: 100%; justify-content: space-around; align-items: center; background-color: var(--bottombar-background-color); color: var(--color); border-top: 1px solid var(--background-color-100); align-content: flex-end; padding-top: 0.25rem; padding-bottom: calc(env(safe-area-inset-bottom) + 0.25rem);",
            button {
                id: "zoom-in",
                style: "margin-top: 0.5rem; margin-bottom: 0.25rem; text-align: center;",
                onclick: move |_| reader.zoom_by(0.25),
                svg {
                    xmlns: "http://www.w3.org/2000/svg",
                    view_box: "0 0 20 20",
                    fill: "currentColor",
                    width: "20px",
                    height: "20px",
                    path { d: icons::S_ZOOM_IN_PLUS }
                    path { fill_rule: "evenodd", clip_rule: "evenodd", d: icons::S_ZOOM_LENS }
                }
            }
            span { style: "margin-top: 0.25rem; margin-bottom: 0.25rem; font-size: smaller;",
                "{100.0 * zoom}%"
            }
            button {
                id: "zoom-out",
                style: "margin-top: 0.25rem; margin-bottom: 0.5rem; text-align: center;",
                onclick: move |_| reader.zoom_by(-0.25),
                svg {
                    xmlns: "http://www.w3.org/2000/svg",
                    view_box: "0 0 20 20",
                    fill: "currentColor",
                    width: "20px",
                    height: "20px",
                    path { fill_rule: "evenodd", clip_rule: "evenodd", d: icons::S_ZOOM_LENS }
                    path { fill_rule: "evenodd", clip_rule: "evenodd", d: icons::S_ZOOM_OUT_MINUS }
                }
            }
        }
    }
}

#[component]
fn PageIndicator() -> Element {
    let mut reader = use_context::<ReaderState>();
    use_drop(move || {
        reader.indicator_span.set(None);
    });
    rsx! {
        div {
            style: "justify-content: center; align-items: center; position: fixed; left: 50%; right: 50%; bottom: 0; background-color: transparent; z-index: 50; padding-top: 0.5rem; padding-bottom: env(safe-area-inset-bottom); contain: layout style;",
            display: if (reader.is_bar_visible)() { "none" } else { "flex" },
            div { style: "border-radius: 10%; color: white; font-weight: bold; -webkit-text-fill-color: white; -webkit-text-stroke-width: 1px; -webkit-text-stroke-color: black;",
                span {
                    onmounted: move |e| {
                        if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                            el.set_text_content(Some(&(*reader.current_page.peek() + 1).to_string()));
                            reader.indicator_span.set(Some(el));
                        }
                    },
                }
                span { "/" }
                span { "{(reader.pages_len)()}" }
            }
        }
    }
}

#[component]
fn Navigation() -> Element {
    let reader = use_context::<ReaderState>();
    let direction = reader.settings.read().direction;
    let mut nav_listener = use_hook(|| CopyValue::new(None::<EventListenerGuard>));
    use_window_listener("keydown", move |e| {
        let Some(e) = e.dyn_ref::<web_sys::KeyboardEvent>() else {
            return;
        };
        let ltr = reader.settings.peek().direction == Direction::LeftToRight;
        match e.key().as_str() {
            "ArrowLeft" if ltr => reader.go_to_prev_page(),
            "ArrowLeft" => reader.go_to_next_page(),
            "ArrowRight" if ltr => reader.go_to_next_page(),
            "ArrowRight" => reader.go_to_prev_page(),
            " " => reader.toggle_bar(),
            _ => {}
        }
    });
    use_drop(move || {
        nav_listener.set(None);
    });
    rsx! {
        div {
            style: "display: flex; position: fixed; width: 100vw; height: 100vh; z-index: 10; cursor: pointer;",
            flex_direction: match direction {
                Direction::LeftToRight => "row-reverse",
                Direction::RightToLeft => "row",
            },
            onmounted: move |e| {
                let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() else {
                    return;
                };
                let guard = EventListenerGuard::new(
                    el.into(),
                    "click",
                    false,
                    false,
                    Box::new(move |ev: WebEvent| {
                        let Some(target) = ev.target() else { return };
                        let Some(id) = fast_dom::closest_attr(target.as_ref(), "div[id]", "id") else {
                            return;
                        };
                        match id.as_str() {
                            "next" => reader.go_to_next_page(),
                            "prev" => reader.go_to_prev_page(),
                            "hide-bar" => reader.toggle_bar(),
                            _ => {}
                        }
                    }),
                );
                nav_listener.set(Some(guard));
            },
            div { id: "next", style: "height: 100%; width: 33.3333%;" }
            div { id: "hide-bar", style: "height: 100%; width: 33.3333%;" }
            div { id: "prev", style: "height: 100%; width: 33.3333%;" }
        }
    }
}

const CHAPTER_BUTTON_STYLE: &str =
    "width: 100%; height: 5rem; border-width: 2px; border-style: dashed;";

struct EndObserver {
    observer: IntersectionObserver,
    _callback: Closure<dyn FnMut(js_sys::Array, IntersectionObserver)>,
}

impl Drop for EndObserver {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

#[component]
fn Continuous() -> Element {
    let mut reader = use_context::<ReaderState>();
    let mut end_observer = use_hook(|| CopyValue::new(None::<EndObserver>));
    let mut container = use_signal(|| None::<WebElement>);
    let mut sentinel = use_signal(|| None::<WebElement>);
    let mut listeners = use_hook(|| CopyValue::new(None::<PageListListeners>));

    use_window_listener("scroll", move |_| {
        if !reader.pages.peek().is_empty()
            && *reader.pages_loaded.peek() != ContinuousLoaded::Restored(scroll_y())
        {
            reader.pages_loaded.set(ContinuousLoaded::Scrolled);
        }
        reader.schedule_continuous_page_update(true);
    });
    use_window_listener("resize", move |_| reader.schedule_continuous_page_update(false));
    use_window_listener("keydown", move |e| {
        if e.dyn_ref::<web_sys::KeyboardEvent>()
            .is_some_and(|e| e.key() == " ")
        {
            e.prevent_default();
            reader.toggle_bar();
        }
    });

    // Mount or rebuild page nodes when the chapter changes.
    use_effect(move || {
        let _gen = (reader.pages_gen)();
        let Some(cont) = container.read().clone() else {
            return;
        };
        let Some(sent) = sentinel.read().clone() else {
            return;
        };
        {
            let mut dom = reader.continuous_dom.write();
            if let Some(old) = dom.nodes.take() {
                fast_dom::reader_clear(&old);
            }
            dom.src_set.clear();
        }
        let pages = reader.pages.peek();
        let len = pages.len();
        if len == 0 {
            return;
        }
        let settings = *reader.settings.peek();
        let zoom = *reader.zoom.peek();
        let (margin, max_width, object_fit, width, height) = continuous_style_parts(settings, zoom);
        let css = format!(
            "margin-left:auto;margin-right:auto;margin-top:{margin};margin-bottom:{margin};max-width:{max_width};object-fit:{object_fit};width:{width};height:{height};"
        );
        let nodes = fast_dom::reader_mount(&cont, Some(&sent), 0, len as u32, &css);
        let mut src_set = vec![false; len];
        let mut window = None;
        let current = *reader.current_page.peek();
        let win_start = current.saturating_sub(3);
        let win_end = current.saturating_add(4);
        let mut dim_idx = Vec::new();
        let mut dim_w = Vec::new();
        let mut dim_h = Vec::new();
        for (i, p) in pages.iter().enumerate() {
            if p.status == PageStatus::Error {
                fast_dom::reader_replace_error(&nodes, i as u32, 0, false, "", true);
            } else if p.status == PageStatus::Loaded
                && let Some((w, h)) = p.dimensions
                && w > 0
                && h > 0
            {
                dim_idx.push(i as u32);
                dim_w.push(w);
                dim_h.push(h);
            }
        }
        // Keeps the known geometry until each new image has loaded.
        if !dim_idx.is_empty() {
            fast_dom::reader_set_dims(&nodes, &dim_idx, &dim_w, &dim_h);
        }
        ensure_window_loaded(
            &pages,
            &nodes,
            &mut src_set,
            Some(&mut window),
            win_start,
            win_end,
        );
        reader.continuous_dom.set(ContinuousDom {
            nodes: Some(nodes),
            src_set,
            window,
            applied_style: Some((settings.fit, settings.padding, zoom)),
        });
        reader.schedule_continuous_page_update(false);
    });

    // Apply fit, padding, or zoom updates not already handled synchronously.
    use_effect(move || {
        let settings = *reader.settings.read();
        let zoom = (reader.zoom)();
        let moved = apply_continuous_style(&mut reader.continuous_dom.write(), settings, zoom);
        if moved {
            reader.schedule_continuous_page_update(false);
        }
    });

    use_drop(move || {
        listeners.set(None);
        end_observer.set(None);
        reader.continuous_dom.set(ContinuousDom::default());
        // Coming back from the paged mode opens the chapter at its page again.
        reader.pages_loaded.set(ContinuousLoaded::Initial);
        reader.viewport_update_pending.set(false);
        reader.viewport_update_dirty.set(false);
    });

    let info = reader.info.read();
    let (prev, next) = (info.prev, info.next);
    rsx! {
        div {
            id: "page-list",
            style: "display: flex; flex-direction: column;",
            onmounted: move |e| {
                let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() else {
                    return;
                };
                let l = PageListListeners::attach(
                    el.clone(),
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let idx = fast_dom::reader_event_idx(target.as_ref(), false);
                        if idx < 0 {
                            return;
                        }
                        let idx = idx as usize;
                        let dims = event_img_dims(&ev);
                        reader.record_loaded(idx, dims);
                        if let Some(nodes) = &reader.continuous_dom.peek().nodes {
                            fast_dom::reader_op(nodes, 1, idx as u32, "");
                        }
                        if *reader.pages_loaded.peek() != ContinuousLoaded::Scrolled {
                            reader.scroll_to_page(*reader.current_page.peek());
                        }
                        reader.schedule_continuous_page_update(false);
                    },
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let idx = fast_dom::reader_event_idx(target.as_ref(), false);
                        if idx < 0 {
                            return;
                        }
                        let idx = idx as usize;
                        reader.record_failed(idx);
                        if let Ok(mut dom) = reader.continuous_dom.try_write() {
                            if let Some(slot) = dom.src_set.get_mut(idx) {
                                *slot = false;
                            }
                            if let Some(nodes) = &dom.nodes {
                                fast_dom::reader_replace_error(nodes, idx as u32, 0, false, "", true);
                            }
                        }
                        reader.schedule_continuous_page_update(false);
                    },
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let retry = fast_dom::reader_event_idx(target.as_ref(), true);
                        if retry >= 0 {
                            let idx = retry as usize;
                            reader.reset_page_initial(idx);
                            let settings = *reader.settings.peek();
                            let zoom = *reader.zoom.peek();
                            let (margin, max_width, object_fit, width, height) =
                                continuous_style_parts(settings, zoom);
                            let css = format!(
                                "margin-left:auto;margin-right:auto;margin-top:{margin};margin-bottom:{margin};max-width:{max_width};object-fit:{object_fit};width:{width};height:{height};"
                            );
                            if let Ok(mut dom) = reader.continuous_dom.try_write() {
                                if let Some(slot) = dom.src_set.get_mut(idx) {
                                    *slot = false;
                                }
                                if let Some(nodes) = dom.nodes.clone() {
                                    fast_dom::reader_replace_img(&nodes, idx as u32, &css, true, true);
                                    let current = *reader.current_page.peek();
                                    let near_current = idx >= current.saturating_sub(3)
                                        && idx <= current.saturating_add(4);
                                    let on_screen = nodes
                                        .get(idx as u32)
                                        .dyn_ref::<WebElement>()
                                        .is_some_and(|el| {
                                            let r = el.get_bounding_client_rect();
                                            r.bottom() > 0.0 && r.top() < viewport_h()
                                        });
                                    if near_current || on_screen {
                                        let pages = reader.pages.peek();
                                        ensure_window_loaded(
                                            &pages,
                                            &nodes,
                                            &mut dom.src_set,
                                            None,
                                            idx,
                                            idx,
                                        );
                                        // Has the next viewport update drop the request
                                        // if the page is no longer near the viewport.
                                        let (start, end) = dom.window.unwrap_or((idx, idx));
                                        dom.window = Some((start.min(idx), end.max(idx)));
                                    }
                                }
                            }
                            reader.schedule_continuous_page_update(false);
                            return;
                        }
                        if fast_dom::reader_event_idx(target.as_ref(), false) >= 0
                            && target
                                .dyn_ref::<WebElement>()
                                .is_some_and(|el| el.tag_name() == "IMG")
                        {
                            reader.toggle_bar();
                        }
                    },
                );
                listeners.set(Some(l));
                container.set(Some(el));
            },
            button {
                style: "{CHAPTER_BUTTON_STYLE} margin-top: env(safe-area-inset-top);",
                disabled: prev.is_none(),
                onclick: move |_| {
                    if let Some(prev) = prev {
                        reader.load_chapter(prev, Nav::Prev);
                    }
                },
                if prev.is_some() { "Prev Chapter" } else { "No Prev Chapter" }
            }
            div {
                id: "chapter-end-sentinel",
                aria_hidden: "true",
                style: "width: 100%; height: 1px; flex-shrink: 0;",
                onmounted: move |e| {
                    let Ok(sent) = e.data().as_web_event().dyn_into::<WebElement>() else {
                        return;
                    };
                    let runtime = Runtime::current();
                    let callback = Closure::<dyn FnMut(js_sys::Array, IntersectionObserver)>::new(
                        move |entries: js_sys::Array, _| {
                            let _guard = RuntimeGuard::new(runtime.clone());
                            let intersecting = entries.iter().any(|entry| {
                                entry
                                    .dyn_into::<IntersectionObserverEntry>()
                                    .is_ok_and(|entry| entry.is_intersecting())
                            });
                            if intersecting {
                                reader.maybe_complete_chapter();
                            }
                        },
                    );
                    match IntersectionObserver::new(callback.as_ref().unchecked_ref()) {
                        Ok(observer) => {
                            observer.observe(&sent);
                            end_observer.set(Some(EndObserver { observer, _callback: callback }));
                        }
                        Err(err) => error!("failed to observe chapter end sentinel: {err:?}"),
                    }
                    sentinel.set(Some(sent));
                },
            }
            button {
                style: "{CHAPTER_BUTTON_STYLE} margin-bottom: env(safe-area-inset-bottom);",
                disabled: next.is_none(),
                onclick: move |_| {
                    if let Some(next) = next {
                        reader.load_chapter(next, Nav::Next);
                        window().scroll_to_with_x_and_y(0.0, 0.0);
                    }
                },
                if next.is_some() { "Next Chapter" } else { "No Next Chapter" }
            }
        }
    }
}

#[component]
fn Single() -> Element {
    let mut reader = use_context::<ReaderState>();
    let mut container = use_signal(|| None::<WebElement>);
    let mut listeners = use_hook(|| CopyValue::new(None::<PageListListeners>));
    let mut applied_style = use_hook(|| CopyValue::new(None::<(Fit, f64)>));

    use_effect(move || {
        let _gen = (reader.pages_gen)();
        let Some(cont) = container.read().clone() else {
            return;
        };
        let pages = reader.pages.peek();
        let len = pages.len();
        if len == 0 {
            cont.set_inner_html("");
            reader.paged_dom.set(PagedDom::default());
            return;
        }
        let fit = reader.settings.peek().fit;
        let zoom = *reader.zoom.peek();
        let (max_width, object_fit, width, height) = single_style_parts(fit, zoom);
        let css = format!(
            "margin-left:auto;margin-right:auto;max-width:{max_width};object-fit:{object_fit};width:{width};height:{height};display:none;"
        );
        let nodes = fast_dom::reader_mount(&cont, None, 1, len as u32, &css);
        applied_style.set(Some((fit, zoom)));
        let current = *reader.current_page.peek();
        let mut src_set = vec![false; len];
        let mut window = None;
        for (i, p) in pages.iter().enumerate() {
            if p.status == PageStatus::Error {
                fast_dom::reader_replace_error(&nodes, i as u32, 1, false, "", i == current);
            }
        }
        if current < len {
            let disp = if pages[current].status == PageStatus::Error {
                "flex"
            } else {
                ""
            };
            fast_dom::reader_op(&nodes, 2, current as u32, disp);
        }
        ensure_window_loaded(
            &pages,
            &nodes,
            &mut src_set,
            Some(&mut window),
            current.saturating_sub(2),
            current.saturating_add(3),
        );
        reader.paged_dom.set(PagedDom {
            nodes: Some(nodes),
            src_set,
            window,
            shown_single: (current < len).then_some(current),
            shown_double: None,
        });
    });

    use_effect(move || {
        let current = (reader.current_page)();
        let pages = reader.pages.peek();
        apply_single_page_now(&pages, &mut reader.paged_dom.write(), current);
    });

    use_effect(move || {
        let fit = reader.settings.read().fit;
        let zoom = (reader.zoom)();
        let next = (fit, zoom);
        if *applied_style.peek() == Some(next) || applied_style.peek().is_none() {
            return;
        }
        applied_style.set(Some(next));
        if let Some(nodes) = &reader.paged_dom.peek().nodes {
            let (max_width, object_fit, width, height) = single_style_parts(fit, zoom);
            fast_dom::reader_style(nodes, 1, "", &max_width, object_fit, &width, &height, -1, false);
        }
    });

    use_drop(move || {
        listeners.set(None);
        reader.paged_dom.set(PagedDom::default());
    });

    let zoom = (reader.zoom)();
    rsx! {
        div {
            id: "page-list",
            style: "display: flex; align-items: center; margin: auto;",
            width: "{100.0 * zoom}vw",
            height: "{100.0 * zoom}vh",
            onmounted: move |e| {
                let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() else {
                    return;
                };
                let l = PageListListeners::attach(
                    el.clone(),
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let idx = fast_dom::reader_event_idx(target.as_ref(), false);
                        if idx < 0 {
                            return;
                        }
                        reader.record_loaded(idx as usize, event_img_dims(&ev));
                    },
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let idx = fast_dom::reader_event_idx(target.as_ref(), false);
                        if idx < 0 {
                            return;
                        }
                        let idx = idx as usize;
                        reader.record_failed(idx);
                        let visible = *reader.current_page.peek() == idx;
                        if let Ok(mut d) = reader.paged_dom.try_write() {
                            if let Some(slot) = d.src_set.get_mut(idx) {
                                *slot = false;
                            }
                            if let Some(nodes) = &d.nodes {
                                fast_dom::reader_replace_error(
                                    nodes,
                                    idx as u32,
                                    1,
                                    false,
                                    "",
                                    visible,
                                );
                            }
                        }
                    },
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let retry = fast_dom::reader_event_idx(target.as_ref(), true);
                        if retry >= 0 {
                            let idx = retry as usize;
                            reader.reset_page_initial(idx);
                            let fit = reader.settings.peek().fit;
                            let zoom = *reader.zoom.peek();
                            let (max_width, object_fit, width, height) = single_style_parts(fit, zoom);
                            let visible = *reader.current_page.peek() == idx;
                            let disp = if visible { "" } else { "display:none;" };
                            let css = format!(
                                "margin-left:auto;margin-right:auto;max-width:{max_width};object-fit:{object_fit};width:{width};height:{height};{disp}"
                            );
                            if let Ok(mut d) = reader.paged_dom.try_write() {
                                if let Some(slot) = d.src_set.get_mut(idx) {
                                    *slot = false;
                                }
                                if let Some(nodes) = d.nodes.clone() {
                                    fast_dom::reader_replace_img(&nodes, idx as u32, &css, false, false);
                                    let current = *reader.current_page.peek();
                                    let pages = reader.pages.peek();
                                    ensure_window_loaded(
                                        &pages,
                                        &nodes,
                                        &mut d.src_set,
                                        None,
                                        current.saturating_sub(2),
                                        current.saturating_add(3),
                                    );
                                }
                            }
                        }
                    },
                );
                listeners.set(Some(l));
                container.set(Some(el));
            },
        }
    }
}

fn apply_double_visibility(
    nodes: &js_sys::Array,
    pages: &[Page],
    prev: Option<DoublePageLayout>,
    next: DoublePageLayout,
    fit: Fit,
) {
    let default_w = if fit == Fit::Height { "initial" } else { "50%" };
    let show_idx = |i: usize, full: bool| {
        if let Some(page) = pages.get(i) {
            let disp = if page.status == PageStatus::Error {
                "flex"
            } else {
                ""
            };
            fast_dom::reader_op(nodes, 2, i as u32, disp);
            if page.status != PageStatus::Error {
                let w = if full || fit == Fit::Height {
                    "initial"
                } else {
                    default_w
                };
                fast_dom::reader_op(nodes, 3, i as u32, w);
            }
        }
    };
    let is_vis_in = |layout: DoublePageLayout, i: usize| {
        i == layout.current_page || (layout.show_second && i == layout.current_page + 1)
    };
    if let Some(p) = prev {
        if !is_vis_in(next, p.current_page) && p.current_page < pages.len() {
            fast_dom::reader_op(nodes, 2, p.current_page as u32, "none");
            if p.current_is_landscape {
                fast_dom::reader_op(nodes, 3, p.current_page as u32, default_w);
            }
        }
        if p.show_second
            && !is_vis_in(next, p.current_page + 1)
            && p.current_page + 1 < pages.len()
        {
            fast_dom::reader_op(nodes, 2, (p.current_page + 1) as u32, "none");
        }
    }
    show_idx(next.current_page, next.current_is_landscape);
    if next.show_second {
        show_idx(next.current_page + 1, false);
    }
}

#[component]
fn Double() -> Element {
    let mut reader = use_context::<ReaderState>();
    let mut container = use_signal(|| None::<WebElement>);
    let mut listeners = use_hook(|| CopyValue::new(None::<PageListListeners>));
    let mut applied_fit = use_hook(|| CopyValue::new(None::<Fit>));

    use_effect(move || {
        let _gen = (reader.pages_gen)();
        let Some(cont) = container.read().clone() else {
            return;
        };
        let pages = reader.pages.peek();
        let len = pages.len();
        if len == 0 {
            cont.set_inner_html("");
            reader.paged_dom.set(PagedDom::default());
            return;
        }
        reader.update_double_page_layout();
        let layout = *reader.double_layout.peek();
        let fit = reader.settings.peek().fit;
        let (max_width, object_fit, height, default_width) = double_style_parts(fit);
        let css = format!(
            "margin-left:auto;margin-right:auto;max-width:{max_width};object-fit:{object_fit};height:{height};width:{default_width};display:none;"
        );
        let nodes = fast_dom::reader_mount(&cont, None, 2, len as u32, &css);
        applied_fit.set(Some(fit));
        let mut src_set = vec![false; len];
        let mut window = None;
        for (i, p) in pages.iter().enumerate() {
            if p.status == PageStatus::Error {
                let vis = i == layout.current_page
                    || (layout.show_second && i == layout.current_page + 1);
                fast_dom::reader_replace_error(
                    &nodes,
                    i as u32,
                    2,
                    fit == Fit::Height,
                    height,
                    vis,
                );
            }
        }
        apply_double_visibility(&nodes, &pages, None, layout, fit);
        let current = *reader.current_page.peek();
        ensure_window_loaded(
            &pages,
            &nodes,
            &mut src_set,
            Some(&mut window),
            current.saturating_sub(2),
            current.saturating_add(4),
        );
        reader.paged_dom.set(PagedDom {
            nodes: Some(nodes),
            src_set,
            window,
            shown_single: None,
            shown_double: Some(layout),
        });
    });

    use_effect(move || {
        let layout = (reader.double_layout)();
        let current = (reader.current_page)();
        let mut d = reader.paged_dom.write();
        let Some(nodes) = d.nodes.clone() else {
            return;
        };
        let pages = reader.pages.peek();
        let fit = reader.settings.peek().fit;
        if d.shown_double != Some(layout) {
            apply_double_visibility(&nodes, &pages, d.shown_double, layout, fit);
            d.shown_double = Some(layout);
        }
        let PagedDom {
            src_set, window, ..
        } = &mut *d;
        ensure_window_loaded(
            &pages,
            &nodes,
            src_set,
            Some(window),
            current.saturating_sub(2),
            current.saturating_add(4),
        );
    });

    use_effect(move || {
        let fit = reader.settings.read().fit;
        if *applied_fit.peek() == Some(fit) || applied_fit.peek().is_none() {
            return;
        }
        applied_fit.set(Some(fit));
        if let Some(nodes) = &reader.paged_dom.peek().nodes {
            let (max_width, object_fit, height, default_width) = double_style_parts(fit);
            let layout = *reader.double_layout.peek();
            let full_idx = if layout.current_is_landscape {
                layout.current_page as i32
            } else {
                -1
            };
            fast_dom::reader_style(
                nodes,
                2,
                "",
                max_width,
                object_fit,
                default_width,
                height,
                full_idx,
                fit == Fit::Height,
            );
        }
    });

    use_drop(move || {
        listeners.set(None);
        reader.paged_dom.set(PagedDom::default());
    });

    let zoom = (reader.zoom)();
    let direction = reader.settings.read().direction;
    rsx! {
        div {
            id: "page-list",
            style: "display: flex; margin: auto; align-items: center;",
            width: "{100.0 * zoom}vw",
            height: "{100.0 * zoom}vh",
            flex_direction: match direction {
                Direction::LeftToRight => "row",
                Direction::RightToLeft => "row-reverse",
            },
            onmounted: move |e| {
                let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() else {
                    return;
                };
                let l = PageListListeners::attach(
                    el.clone(),
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let idx = fast_dom::reader_event_idx(target.as_ref(), false);
                        if idx < 0 {
                            return;
                        }
                        reader.record_loaded(idx as usize, event_img_dims(&ev));
                        reader.update_double_page_layout();
                    },
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let idx = fast_dom::reader_event_idx(target.as_ref(), false);
                        if idx < 0 {
                            return;
                        }
                        let idx = idx as usize;
                        reader.record_failed(idx);
                        reader.update_double_page_layout();
                        let layout = *reader.double_layout.peek();
                        let vis = idx == layout.current_page
                            || (layout.show_second && idx == layout.current_page + 1);
                        let fit = reader.settings.peek().fit;
                        let (_, _, height, _) = double_style_parts(fit);
                        if let Ok(mut d) = reader.paged_dom.try_write() {
                            if let Some(slot) = d.src_set.get_mut(idx) {
                                *slot = false;
                            }
                            if let Some(nodes) = &d.nodes {
                                fast_dom::reader_replace_error(
                                    nodes,
                                    idx as u32,
                                    2,
                                    fit == Fit::Height,
                                    height,
                                    vis,
                                );
                            }
                        }
                    },
                    move |ev| {
                        let Some(target) = ev.target() else { return };
                        let retry = fast_dom::reader_event_idx(target.as_ref(), true);
                        if retry >= 0 {
                            let idx = retry as usize;
                            reader.reset_page_initial(idx);
                            reader.update_double_page_layout();
                            let layout = *reader.double_layout.peek();
                            let vis = idx == layout.current_page
                                || (layout.show_second && idx == layout.current_page + 1);
                            let fit = reader.settings.peek().fit;
                            let (max_width, object_fit, height, default_width) =
                                double_style_parts(fit);
                            let full = idx == layout.current_page && layout.current_is_landscape;
                            let w = if full || fit == Fit::Height {
                                "initial"
                            } else {
                                default_width
                            };
                            let disp = if vis { "" } else { "display:none;" };
                            let css = format!(
                                "margin-left:auto;margin-right:auto;max-width:{max_width};object-fit:{object_fit};height:{height};width:{w};{disp}"
                            );
                            if let Ok(mut d) = reader.paged_dom.try_write() {
                                if let Some(slot) = d.src_set.get_mut(idx) {
                                    *slot = false;
                                }
                                if let Some(nodes) = d.nodes.clone() {
                                    fast_dom::reader_replace_img(
                                        &nodes,
                                        idx as u32,
                                        &css,
                                        true,
                                        false,
                                    );
                                    let current = *reader.current_page.peek();
                                    let pages = reader.pages.peek();
                                    ensure_window_loaded(
                                        &pages,
                                        &nodes,
                                        &mut d.src_set,
                                        None,
                                        current.saturating_sub(2),
                                        current.saturating_add(4),
                                    );
                                }
                            }
                        }
                    },
                );
                listeners.set(Some(l));
                container.set(Some(el));
            },
        }
    }
}
