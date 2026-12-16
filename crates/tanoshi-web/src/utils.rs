use std::future::Future;

use dioxus::core::{Runtime, RuntimeGuard, spawn_forever};
use dioxus::prelude::*;
use wasm_bindgen::prelude::*;
use web_sys::{Document, History, HtmlElement, Storage, Window};

use crate::route::Route;

thread_local! {
    static WINDOW: Window = web_sys::window().unwrap_throw();
    static DOCUMENT: Document = WINDOW.with(|w| w.document().unwrap_throw());
    static BODY: HtmlElement = DOCUMENT.with(|d| d.body().unwrap_throw());
    static LOCAL_STORAGE: Storage = WINDOW.with(|w| w.local_storage().unwrap_throw().unwrap_throw());
    static HISTORY: History = WINDOW.with(|w| w.history().unwrap_throw());
    static IMAGE_PROXY_HOST: std::cell::RefCell<String> = std::cell::RefCell::new("/image".to_string());
    static GRAPHQL_HOST: std::cell::RefCell<String> = std::cell::RefCell::new("/graphql".to_string());
    static GRAPHQL_WS_HOST: std::cell::RefCell<String> = std::cell::RefCell::new("/ws".to_string());
    static IS_TAURI: std::cell::RefCell<bool> = const { std::cell::RefCell::new(false) };
}

/// Runs `fut` to completion even if the component that started it goes away,
/// and returns a future for its output. Writes that have to reach the server
/// go through this: awaiting the result can be cancelled (a newer
/// `use_action` call, the component unmounting) without cancelling the
/// request itself, which would abort it (see `query::post_json`).
pub fn detach<T: 'static>(fut: impl Future<Output = T> + 'static) -> impl Future<Output = T> {
    let (tx, rx) = futures::channel::oneshot::channel();
    spawn_forever(async move {
        let _ = tx.send(fut.await);
    });
    async move {
        match rx.await {
            Ok(value) => value,
            // Only when the runtime shuts down.
            Err(_) => std::future::pending().await,
        }
    }
}

/// Runs the write `fut` with [`detach`], showing a failure in the snackbar
/// even when the page that started it has gone, and returns its value
/// otherwise.
pub fn detach_report<T: 'static, E: std::fmt::Display + 'static>(
    fut: impl Future<Output = Result<T, E>> + 'static,
    context: &'static str,
) -> impl Future<Output = Option<T>> {
    detach(async move { report(fut.await, context) })
}

/// Whether `resource` is running, subscribing to it (`Resource::pending`
/// only peeks).
pub fn is_pending<T>(resource: &Resource<T>) -> bool {
    *resource.state().read() == UseResourceState::Pending
}

/// Shows a failed request in the snackbar and returns its value otherwise.
pub fn report<T, E: std::fmt::Display>(result: Result<T, E>, context: &str) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(err) if context.is_empty() => {
            crate::common::snackbar::show(err.to_string());
            None
        }
        Err(err) => {
            crate::common::snackbar::show(format!("{context}: {err}"));
            None
        }
    }
}

/// Sets a signal only when the value changed, so readers are not rerun.
pub trait SetNeq<T> {
    fn set_neq(&mut self, value: T);
}

impl<T: PartialEq + 'static> SetNeq<T> for Signal<T> {
    fn set_neq(&mut self, value: T) {
        if *self.peek() != value {
            self.set(value);
        }
    }
}

/// Non-generic DOM event listener guard that runs inside the Dioxus runtime
/// and removes itself on drop. Keeping `handler` boxed avoids monomorphizing
/// `Closure::new(Runtime::wrap_closure(...))` per call site.
pub struct EventListenerGuard {
    target: web_sys::EventTarget,
    event: &'static str,
    capture: bool,
    closure: Closure<dyn FnMut(web_sys::Event)>,
}

impl EventListenerGuard {
    pub fn new(
        target: web_sys::EventTarget,
        event: &'static str,
        capture: bool,
        passive: bool,
        handler: Box<dyn FnMut(web_sys::Event)>,
    ) -> Self {
        let scope = Runtime::current().try_current_scope_id();
        let handler = std::cell::RefCell::new(handler);
        let closure: Closure<dyn FnMut(web_sys::Event)> =
            Closure::new(Runtime::wrap_closure(move |event| {
                if let Some(scope) = scope {
                    Runtime::current().in_scope(scope, || (handler.borrow_mut())(event));
                } else {
                    (handler.borrow_mut())(event);
                }
            }));
        let options = web_sys::AddEventListenerOptions::new();
        options.set_capture(capture);
        options.set_passive(passive);
        let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
            event,
            closure.as_ref().unchecked_ref(),
            &options,
        );
        Self {
            target,
            event,
            capture,
            closure,
        }
    }
}

impl Drop for EventListenerGuard {
    fn drop(&mut self) {
        let _ = self.target.remove_event_listener_with_callback_and_bool(
            self.event,
            self.closure.as_ref().unchecked_ref(),
            self.capture,
        );
    }
}

/// Adds a listener on `window` for as long as the calling component is
/// mounted. The handler runs inside the Dioxus runtime, so it can use signals.
pub fn use_window_listener(event: &'static str, handler: impl FnMut(web_sys::Event) + 'static) {
    use_window_listener_with(event, false, handler)
}

/// With `capture`, the handler runs before the ones without it.
pub fn use_window_listener_with(
    event: &'static str,
    capture: bool,
    handler: impl FnMut(web_sys::Event) + 'static,
) {
    let listener = use_hook(move || {
        let target: web_sys::EventTarget = window().into();
        CopyValue::new(Some(EventListenerGuard::new(
            target,
            event,
            capture,
            false,
            Box::new(handler),
        )))
    });
    use_drop(move || {
        let mut listener = listener;
        listener.set(None);
    });
}

/// Runs `f` before the next repaint, inside the Dioxus runtime.
pub fn request_animation_frame(f: impl FnOnce() + 'static) {
    let runtime = Runtime::current();
    let cb = Closure::once_into_js(move || {
        let _guard = RuntimeGuard::new(runtime);
        f();
    });
    let _ = window().request_animation_frame(cb.unchecked_ref());
}

/// The JSON value saved under `key` in local storage, if it parses.
pub fn load_json<T: serde::de::DeserializeOwned>(key: &str) -> Option<T> {
    let value = local_storage().get_item(key).ok().flatten()?;
    serde_json::from_str(&value).ok()
}

pub fn save_json<T: serde::Serialize>(key: &str, value: &T) {
    if let Ok(value) = serde_json::to_string(value) {
        let _ = local_storage().set_item(key, &value);
    }
}

/// Like [`load_json`], from session storage, which each tab has its own of.
pub fn load_session_json<T: serde::de::DeserializeOwned>(key: &str) -> Option<T> {
    let value = session_storage()?.get_item(key).ok().flatten()?;
    serde_json::from_str(&value).ok()
}

pub enum SessionSaveError {
    /// Nothing can be saved, however small.
    Unavailable,
    /// The write was refused, which a smaller value may avoid.
    WriteFailed,
}

pub fn save_session_json<T: serde::Serialize>(
    key: &str,
    value: &T,
) -> Result<(), SessionSaveError> {
    let storage = session_storage().ok_or(SessionSaveError::Unavailable)?;
    let value = serde_json::to_string(value).map_err(|_| SessionSaveError::Unavailable)?;
    storage
        .set_item(key, &value)
        .map_err(|_| SessionSaveError::WriteFailed)
}

/// Monotonic timestamp in milliseconds from `performance.now()`, falling back
/// to `Date.now()` if `performance` is unavailable.
pub fn monotonic_now_ms() -> f64 {
    window()
        .performance()
        .map(|p| p.now())
        .unwrap_or_else(js_sys::Date::now)
}

/// The key for settings saved globally under `key`, or for one manga when
/// `manga_id` is set.
pub fn manga_key(key: &str, manga_id: i64) -> String {
    if manga_id > 0 {
        format!("{key}:{manga_id}")
    } else {
        key.to_string()
    }
}

/// Back to the previous page, or to the library when the app was opened here.
pub fn go_back() {
    if history().length().unwrap_or(0) > 1 {
        let _ = history().back();
    } else {
        navigator().push(Route::Root {});
    }
}

/// Replaces the URL without rerendering the router, for state that is mirrored
/// into the URL (the reader's page, the catalogue's query). This bypasses the
/// router's history on purpose: `WebHistory::replace` scrolls to the top, which
/// would throw the continuous reader back to the first page on every update.
/// The existing state is kept, since the router stores scroll positions there.
pub fn replace_url(url: &str) {
    let history = history();
    let state = history.state().unwrap_or(JsValue::NULL);
    if let Err(e) = history.replace_state_with_url(&state, "", Some(url)) {
        error!("error replace_state_with_url: {e:?}");
    }
}

pub fn parse_date(value: &str) -> Option<chrono::NaiveDateTime> {
    parse_iso_naive(value)
        .or_else(|| chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f").ok())
}

/// Fast path for ISO-8601 `YYYY-MM-DDTHH:MM:SS(.frac)` returned by the server,
/// avoiding chrono's format-string parser on thousands of chapters/covers.
fn parse_iso_naive(s: &str) -> Option<chrono::NaiveDateTime> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let d4 = |i: usize| -> Option<i32> {
        let mut v = 0i32;
        for &c in &b[i..i + 4] {
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + (c - b'0') as i32;
        }
        Some(v)
    };
    let d2 = |i: usize| -> Option<u32> {
        let (a, c) = (b[i], b[i + 1]);
        if !a.is_ascii_digit() || !c.is_ascii_digit() {
            return None;
        }
        Some(((a - b'0') * 10 + (c - b'0')) as u32)
    };
    let year = d4(0)?;
    let month = d2(5)?;
    let day = d2(8)?;
    let hour = d2(11)?;
    let min = d2(14)?;
    let sec = d2(17)?;
    let nano = if b.len() == 19 {
        0
    } else if b[19] == b'.' && b.len() > 20 && b.len() <= 29 {
        let mut n = 0u32;
        let mut scale = 100_000_000u32;
        for &c in &b[20..] {
            if !c.is_ascii_digit() {
                return None;
            }
            n += (c - b'0') as u32 * scale;
            scale /= 10;
        }
        n
    } else {
        return None;
    };
    chrono::NaiveDate::from_ymd_opt(year, month, day)?.and_hms_nano_opt(hour, min, sec, nano)
}

pub fn today_utc_date() -> chrono::NaiveDate {
    let timestamp = js_sys::Date::now();
    let secs: i64 = (timestamp / 1000.0).floor() as i64;
    let nanos: u32 = (timestamp as u32 % 1000) * 1_000_000;
    chrono::DateTime::from_timestamp(secs, nanos)
        .map(|dt| dt.naive_utc().date())
        .unwrap_or_default()
}

pub fn days_ago_from(today: chrono::NaiveDate, at: chrono::NaiveDateTime) -> String {
    let days = today.signed_duration_since(at.date()).num_days();

    if days == 0 {
        "Today".to_string()
    } else if days == 1 {
        "Yesterday".to_string()
    } else if days > 1 && days <= 7 {
        format!("{days} Days Ago")
    } else if days > 7 && days < 31 {
        format!("{} Weeks Ago", days / 7)
    } else {
        format!("{} Months Ago", days / 30)
    }
}

pub fn proxied_image_url(image_url: &str, source_id: i64) -> String {
    IMAGE_PROXY_HOST.with(|host| format!("{}/{image_url}?source_id={source_id}", host.borrow()))
}

/// The server sends an empty address for a manga without a cover.
pub fn cover_image_url(cover_url: &str, source_id: i64) -> String {
    if cover_url.is_empty() {
        return "/images/cover-placeholder.jpg".to_string();
    }
    proxied_image_url(cover_url, source_id)
}

pub fn initialize_urls() {
    let win = window();
    if js_sys::Reflect::get(&win, &JsValue::from_str("__TAURI__"))
        .is_ok_and(|val| !val.is_undefined())
    {
        IS_TAURI.with(|s| *s.borrow_mut() = true);
    }

    let tanoshi_port = js_sys::Reflect::get(&win, &JsValue::from_str("__TANOSHI_PORT__"))
        .ok()
        .filter(|val| !val.is_undefined())
        .map(|val| val.as_f64().unwrap_or_default() as i64);

    let image_proxy_host = match tanoshi_port {
        Some(port) => format!("http://localhost:{port}/image"),
        None => "/image".to_string(),
    };

    IMAGE_PROXY_HOST.with(|s| *s.borrow_mut() = image_proxy_host);

    let graphql_host = match tanoshi_port {
        Some(port) => format!("http://localhost:{port}"),
        None => document()
            .location()
            .unwrap_throw()
            .origin()
            .unwrap_throw(),
    };

    GRAPHQL_HOST.with(|s| *s.borrow_mut() = format!("{graphql_host}/graphql"));
    GRAPHQL_WS_HOST
        .with(|s| *s.borrow_mut() = format!("{}/ws", graphql_host.replace("http", "ws")));
}

pub fn format_number_title(number: f64, title: &str) -> String {
    let mut cleaned = title;

    // remove a known chapter prefix from the title, e.g. "Chapter 12: Foo"
    if let Some(stripped) = cleaned.strip_prefix("Chapter ") {
        cleaned = stripped.trim();
    }

    // remove the chapter number itself (e.g. "12 - Foo" or "12.0: Foo"), but
    // only when the whole leading numeric token equals the chapter number and
    // ends at a boundary, so chapter 1 does not eat the "10" in "10 Years"
    let token_len = cleaned
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(cleaned.len());
    let at_boundary = cleaned[token_len..]
        .chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || c == ':' || c == '-');
    if at_boundary && cleaned[..token_len].parse::<f64>().ok() == Some(number) {
        cleaned = cleaned[token_len..].trim();
    }

    // remove a leading separator, e.g. ": Foo" or "- Foo"
    for separator in [":", "-"] {
        if let Some(stripped) = cleaned.strip_prefix(separator) {
            cleaned = stripped.trim();
            break;
        }
    }

    if cleaned.is_empty() {
        format!("Ch {number}")
    } else {
        format!("Ch {number}: {cleaned}")
    }
}

pub fn is_tauri() -> bool {
    IS_TAURI.with(|v| *v.borrow())
}

pub fn with_graphql_host<R>(f: impl FnOnce(&str) -> R) -> R {
    GRAPHQL_HOST.with(|v| f(&v.borrow()))
}

pub fn graphql_ws_host() -> String {
    GRAPHQL_WS_HOST.with(|v| v.borrow().clone())
}

pub fn apply_theme(theme: Option<String>) {
    let mut status_bar_color = "#5b749b";
    match theme {
        Some(theme) if theme == "dark" => {
            body().class_list().add_1("dark").unwrap_throw();
            status_bar_color = "#090909";
        }
        Some(theme) if theme == "light" => {
            body().class_list().remove_1("dark").unwrap_throw();
        }
        None | Some(_) => {
            if window()
                .match_media("(prefers-color-scheme: dark)")
                .unwrap_throw()
                .map(|m| m.matches())
                .unwrap_or(false)
            {
                body().class_list().add_1("dark").unwrap_throw();
                status_bar_color = "#090909";
            } else {
                body().class_list().remove_1("dark").unwrap_throw();
            }
        }
    }

    apply_theme_color(status_bar_color).unwrap_throw();
}

pub fn apply_theme_color(status_bar_color: &str) -> Result<(), JsValue> {
    if window()
        .match_media("(display-mode: standalone)")?
        .ok_or("no display-mode query")?
        .matches()
    {
        document()
            .query_selector("meta[name=\"theme-color\"]")?
            .ok_or("no theme-color meta")?
            .set_attribute("content", status_bar_color)?;
    }

    Ok(())
}

pub fn window() -> Window {
    WINDOW.with(|s| s.clone())
}

pub fn local_storage() -> Storage {
    LOCAL_STORAGE.with(|s| s.clone())
}

/// `None` when the browser denies access to it.
pub fn session_storage() -> Option<Storage> {
    window().session_storage().ok().flatten()
}

pub fn history() -> History {
    HISTORY.with(|h| h.clone())
}

pub fn document() -> Document {
    DOCUMENT.with(|d| d.clone())
}

pub fn body() -> HtmlElement {
    BODY.with(|d| d.clone())
}
