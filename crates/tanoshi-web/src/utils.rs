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

/// Adds a listener on `window` for as long as the calling component is
/// mounted. The handler runs inside the Dioxus runtime, so it can use signals.
pub fn use_window_listener(event: &'static str, handler: impl FnMut(web_sys::Event) + 'static) {
    use_window_listener_with(event, false, handler)
}

pub fn use_window_listener_with(
    event: &'static str,
    passive: bool,
    handler: impl FnMut(web_sys::Event) + 'static,
) {
    struct Listener {
        event: &'static str,
        closure: Closure<dyn FnMut(web_sys::Event)>,
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = window().remove_event_listener_with_callback(
                self.event,
                self.closure.as_ref().unchecked_ref(),
            );
        }
    }

    let listener = use_hook(move || {
        let handler = std::cell::RefCell::new(handler);
        let closure: Closure<dyn FnMut(web_sys::Event)> =
            Closure::new(Runtime::wrap_closure(move |event| {
                (handler.borrow_mut())(event)
            }));
        let options = web_sys::AddEventListenerOptions::new();
        options.set_passive(passive);
        let _ = window().add_event_listener_with_callback_and_add_event_listener_options(
            event,
            closure.as_ref().unchecked_ref(),
            &options,
        );
        CopyValue::new(Some(Listener { event, closure }))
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

pub fn save_session_json<T: serde::Serialize>(key: &str, value: &T) {
    if let (Some(storage), Ok(value)) = (session_storage(), serde_json::to_string(value)) {
        let _ = storage.set_item(key, &value);
    }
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
    chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f").ok()
}

pub fn days_ago(at: chrono::NaiveDateTime) -> String {
    let timestamp = js_sys::Date::now();
    let secs: i64 = (timestamp / 1000.0).floor() as i64;
    let nanos: u32 = (timestamp as u32 % 1000) * 1_000_000;
    let today = chrono::DateTime::from_timestamp(secs, nanos)
        .map(|dt| dt.naive_utc())
        .unwrap_or_default();
    let days = today.date().signed_duration_since(at.date()).num_days();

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
    format!("{}/{image_url}?source_id={}", image_proxy_host(), source_id)
}

pub fn initialize_urls() {
    match js_sys::eval("window.__TAURI__") {
        Ok(val) if !val.is_undefined() => {
            IS_TAURI.with(|s| *s.borrow_mut() = true);
        }
        _ => {}
    };

    let image_proxy_host = match js_sys::eval("window.__TANOSHI_PORT__") {
        Ok(val) if !val.is_undefined() => {
            format!(
                "http://localhost:{}/image",
                val.as_f64().unwrap_or_default() as i64
            )
        }
        _ => "/image".to_string(),
    };

    IMAGE_PROXY_HOST.with(|s| *s.borrow_mut() = image_proxy_host);

    let graphql_host = match js_sys::eval("window.__TANOSHI_PORT__") {
        Ok(val) if !val.is_undefined() => {
            format!(
                "http://localhost:{}",
                val.as_f64().unwrap_or_default() as i64
            )
        }
        _ => window()
            .document()
            .unwrap_throw()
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
    let mut cleaned_title = title.to_string();

    // remove a known chapter prefix from the title, e.g. "Chapter 12: Foo"
    for prefix in ["Chapter "] {
        if let Some(stripped) = cleaned_title.strip_prefix(prefix) {
            cleaned_title = stripped.trim().to_string();
            break;
        }
    }

    // remove the chapter number itself (e.g. "12 - Foo" or "12.0: Foo"), but
    // only when the whole leading numeric token equals the chapter number and
    // ends at a boundary, so chapter 1 does not eat the "10" in "10 Years"
    let token_len = cleaned_title
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(cleaned_title.len());
    let at_boundary = cleaned_title[token_len..]
        .chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || c == ':' || c == '-');
    if at_boundary && cleaned_title[..token_len].parse::<f64>().ok() == Some(number) {
        cleaned_title = cleaned_title[token_len..].trim().to_string();
    }

    // remove a leading separator, e.g. ": Foo" or "- Foo"
    for separator in [":", "-"] {
        if let Some(stripped) = cleaned_title.strip_prefix(separator) {
            cleaned_title = stripped.trim().to_string();
            break;
        }
    }

    if cleaned_title.is_empty() {
        format!("Ch {number}")
    } else {
        format!("Ch {number}: {cleaned_title}")
    }
}

pub fn is_tauri() -> bool {
    IS_TAURI.with(|v| *v.borrow())
}

pub fn image_proxy_host() -> String {
    IMAGE_PROXY_HOST.with(|v| v.borrow().clone())
}

pub fn graphql_host() -> String {
    GRAPHQL_HOST.with(|v| v.borrow().clone())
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
