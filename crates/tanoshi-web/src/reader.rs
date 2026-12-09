//! The chapter reader: continuous (vertical scroll) or paged, with single or
//! double page spreads. Each page is its own component with its own status
//! signal, so loading one image only rerenders that page.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::core::{Runtime, RuntimeGuard, ScopeId, Task, current_scope_id};
use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{HtmlImageElement, IntersectionObserver, IntersectionObserverEntry};

use crate::common::{
    Background, Direction, DisplayMode, Fit, ReaderMode, ReaderSettings, ReaderSettingsSheet,
    Spinner, icons, snackbar,
};
use crate::query;
use crate::utils::{
    SetNeq, body, document, format_number_title, go_back, is_pending, proxied_image_url,
    replace_url, report, request_animation_frame, use_window_listener, use_window_listener_with,
    window,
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
    Loaded,
    Scrolled,
}

/// A page of the chapter. The pages are a store, so each page component
/// subscribes to its own status alone, and loading one image rerenders only
/// that page.
#[derive(Clone, PartialEq, Store)]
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

/// Where the viewport center was in the current page, as a ratio of its
/// height, so zooming keeps the same spot centered.
#[derive(Clone, Copy)]
struct ZoomAnchor {
    page_index: usize,
    center_ratio: f64,
}

/// Reader state shared by its parts through context.
#[derive(Clone, Copy)]
struct ReaderState {
    scope: ScopeId,
    /// The chapter to load and how it was reached; the reader's chapter
    /// resource reloads whenever it is set.
    target: Signal<(i64, Nav)>,
    chapter_id: Signal<i64>,
    manga_id: Signal<i64>,
    info: Signal<ChapterInfo>,
    /// Read its length with `len()`, which only tracks pages being replaced;
    /// `read()` would also rerun on every page's status change.
    pages: Store<Vec<Page>>,
    current_page: Signal<usize>,
    /// First and last page in the viewport, in continuous mode.
    visible_pages: Signal<Option<(usize, usize)>>,
    settings: Signal<ReaderSettings>,
    /// `settings.display_mode` with Auto resolved for the window size.
    display_mode: Signal<DisplayMode>,
    double_layout: Signal<DoublePageLayout>,
    zoom: Signal<f64>,
    is_bar_visible: Signal<bool>,
    show_settings: Signal<bool>,
    pages_loaded: CopyValue<ContinuousLoaded>,
    viewport_update_pending: CopyValue<bool>,
    is_zooming: CopyValue<bool>,
    completion_sent: CopyValue<bool>,
    /// The debounced progress update.
    progress_task: CopyValue<Option<Task>>,
    /// Set when a chapter opens, so the progress effect's record of the
    /// opened page knows it is not a page turn and does not complete it.
    opened: CopyValue<bool>,
    /// Whether the chapter was read when it opened. Completing it again
    /// would only set trackers back to it, since the server keeps a chapter
    /// complete once it is.
    already_read: CopyValue<bool>,
    /// Whether the current page was reached by a page turn, not by opening
    /// the chapter.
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

fn page_element(index: usize) -> Option<web_sys::Element> {
    document().get_element_by_id(&index.to_string())
}

/// The top of the page before `page`, which is where scrolling to `page`
/// lands; page 0 has nothing before it.
fn scroll_to_page(page: usize) {
    let top = page
        .checked_sub(1)
        .and_then(page_element)
        .and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok())
        .map(|el| el.offset_top() as f64)
        .unwrap_or_default();
    window().scroll_to_with_x_and_y(0.0, top);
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

    fn cancel_progress(mut self) {
        if let Some(task) = self.progress_task.take() {
            task.cancel();
        }
    }

    fn load_chapter(mut self, chapter_id: i64, nav: Nav) {
        self.cancel_progress();
        self.completion_sent.set(false);
        self.chapter_id.set_neq(chapter_id);
        self.pages.set(Vec::new());
        self.visible_pages.set_neq(None);
        self.pages_loaded.set(ContinuousLoaded::Initial);
        self.target.set((chapter_id, nav));
    }

    /// Fetches `chapter_id` and shows it, run by the chapter resource. Only
    /// peeks at signals, since reads in a resource would restart it.
    async fn fetch_chapter(mut self, chapter_id: i64, nav: Nav) {
        let current_page = *self.current_page.peek();
        let Some((result, progress_failed)) = report(query::fetch_chapter(chapter_id).await, "")
        else {
            return;
        };
        // Loaded for a new manga only: moving to another chapter keeps
        // settings changed in the sheet without saving.
        let settings = if *self.manga_id.peek() != result.manga.id {
            let settings = ReaderSettings::load(result.manga.id);
            self.settings.set(settings);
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
        // A `#page` past the end opens the last page, not the spread before it.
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
        let double = settings.reader_mode == ReaderMode::Paged
            && settings.display_mode.get() == DisplayMode::Double;
        let page = match nav {
            // Spreads start on even pages.
            Nav::None if double && !past_end => current_page - current_page % 2,
            Nav::None => current_page,
            Nav::Prev if double && len.is_multiple_of(2) => len.saturating_sub(2),
            Nav::Prev => len.saturating_sub(1),
            Nav::Next => 0,
        };
        // Unknown when the lookup failed, and completing a read chapter
        // again would set trackers back to it, so it is taken as read.
        if progress_failed {
            warn!("read progress of chapter {chapter_id} failed to load");
        }
        self.already_read
            .set(progress_failed || result.read_progress.is_some_and(|p| p.is_complete));
        // Set even when unchanged, so the progress effect records the
        // opened page.
        self.opened.set(true);
        self.current_page.set(page);
        self.pages_loaded.set(ContinuousLoaded::Initial);
        replace_url(&format!("/chapter/{chapter_id}#{}", page + 1));
    }

    /// The status of page `index`, subscribing to it; `None` once the page
    /// is gone.
    fn page_status(self, index: usize) -> Option<PageStatus> {
        self.pages
            .get_unchecked(index)
            .status()
            .try_read()
            .ok()
            .map(|status| *status)
    }

    /// Page `index`'s image URL, `None` once the page is gone.
    fn page_url(self, index: usize) -> Option<Rc<str>> {
        self.pages
            .get_unchecked(index)
            .url()
            .try_peek()
            .ok()
            .map(|url| url.clone())
    }

    fn set_page_status(self, index: usize, status: PageStatus) {
        let mut current = self.pages.get_unchecked(index).status();
        if current.try_peek().is_ok_and(|current| *current != status) {
            current.set(status);
        }
    }

    fn update_page_read(mut self, page: usize) {
        let opened = self.opened.take();
        let pages_len = self.pages.peek().len();
        if pages_len == 0 {
            return;
        }
        self.page_turned.set(!opened);
        let paged = !self.is_continuous();
        // The last spread shows the last page too, once the reader has
        // turned to it. A chapter that opens on its last page completes when
        // the reader turns past it (`go_to_next_page`).
        let page = if !opened && self.spread_shows_last_page(page) {
            page + 1
        } else {
            page
        };
        let is_complete = paged && !opened && !*self.already_read.peek() && page + 1 == pages_len;
        let chapter_id = *self.chapter_id.peek();
        replace_url(&format!("/chapter/{chapter_id}#{}", page + 1));
        if *self.completion_sent.peek() {
            return;
        }
        self.cancel_progress();
        let task = self.spawn(async move {
            TimeoutFuture::new(500).await;
            self.progress_task.set(None);
            // The same path as turning past the end, so the chapter
            // completes once.
            if is_complete {
                self.complete_chapter();
                return;
            }
            // Not cancelled by the next page turn once it is sent.
            spawn_forever(async move {
                report(
                    query::update_page_read_at(chapter_id, page as i64, false).await,
                    "",
                );
            });
        });
        self.progress_task.set(Some(task));
    }

    /// Whether the double page spread at `page` shows the last page as its
    /// second: not when either page is landscape, which shows alone.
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
        let sentinel_in_view = document()
            .get_element_by_id("chapter-end-sentinel")
            .is_some_and(|sentinel| {
                let rect = sentinel.get_bounding_client_rect();
                rect.top() < viewport_h() && rect.bottom() > 0.0
            });
        if self.is_continuous() && last_loaded && sentinel_in_view {
            self.complete_chapter();
        }
    }

    fn complete_chapter(mut self) {
        let Some(page) = self.pages.peek().len().checked_sub(1) else {
            return;
        };
        if *self.completion_sent.peek() || *self.already_read.peek() {
            return;
        }
        let chapter_id = *self.chapter_id.peek();
        self.completion_sent.set(true);
        // A pending debounced update must not overwrite completion.
        self.cancel_progress();
        replace_url(&format!("/chapter/{chapter_id}#{}", page + 1));
        spawn_forever(async move {
            if let Err(err) = query::update_page_read_at(chapter_id, page as i64, true).await {
                // The reader may have closed while the request was in flight.
                if self.chapter_id.try_peek().is_ok_and(|id| *id == chapter_id) {
                    self.completion_sent.set(false);
                }
                snackbar::show(format!("{err}"));
            }
        });
    }

    fn update_continuous_page(mut self) {
        if *self.is_zooming.peek() || !self.is_continuous() {
            return;
        }
        // Let the first image load restore a bookmarked page before probing.
        if *self.pages_loaded.peek() == ContinuousLoaded::Initial && *self.current_page.peek() > 0 {
            return;
        }
        let pages_len = self.pages.peek().len();
        if pages_len == 0 {
            return;
        }
        // Page tops are ordered, so binary search instead of measuring every
        // page after each image load.
        let viewport_h = viewport_h();
        let page_at_y = |y: f64| {
            let (mut start, mut end) = (0, pages_len);
            while start < end {
                let index = start + (end - start) / 2;
                if page_element(index).is_some_and(|el| el.get_bounding_client_rect().top() <= y) {
                    start = index + 1;
                } else {
                    end = index;
                }
            }
            start.saturating_sub(1)
        };
        let page_no = page_at_y(viewport_h / 2.0);
        // Several short pages can be visible at once.
        self.visible_pages
            .set_neq(Some((page_at_y(0.0), page_at_y(viewport_h))));
        self.maybe_complete_chapter();
        let is_last_page = pages_len == *self.current_page.peek() + 1;
        if !(is_last_page && page_no == 0) {
            self.current_page.set_neq(page_no);
        }
    }

    fn schedule_continuous_page_update(mut self) {
        if *self.viewport_update_pending.peek() {
            return;
        }
        self.viewport_update_pending.set(true);
        request_animation_frame(move || {
            // `try_write` fails once the reader has closed.
            let pending = self
                .viewport_update_pending
                .try_write()
                .is_ok_and(|mut pending| std::mem::take(&mut *pending));
            if pending {
                self.update_continuous_page();
            }
        });
    }

    /// Zooms by `delta`, down to 25%. The zoom is read in its own statement:
    /// a `peek` guard still alive at `zoom.set` panics (already borrowed).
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
        // After the resized pages are laid out.
        request_animation_frame(move || {
            // The reader may have closed since the zoom.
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
            self.schedule_continuous_page_update();
        });
    }

    /// Nothing subscribes to the dimensions, so this rerenders nothing.
    fn record_page_dimensions(self, index: usize, dimensions: Option<(u32, u32)>) {
        if let Ok(mut slot) = self.pages.get_unchecked(index).dimensions().try_write() {
            *slot = dimensions;
        }
    }

    fn page_loaded(self, index: usize, element: CopyValue<Option<HtmlImageElement>>) {
        let size = element
            .peek()
            .as_ref()
            .map(|img| (img.natural_width(), img.natural_height()));
        self.record_page_dimensions(index, size);
        self.set_page_status(index, PageStatus::Loaded);
    }

    fn page_failed(self, index: usize) {
        error!("error loading image for page {index}");
        self.set_page_status(index, PageStatus::Error);
        self.record_page_dimensions(index, None);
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
        // The last page's size arrived after a page turn to the last
        // spread, and puts it in the spread.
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

    fn go_to_next_page(mut self) {
        if let Some(page) = self.next_page() {
            self.current_page.set_neq(page);
            return;
        }
        // Turning past the end completes a chapter that opened on its last
        // page or spread, which had no page turn to complete it.
        if !self.is_continuous() {
            self.complete_chapter();
        }
        let next = self.info.peek().next;
        if let Some(next) = next {
            self.load_chapter(next, Nav::Next);
        }
    }

    fn go_to_prev_page(mut self) {
        if let Some(page) = self.prev_page() {
            self.current_page.set_neq(page);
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
    // Turning pages and chapters only replaces the URL, so a new key means
    // the reader was navigated to.
    rsx! {
        ReaderPage { key: "{chapter_id}", chapter_id, page: (page.max(1) - 1) as usize }
    }
}

#[component]
fn ReaderPage(chapter_id: i64, page: usize) -> Element {
    let reader = use_context_provider(|| ReaderState {
        scope: current_scope_id(),
        target: Signal::new((chapter_id, Nav::None)),
        chapter_id: Signal::new(chapter_id),
        manga_id: Signal::new(0),
        info: Signal::new(ChapterInfo::default()),
        pages: Store::new(Vec::new()),
        current_page: Signal::new(page),
        visible_pages: Signal::new(None),
        settings: Signal::new(ReaderSettings::load(0)),
        display_mode: Signal::new(DisplayMode::Single),
        double_layout: Signal::new(DoublePageLayout::default()),
        zoom: Signal::new(1.0),
        is_bar_visible: Signal::new(true),
        show_settings: Signal::new(false),
        pages_loaded: CopyValue::new(ContinuousLoaded::Initial),
        viewport_update_pending: CopyValue::new(false),
        is_zooming: CopyValue::new(false),
        completion_sent: CopyValue::new(false),
        progress_task: CopyValue::new(None),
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
    // Auto display follows the window's orientation.
    use_effect(move || {
        resized();
        let mut display_mode = reader.display_mode;
        display_mode.set_neq(reader.settings.read().display_mode.get());
    });
    use_effect(move || {
        let page = (reader.current_page)();
        reader.update_page_read(page);
        let mut is_bar_visible = reader.is_bar_visible;
        is_bar_visible.set_neq(false);
    });
    use_effect(move || {
        (reader.current_page)();
        (reader.display_mode)();
        reader.settings.read();
        reader.pages.len();
        reader.update_double_page_layout();
    });
    use_effect(move || {
        let color = match reader.settings.read().background {
            Background::White => "white",
            Background::Black => "black",
        };
        let _ = body().style().set_property("background-color", color);
    });
    use_drop(move || {
        reader.cancel_progress();
        let _ = body()
            .style()
            .set_property("background-color", "var(--background-color)");
    });

    let reader_mode = reader.settings.read().reader_mode;
    rsx! {
        div {
            id: "this",
            // No context menu, so a long press on mobile doesn't offer to
            // save the image.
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
    let settings = *reader.settings.read();
    let info = reader.info.read();
    let (prev, next) = (info.prev, info.next);
    let len = reader.pages.len();
    let current = (reader.current_page)();
    // Paged right to left reads the other way, so the arrows swap.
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
                                scroll_to_page(page);
                            }
                            reader.current_page.set(page);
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
    let reader = use_context::<ReaderState>();
    rsx! {
        div {
            style: "justify-content: center; align-items: center; position: fixed; left: 50%; right: 50%; bottom: 0; background-color: transparent; z-index: 50; padding-top: 0.5rem; padding-bottom: env(safe-area-inset-bottom);",
            display: if (reader.is_bar_visible)() { "none" } else { "flex" },
            div { style: "border-radius: 10%; color: white; font-weight: bold; -webkit-text-fill-color: white; -webkit-text-stroke-width: 1px; -webkit-text-stroke-color: black;",
                span { "{(reader.current_page)() + 1}" }
                span { "/" }
                span { "{reader.pages.len()}" }
            }
        }
    }
}

/// Tap zones over the paged view, and the arrow keys.
#[component]
fn Navigation() -> Element {
    let reader = use_context::<ReaderState>();
    let direction = reader.settings.read().direction;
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
    rsx! {
        div {
            style: "display: flex; position: fixed; width: 100vw; height: 100vh; z-index: 10; cursor: pointer;",
            flex_direction: match direction {
                Direction::LeftToRight => "row-reverse",
                Direction::RightToLeft => "row",
            },
            div {
                id: "next",
                style: "height: 100%; width: 33.3333%;",
                onclick: move |_| reader.go_to_next_page(),
            }
            div {
                id: "hide-bar",
                style: "height: 100%; width: 33.3333%;",
                onclick: move |_| reader.toggle_bar(),
            }
            div {
                id: "prev",
                style: "height: 100%; width: 33.3333%;",
                onclick: move |_| reader.go_to_prev_page(),
            }
        }
    }
}

const CHAPTER_BUTTON_STYLE: &str =
    "width: 100%; height: 5rem; border-width: 2px; border-style: dashed;";

/// Marks the chapter complete when its end scrolls into view.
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

    use_window_listener_with("scroll", true, move |_| {
        // A real scroll supersedes restoring the bookmarked page.
        if !reader.pages.peek().is_empty()
            && *reader.pages_loaded.peek() == ContinuousLoaded::Initial
        {
            reader.pages_loaded.set(ContinuousLoaded::Scrolled);
        }
        reader.schedule_continuous_page_update();
    });
    use_window_listener("resize", move |_| reader.schedule_continuous_page_update());
    use_window_listener("keydown", move |e| {
        if e.dyn_ref::<web_sys::KeyboardEvent>()
            .is_some_and(|e| e.key() == " ")
        {
            e.prevent_default();
            reader.toggle_bar();
        }
    });
    // After mount, and whenever the page sizes change.
    use_effect(move || {
        let _ = (reader.settings.read().fit, (reader.zoom)());
        reader.schedule_continuous_page_update();
    });
    use_drop(move || {
        end_observer.set(None);
        reader.viewport_update_pending.set(false);
        reader.visible_pages.set(None);
    });

    let info = reader.info.read();
    let (prev, next) = (info.prev, info.next);
    let chapter_id = (reader.chapter_id)();
    let len = reader.pages.len();
    rsx! {
        div { id: "page-list", style: "display: flex; flex-direction: column;",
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
            for index in 0..len {
                ContinuousPage { key: "{chapter_id}-{index}", index }
            }
            div {
                id: "chapter-end-sentinel",
                aria_hidden: "true",
                style: "width: 100%; height: 1px; flex-shrink: 0;",
                onmounted: move |e| {
                    let Ok(sentinel) = e.data().as_web_event().dyn_into::<web_sys::Element>() else {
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
                            observer.observe(&sentinel);
                            end_observer.set(Some(EndObserver { observer, _callback: callback }));
                        }
                        Err(err) => error!("failed to observe chapter end sentinel: {err:?}"),
                    }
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

/// The image's natural size, from the element kept by `onmounted`: in
/// 0.8.0-alpha.4 the load event can't be downcast to a web_sys event.
fn keep_element(mut element: CopyValue<Option<HtmlImageElement>>, e: Event<MountedData>) {
    element.set(e.data().as_web_event().dyn_into::<HtmlImageElement>().ok());
}

#[component]
fn ContinuousPage(index: usize) -> Element {
    let mut reader = use_context::<ReaderState>();
    let status = move || reader.page_status(index).unwrap_or(PageStatus::Initial);
    let element = use_hook(|| CopyValue::new(None::<HtmlImageElement>));
    // Only pages near the viewport load, but loaded ones stay.
    let in_window = use_memo(move || {
        let current = (reader.current_page)();
        let (first, last) = (reader.visible_pages)().unwrap_or((current, current));
        (index >= first.saturating_sub(3) && index <= last.saturating_add(4))
            || status() == PageStatus::Loaded
    });

    if status() == PageStatus::Error {
        return rsx! {
            div { id: "{index}", style: "display: flex; height: calc(100vw * 1.59);",
                button {
                    style: "margin: auto",
                    onclick: move |_| {
                        reader.set_page_status(index, PageStatus::Initial);
                        reader.schedule_continuous_page_update();
                    },
                    "Retry"
                }
            }
        };
    }

    let settings = reader.settings.read();
    let zoom = (reader.zoom)();
    let margin = if settings.padding { "0.25rem" } else { "0" };
    let (max_width, width, height) = match settings.fit {
        Fit::Height => ("none".to_string(), "initial".to_string(), format!("{}vh", 100.0 * zoom)),
        _ => (format!("{}px", 768.0 * zoom), format!("{}vw", 100.0 * zoom), "auto".to_string()),
    };
    let object_fit = if settings.fit == Fit::All { "contain" } else { "initial" };

    let Some(url) = reader.page_url(index) else {
        return rsx! {};
    };
    rsx! {
        img {
            id: "{index}",
            class: if status() == PageStatus::Initial { "continuous-image-loading" },
            // `width` and `height` are attributes on img, so sizes go in the
            // style string, which sets every property each time: a changed
            // style string merges with the old one rather than replacing it.
            style: "margin-left: auto; margin-right: auto; margin-top: {margin}; margin-bottom: {margin}; max-width: {max_width}; object-fit: {object_fit}; width: {width}; height: {height};",
            src: if in_window() { "{url}" },
            onmounted: move |e| keep_element(element, e),
            onload: move |_| {
                reader.page_loaded(index, element);
                if *reader.pages_loaded.peek() == ContinuousLoaded::Initial {
                    reader.pages_loaded.set(ContinuousLoaded::Loaded);
                    let page = *reader.current_page.peek();
                    if page > 0 {
                        scroll_to_page(page);
                        reader.pages_loaded.set(ContinuousLoaded::Scrolled);
                    }
                }
                reader.schedule_continuous_page_update();
            },
            onerror: move |_| {
                reader.page_failed(index);
                reader.schedule_continuous_page_update();
            },
            onclick: move |_| reader.toggle_bar(),
        }
    }
}

#[component]
fn Single() -> Element {
    let reader = use_context::<ReaderState>();
    let zoom = (reader.zoom)();
    let chapter_id = (reader.chapter_id)();
    let len = reader.pages.len();
    rsx! {
        div {
            id: "page-list",
            style: "display: flex; align-items: center; margin: auto;",
            width: "{100.0 * zoom}vw",
            height: "{100.0 * zoom}vh",
            for index in 0..len {
                SinglePage { key: "{chapter_id}-{index}", index }
            }
        }
    }
}

#[component]
fn SinglePage(index: usize) -> Element {
    let reader = use_context::<ReaderState>();
    let status = move || reader.page_status(index).unwrap_or(PageStatus::Initial);
    let element = use_hook(|| CopyValue::new(None::<HtmlImageElement>));
    // A memo per page: SetCompare, the O(1) alternative, is broken in
    // 0.8.0-alpha.4 (new subscribers start out false, and dropping them
    // panics).
    let is_current = use_memo(move || (reader.current_page)() == index);
    let in_window = use_memo(move || {
        let current = (reader.current_page)();
        (index >= current.saturating_sub(2) && index <= current.saturating_add(3))
            || status() == PageStatus::Loaded
    });

    if status() == PageStatus::Error {
        return rsx! {
            div {
                id: "{index}",
                style: "height: 100vh; width: 100vw;",
                display: if is_current() { "flex" } else { "none" },
                button {
                    style: "margin: auto; z-index: 20;",
                    onclick: move |_| reader.set_page_status(index, PageStatus::Initial),
                    "Retry"
                }
            }
        };
    }

    let fit = reader.settings.read().fit;
    let zoom = (reader.zoom)();
    let max_width = if fit == Fit::Height { "none".to_string() } else { format!("{}%", 100.0 * zoom) };
    let object_fit = if fit == Fit::All { "contain" } else { "initial" };
    let width = if fit == Fit::Height { "initial".to_string() } else { format!("{}vw", 100.0 * zoom) };
    let height = if fit == Fit::Width { "initial".to_string() } else { format!("{}vh", 100.0 * zoom) };
    let Some(url) = reader.page_url(index) else {
        return rsx! {};
    };
    rsx! {
        img {
            style: "margin-left: auto; margin-right: auto; max-width: {max_width}; object-fit: {object_fit}; width: {width}; height: {height};",
            display: if !is_current() { "none" },
            src: if in_window() { "{url}" },
            onmounted: move |e| keep_element(element, e),
            onload: move |_| reader.page_loaded(index, element),
            onerror: move |_| reader.page_failed(index),
        }
    }
}

#[component]
fn Double() -> Element {
    let reader = use_context::<ReaderState>();
    let zoom = (reader.zoom)();
    let direction = reader.settings.read().direction;
    let chapter_id = (reader.chapter_id)();
    let len = reader.pages.len();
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
            for index in 0..len {
                DoublePage { key: "{chapter_id}-{index}", index }
            }
        }
    }
}

#[component]
fn DoublePage(index: usize) -> Element {
    let reader = use_context::<ReaderState>();
    let status = move || reader.page_status(index).unwrap_or(PageStatus::Initial);
    let element = use_hook(|| CopyValue::new(None::<HtmlImageElement>));
    let visible = use_memo(move || {
        let layout = (reader.double_layout)();
        index == layout.current_page || (layout.show_second && index == layout.current_page + 1)
    });
    let full_width = use_memo(move || {
        let layout = (reader.double_layout)();
        index == layout.current_page && layout.current_is_landscape
    });
    let in_window = use_memo(move || {
        let current = (reader.current_page)();
        (index >= current.saturating_sub(2) && index <= current.saturating_add(4))
            || status() == PageStatus::Loaded
    });
    let fit = reader.settings.read().fit;
    let height = if fit == Fit::Width { "initial" } else { "100%" };

    let max_width = if fit == Fit::Height { "none" } else { "100%" };
    let object_fit = if fit == Fit::All { "contain" } else { "initial" };
    let width = if full_width() || fit == Fit::Height { "initial" } else { "50%" };

    if status() == PageStatus::Error {
        return rsx! {
            div {
                id: "{index}",
                width: if fit == Fit::Height { "none" } else { "100%" },
                height,
                display: if visible() { "flex" } else { "none" },
                button {
                    style: "margin: auto; z-index: 20;",
                    onclick: move |_| {
                        reader.set_page_status(index, PageStatus::Initial);
                        reader.update_double_page_layout();
                    },
                    "Retry"
                }
            }
        };
    }

    let Some(url) = reader.page_url(index) else {
        return rsx! {};
    };
    rsx! {
        img {
            id: "{index}",
            style: "margin-left: auto; margin-right: auto; max-width: {max_width}; object-fit: {object_fit}; height: {height}; width: {width};",
            display: if !visible() { "none" },
            src: if in_window() { "{url}" },
            onmounted: move |e| keep_element(element, e),
            onload: move |_| {
                reader.page_loaded(index, element);
                reader.update_double_page_layout();
            },
            onerror: move |_| {
                reader.page_failed(index);
                reader.update_double_page_layout();
            },
        }
    }
}
