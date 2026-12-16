use std::{cell::RefCell, collections::HashMap, error::Error, rc::Rc};

use dioxus::core::Runtime;
use futures::{
    channel::{mpsc, oneshot},
    future::{Either, select},
};
use gloo_timers::{callback::Timeout, future::TimeoutFuture};
use graphql_client::GraphQLQuery;
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::JsFuture;

use crate::{
    common::{Cover, DownloadQueue, DownloadQueueUpdate, Input, LibrarySettings},
    progress,
    utils::{graphql_ws_host, local_storage, parse_date, with_graphql_host},
};

use tanoshi_schema::*;

/// Generic over every GraphQL operation, so keep it to (de)serialization only:
/// the HTTP round trip and error handling live in non-generic helpers and are
/// compiled once instead of once per query, which keeps the wasm binary small.
async fn post_graphql<Q>(var: Q::Variables) -> Result<Q::ResponseData, Box<dyn std::error::Error>>
where
    Q: GraphQLQuery,
{
    Ok(post_graphql_partial::<Q>(var).await?.0)
}

/// Like [`post_graphql`], but also returns the errors that came with the
/// data, for a query that can use partial data.
async fn post_graphql_partial<Q>(
    var: Q::Variables,
) -> Result<(Q::ResponseData, Vec<graphql_client::Error>), Box<dyn std::error::Error>>
where
    Q: GraphQLQuery,
{
    let request_body = serde_json::to_string(&Q::build_query(var))?;
    let (status, response_body) = post_json(request_body).await?;
    parse_response::<Q>(status, &response_body)
}

fn parse_response<Q: GraphQLQuery>(
    status: u16,
    body: &str,
) -> Result<(Q::ResponseData, Vec<graphql_client::Error>), Box<dyn std::error::Error>> {
    // Non-2xx responses can still carry GraphQL errors, so always try to
    // parse the body and only fall back to the HTTP status if that fails.
    let response: graphql_client::Response<Q::ResponseData> =
        serde_json::from_str(body).map_err(|e| parse_error(status, e))?;

    match response.data {
        Some(data) => Ok((data, response.errors.unwrap_or_default())),
        None => Err(graphql_errors(status, response.errors)),
    }
}

fn graphql_errors(status: u16, errors: Option<Vec<graphql_client::Error>>) -> Box<dyn Error> {
    match errors {
        Some(errors) if !errors.is_empty() => errors
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<String>>()
            .join(", ")
            .into(),
        // JSON that isn't a GraphQL response (e.g. a proxy's 429 body) still
        // parses, since both fields are optional; report the status instead.
        _ if !(200..300).contains(&status) => {
            format!("GraphQL request failed with HTTP status {status}").into()
        }
        _ => "no data".into(),
    }
}

fn parse_error(status: u16, error: serde_json::Error) -> Box<dyn Error> {
    if (200..300).contains(&status) {
        error.into()
    } else {
        format!("GraphQL request failed with HTTP status {status}").into()
    }
}

fn js_error(value: JsValue) -> Box<dyn Error> {
    value
        .dyn_ref::<js_sys::Error>()
        .map(|e| String::from(e.message()))
        .or_else(|| value.as_string())
        .unwrap_or_else(|| "request failed".to_string())
        .into()
}

/// Aborts the in-flight fetch when dropped, so cancelling a query future (a
/// resource restarting, a component unmounting) also cancels the HTTP request.
/// Aborting after the body has been read is a no-op.
struct AbortOnDrop(web_sys::AbortController);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct PrefetchedEntry {
    rx: oneshot::Receiver<Result<(u16, String), String>>,
    abort: web_sys::AbortController,
    token: String,
    started_ms: f64,
    /// Removes and aborts the entry if nothing claims it in time. Dropping it
    /// with the entry cancels that.
    expiry: Timeout,
}

const PREFETCH_TTL_MS: u32 = 5_000;

thread_local! {
    static PREFETCHED_POST: RefCell<HashMap<String, PrefetchedEntry>> =
        RefCell::new(HashMap::new());
}

/// Drops and aborts any unconsumed startup prefetches (e.g., on sign-in or
/// sign-out).
pub fn clear_prefetched() {
    PREFETCHED_POST.with(|map| {
        for (_, entry) in map.borrow_mut().drain() {
            entry.abort.abort();
        }
    });
}

pub fn current_token() -> String {
    local_storage()
        .get("token")
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// With `keepalive`, the browser still sends it if it closes the page.
fn start_fetch(
    body: &str,
    keepalive: bool,
) -> Result<(js_sys::Promise, AbortOnDrop), Box<dyn Error>> {
    let token = current_token();

    let headers = web_sys::Headers::new().map_err(js_error)?;
    headers
        .set("Content-Type", "application/json")
        .map_err(js_error)?;
    if !token.is_empty() {
        headers
            .set("Authorization", &format!("Bearer {token}"))
            .map_err(js_error)?;
    }

    let abort = AbortOnDrop(web_sys::AbortController::new().map_err(js_error)?);

    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(body));
    init.set_signal(Some(&abort.0.signal()));
    if keepalive {
        // web-sys has no setter for it.
        js_sys::Reflect::set(&init, &"keepalive".into(), &JsValue::TRUE).map_err(js_error)?;
    }

    let promise = with_graphql_host(|host| {
        crate::utils::window().fetch_with_str_and_init(host, &init)
    });
    Ok((promise, abort))
}

async fn finish_fetch(
    promise: js_sys::Promise,
    abort: AbortOnDrop,
) -> Result<(u16, String), Box<dyn Error>> {
    let response: web_sys::Response = JsFuture::from(promise)
        .await
        .map_err(js_error)?
        .unchecked_into();
    let status = response.status();

    let text = JsFuture::from(response.text().map_err(js_error)?)
        .await
        .map_err(js_error)?
        .as_string()
        .ok_or("response body is not text")?;
    drop(abort);
    Ok((status, text))
}

fn prefetch_graphql<Q: GraphQLQuery>(var: Q::Variables) {
    let Ok(body) = serde_json::to_string(&Q::build_query(var)) else {
        return;
    };
    let token = current_token();
    // Dispatch `window.fetch` synchronously so the HTTP request is already on
    // the wire while Dioxus initializes its VirtualDom and Router.
    let Ok((promise, abort)) = start_fetch(&body, false) else {
        return;
    };
    let consumer_abort = abort.0.clone();
    let (tx, rx) = oneshot::channel();
    let expired = body.clone();
    let expiry = Timeout::new(PREFETCH_TTL_MS, move || {
        let entry = PREFETCHED_POST.with(|map| map.borrow_mut().remove(&expired));
        if let Some(entry) = entry {
            entry.abort.abort();
        }
    });
    PREFETCHED_POST.with(|map| {
        map.borrow_mut().insert(
            body,
            PrefetchedEntry {
                rx,
                abort: consumer_abort,
                token,
                started_ms: js_sys::Date::now(),
                expiry,
            },
        );
    });
    wasm_bindgen_futures::spawn_local(async move {
        let res = finish_fetch(promise, abort).await.map_err(|e| e.to_string());
        let _ = tx.send(res);
    });
}

/// Starts fetching server status and (when a token is already stored) the
/// initial route's data before Dioxus initializes its VirtualDom and Router.
///
/// Only queries that need a signed in user and just read the database are
/// prefetched. Opening a manga, a chapter or a catalogue makes the server
/// fetch from the source, so those wait until the session is confirmed. That
/// also keeps the read progress a chapter opens with current.
pub fn prefetch_initial_route() {
    prefetch_graphql::<FetchServerStatus>(fetch_server_status::Variables {});

    if current_token().is_empty() {
        return;
    }
    let Some(loc) = crate::utils::document().location() else {
        return;
    };
    match loc.pathname().unwrap_or_default().as_str() {
        // Opening the default category checks that it still exists.
        "/" if LibrarySettings::load()
            .default_category
            .is_some_and(|category| category.id.is_some()) =>
        {
            prefetch_graphql::<FetchCategories>(fetch_categories::Variables {});
        }
        "/library" => {
            prefetch_graphql::<FetchCategories>(fetch_categories::Variables {});
            let var = browse_favorites::Variables { category_id: None };
            prefetch_graphql::<BrowseFavorites>(var);
        }
        "/updates" => {
            let var = fetch_recent_updates::Variables {
                first: Some(20),
                cursor: None,
            };
            prefetch_graphql::<FetchRecentUpdates>(var);
        }
        "/histories" => {
            let var = fetch_histories::Variables {
                first: Some(20),
                cursor: None,
            };
            prefetch_graphql::<FetchHistories>(var);
        }
        "/settings" => prefetch_graphql::<FetchMe>(fetch_me::Variables {}),
        _ => {}
    }
}

/// Whether a request that got this HTTP status may well succeed when sent again.
fn is_transient_failure(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

/// Whether a GraphQL response has data, which may be partial and come with errors.
fn has_data(body: &str) -> bool {
    serde_json::from_str::<graphql_client::Response<serde::de::IgnoredAny>>(body)
        .is_ok_and(|response| response.data.is_some())
}

/// POST a JSON body to the GraphQL endpoint with the browser's fetch and
/// return the HTTP status and raw response text. Reuses an in-flight startup
/// prefetch if one matches the exact request body and current credentials,
/// unless it expires first or failed in a way that a fresh request may not.
async fn post_json(body: String) -> Result<(u16, String), Box<dyn Error>> {
    let prefetched = PREFETCHED_POST.with(|map| map.borrow_mut().remove(&body));
    if let Some(entry) = prefetched {
        drop(entry.expiry);
        let remaining =
            || f64::from(PREFETCH_TTL_MS) - (js_sys::Date::now() - entry.started_ms).abs();
        let timeout = remaining();
        if timeout > 0.0 && entry.token == current_token() {
            // Abort the prefetched HTTP request if this consumer future is dropped.
            let _abort_guard = AbortOnDrop(entry.abort);
            let received = select(entry.rx, TimeoutFuture::new(timeout as u32)).await;
            // A suspended page can receive a response long after the timeout.
            if let Either::Left((Ok(Ok(res)), _)) = received
                && !is_transient_failure(res.0)
                && remaining() > 0.0
                && has_data(&res.1)
                && entry.token == current_token()
            {
                return Ok(res);
            }
        } else {
            entry.abort.abort();
        }
    }
    send_post_json(body).await
}

async fn send_post_json(body: String) -> Result<(u16, String), Box<dyn Error>> {
    let (promise, abort) = start_fetch(&body, false)?;
    finish_fetch(promise, abort).await
}

pub type InputList = Vec<Input>;

/// Sends a mutation whose result is not needed.
async fn send<Q: GraphQLQuery>(var: Q::Variables) -> Result<(), Box<dyn Error>> {
    post_graphql::<Q>(var).await.map(drop)
}

fn id_list(ids: &[i64]) -> Option<Vec<Option<i64>>> {
    Some(ids.iter().copied().map(Some).collect())
}

pub async fn fetch_manga_from_source(
    source_id: i64,
    page: i64,
    query: Option<String>,
    filters: Option<InputList>,
) -> Result<browse_source::ResponseData, Box<dyn Error>> {
    post_graphql::<BrowseSource>(browse_source::Variables {
        source_id: Some(source_id),
        page: Some(page),
        query,
        filters,
    })
    .await
}

pub async fn get_latest_manga(
    source_id: i64,
    page: i64,
) -> Result<get_latest_manga::ResponseData, Box<dyn Error>> {
    post_graphql::<GetLatestManga>(get_latest_manga::Variables { source_id, page }).await
}

pub async fn get_popular_manga(
    source_id: i64,
    page: i64,
) -> Result<get_popular_manga::ResponseData, Box<dyn Error>> {
    post_graphql::<GetPopularManga>(get_popular_manga::Variables { source_id, page }).await
}

pub async fn fetch_source_filters(
    source_id: i64,
) -> Result<fetch_source_filters::ResponseData, Box<dyn Error>> {
    post_graphql::<FetchSourceFilters>(fetch_source_filters::Variables { source_id }).await
}

pub async fn fetch_manga_from_favorite(
    category_id: Option<i64>,
) -> Result<Vec<Cover>, Box<dyn Error>> {
    progress::saved().await;
    let var = browse_favorites::Variables { category_id };
    let data = post_graphql::<BrowseFavorites>(var).await?;

    Ok(data
        .library
        .into_iter()
        .map(|item| {
            let last_read_at = item.last_read_at.as_deref().and_then(parse_date);
            Cover::new(
                item.id,
                item.source.id,
                item.path,
                item.title,
                item.cover_url,
                false,
                last_read_at,
                item.unread_chapter_count,
            )
        })
        .collect())
}

pub async fn fetch_manga_by_source_path(
    source_id: i64,
    path: String,
) -> Result<fetch_manga_by_source_path::FetchMangaBySourcePathMangaBySourcePath, Box<dyn Error>> {
    progress::saved().await;
    Ok(
        post_graphql::<FetchMangaBySourcePath>(fetch_manga_by_source_path::Variables {
            source_id: Some(source_id),
            path: Some(path),
        })
        .await?
        .manga_by_source_path,
    )
}

pub async fn fetch_manga_detail(
    id: i64,
    refresh: bool,
) -> Result<fetch_manga_detail::FetchMangaDetailManga, Box<dyn Error>> {
    progress::saved().await;
    Ok(
        post_graphql::<FetchMangaDetail>(fetch_manga_detail::Variables {
            id: Some(id),
            refresh: Some(refresh),
        })
        .await?
        .manga,
    )
}

/// The chapter, and whether its read progress failed to load: then
/// `read_progress` is `None` for an error, not for a chapter never read.
pub async fn fetch_chapter(
    chapter_id: i64,
) -> Result<(fetch_chapter::FetchChapterChapter, bool), Box<dyn Error>> {
    let (data, errors) = post_graphql_partial::<FetchChapter>(fetch_chapter::Variables {
        chapter_id: Some(chapter_id),
    })
    .await?;
    let progress_failed = errors.iter().any(|error| {
        error.path.iter().flatten().any(|fragment| {
            matches!(fragment, graphql_client::PathFragment::Key(key) if key == "readProgress")
        })
    });
    Ok((data.chapter, progress_failed))
}

pub async fn add_to_library(manga_id: i64, category_ids: Vec<i64>) -> Result<(), Box<dyn Error>> {
    send::<AddToLibrary>(add_to_library::Variables {
        manga_id: Some(manga_id),
        category_ids: id_list(&category_ids),
    })
    .await
}

pub async fn delete_from_library(manga_id: i64) -> Result<(), Box<dyn Error>> {
    send::<DeleteFromLibrary>(delete_from_library::Variables {
        manga_id: Some(manga_id),
    })
    .await
}

pub async fn fetch_category_detail(
    id: i64,
) -> Result<fetch_category_detail::FetchCategoryDetailGetCategory, Box<dyn Error>> {
    Ok(
        post_graphql::<FetchCategoryDetail>(fetch_category_detail::Variables { id: Some(id) })
            .await?
            .get_category,
    )
}

pub async fn fetch_categories()
-> Result<Vec<fetch_categories::FetchCategoriesGetCategories>, Box<dyn Error>> {
    Ok(
        post_graphql::<FetchCategories>(fetch_categories::Variables {})
            .await?
            .get_categories,
    )
}

pub async fn create_category(name: &str) -> Result<(), Box<dyn Error>> {
    send::<CreateCategory>(create_category::Variables {
        name: Some(name.to_string()),
    })
    .await
}

pub async fn update_category(id: i64, name: &str) -> Result<(), Box<dyn Error>> {
    send::<UpdateCategory>(update_category::Variables {
        id: Some(id),
        name: Some(name.to_string()),
    })
    .await
}

pub async fn delete_category(id: i64) -> Result<(), Box<dyn Error>> {
    send::<DeleteCategory>(delete_category::Variables { id: Some(id) }).await
}

/// Sends the request right away, and not just once the future is polled: the
/// browser may be about to close the page.
pub fn update_page_read_at(
    chapter_id: i64,
    page: i64,
    is_complete: bool,
) -> impl Future<Output = Result<(), Box<dyn Error>>> {
    let query = UpdatePageReadAt::build_query(update_page_read_at::Variables {
        chapter_id: Some(chapter_id),
        page: Some(page),
        is_complete: Some(is_complete),
    });
    let request = serde_json::to_string(&query)
        .map_err(Into::into)
        .and_then(|body| start_fetch(&body, true));
    async move {
        let (promise, abort) = request?;
        let (status, body) = finish_fetch(promise, abort).await?;
        parse_response::<UpdatePageReadAt>(status, &body).map(drop)
    }
}

pub async fn fetch_recent_updates(
    cursor: Option<String>,
) -> Result<fetch_recent_updates::FetchRecentUpdatesRecentUpdates, Box<dyn Error>> {
    Ok(
        post_graphql::<FetchRecentUpdates>(fetch_recent_updates::Variables {
            first: Some(20),
            cursor,
        })
        .await?
        .recent_updates,
    )
}

#[derive(serde::Deserialize)]
struct WsFrameType<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}

#[derive(serde::Deserialize)]
struct WsNextFrame<D> {
    payload: graphql_client::Response<D>,
}

#[derive(serde::Deserialize)]
struct WsErrorFrame {
    #[serde(default)]
    payload: Option<Vec<graphql_client::Error>>,
}

struct WsCleanup {
    ws: web_sys::WebSocket,
    _on_open: Closure<dyn FnMut()>,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _on_error: Closure<dyn FnMut()>,
    _on_close: Closure<dyn FnMut(web_sys::CloseEvent)>,
}

impl Drop for WsCleanup {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onerror(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}

/// Part of the server's error for requests that need signing in.
pub const SIGNED_OUT: &str = "please login";

/// The server closes connections with this code when their session ends.
const WS_SESSION_ENDED: u16 = 4401;

/// Minimal `graphql-transport-ws` client directly over `web_sys::WebSocket`.
/// Parses `"next"` frames in a single streaming `serde_json` pass and invokes
/// `on_data` synchronously inside `onmessage` with zero intermediate channels.
async fn run_graphql_ws<Q>(
    variables: Q::Variables,
    on_data: impl FnMut(Q::ResponseData) -> Result<bool, Box<dyn Error>> + 'static,
) -> Result<(), Box<dyn Error>>
where
    Q: GraphQLQuery,
    Q::ResponseData: 'static,
{
    let token = local_storage()
        .get("token")
        .map_err(|error| format!("Cannot read sign-in token: {error:?}"))?
        .unwrap_or_default();
    #[derive(serde::Serialize)]
    struct InitPayload<'a> {
        token: &'a str,
    }
    #[derive(serde::Serialize)]
    struct InitMsg<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        payload: InitPayload<'a>,
    }
    #[derive(serde::Serialize)]
    struct SubMsg<P> {
        id: &'static str,
        #[serde(rename = "type")]
        kind: &'static str,
        payload: P,
    }
    let init_msg = serde_json::to_string(&InitMsg {
        kind: "connection_init",
        payload: InitPayload { token: &token },
    })?;
    let sub_msg = serde_json::to_string(&SubMsg {
        id: "1",
        kind: "subscribe",
        payload: Q::build_query(variables),
    })?;

    let ws = web_sys::WebSocket::new_with_str(&graphql_ws_host(), "graphql-transport-ws")
        .map_err(js_error)?;

    let (ack_tx, ack_rx) = oneshot::channel::<()>();
    let (done_tx, mut done_rx) = oneshot::channel::<String>();
    let ack_tx = Rc::new(RefCell::new(Some(ack_tx)));
    let done_tx = Rc::new(RefCell::new(Some(done_tx)));
    let missed_keepalives = Rc::new(std::cell::Cell::new(0u8));

    let finish = |tx: &Rc<RefCell<Option<oneshot::Sender<String>>>>, msg: String| {
        if let Some(tx) = tx.borrow_mut().take() {
            let _ = tx.send(msg);
        }
    };

    let ws_open = ws.clone();
    let on_open = Closure::wrap(Box::new(move || {
        let _ = ws_open.send_with_str(&init_msg);
    }) as Box<dyn FnMut()>);

    let ws_msg = ws.clone();
    let ack_msg = ack_tx.clone();
    let done_msg = done_tx.clone();
    let missed_msg = missed_keepalives.clone();
    let on_data = RefCell::new(on_data);
    let on_message: Closure<dyn FnMut(web_sys::MessageEvent)> =
        Closure::new(Runtime::wrap_closure(move |event: web_sys::MessageEvent| {
            if done_msg.borrow().is_none() {
                return;
            }
            let Some(text) = event.data().as_string() else {
                return;
            };
            let Ok(head) = serde_json::from_str::<WsFrameType<'_>>(&text) else {
                return;
            };
            missed_msg.set(0);
            match head.kind {
                "next" => match serde_json::from_str::<WsNextFrame<Q::ResponseData>>(&text) {
                    Ok(frame) => {
                        if let Some(errors) = frame.payload.errors
                            && !errors.is_empty()
                        {
                            let msg = errors
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", ");
                            finish(&done_msg, msg);
                            return;
                        }
                        let Some(data) = frame.payload.data else {
                            finish(&done_msg, "subscription returned no data".to_string());
                            return;
                        };
                        match (on_data.borrow_mut())(data) {
                            Ok(true) => {}
                            Ok(false) => {
                                finish(
                                    &done_msg,
                                    "subscription requested a fresh snapshot".to_string(),
                                );
                            }
                            Err(err) => finish(&done_msg, err.to_string()),
                        }
                    }
                    Err(err) => finish(&done_msg, err.to_string()),
                },
                "connection_ack" => {
                    let _ = ws_msg.send_with_str(&sub_msg);
                    if let Some(tx) = ack_msg.borrow_mut().take() {
                        let _ = tx.send(());
                    }
                }
                "ping" => {
                    let _ = ws_msg.send_with_str(r#"{"type":"pong"}"#);
                }
                "pong" => {}
                "complete" => {
                    finish(&done_msg, "disconnected".to_string());
                }
                "error" => {
                    let msg = serde_json::from_str::<WsErrorFrame>(&text)
                        .ok()
                        .and_then(|err| err.payload)
                        .filter(|e| !e.is_empty())
                        .map(|e| e.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))
                        .unwrap_or_else(|| "subscription error".to_string());
                    finish(&done_msg, msg);
                }
                _ => {}
            }
        }));

    let done_err = done_tx.clone();
    let on_error = Closure::wrap(Box::new(move || {
        finish(&done_err, "WebSocket error".to_string());
    }) as Box<dyn FnMut()>);

    let done_close = done_tx.clone();
    let on_close = Closure::wrap(Box::new(move |event: web_sys::CloseEvent| {
        let msg = match event.code() {
            WS_SESSION_ENDED => SIGNED_OUT,
            _ => "disconnected",
        };
        finish(&done_close, msg.to_string());
    }) as Box<dyn FnMut(web_sys::CloseEvent)>);

    ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

    let _guard = WsCleanup {
        ws: ws.clone(),
        _on_open: on_open,
        _on_message: on_message,
        _on_error: on_error,
        _on_close: on_close,
    };

    // Wait up to 10s for connection_ack (or early close/error).
    match select(select(ack_rx, &mut done_rx), TimeoutFuture::new(10_000)).await {
        Either::Left((Either::Left((Ok(()), _)), _)) => {}
        Either::Left((Either::Left((Err(_), _)), _)) => return Err("disconnected".into()),
        Either::Left((Either::Right((Ok(msg), _)), _)) => return Err(msg.into()),
        Either::Left((Either::Right((Err(_), _)), _)) => return Err("disconnected".into()),
        Either::Right((_, _)) => return Err("connection timed out".into()),
    }

    // Keepalive ping every 15s; allow up to 3 missed intervals before closing
    // a silent connection (any valid inbound frame resets the counter).
    loop {
        match select(&mut done_rx, TimeoutFuture::new(15_000)).await {
            Either::Left((Ok(msg), _)) => return Err(msg.into()),
            Either::Left((Err(_), _)) => return Err("disconnected".into()),
            Either::Right((_, _)) => {
                let missed = missed_keepalives.get().saturating_add(1);
                if missed > 3 {
                    return Err("keepalive timed out".into());
                }
                missed_keepalives.set(missed);
                if ws.send_with_str(r#"{"type":"ping"}"#).is_err() {
                    return Err("disconnected".into());
                }
            }
        }
    }
}

pub async fn subscribe_recent_updates() -> Result<(), Box<dyn Error>> {
    use futures::StreamExt;
    use web_sys::{Notification, NotificationOptions};

    let (tx, mut rx) = mpsc::unbounded::<(String, String)>();
    let ws_fut = run_graphql_ws::<SubscribeChapterUpdates>(
        subscribe_chapter_updates::Variables {},
        move |data| {
            let item = data.recent_updates_subscription;
            let _ = tx.unbounded_send((item.manga_title, item.chapter_title));
            Ok(true)
        },
    );
    let notify_fut = async move {
        let mut updates = HashMap::<String, Vec<String>>::new();
        loop {
            let next_item = if updates.is_empty() {
                Some(rx.next().await)
            } else {
                match select(rx.next(), TimeoutFuture::new(1_000)).await {
                    Either::Left((val, timeout)) => {
                        drop(timeout);
                        Some(val)
                    }
                    Either::Right((_, _)) => None,
                }
            };
            match next_item {
                Some(Some((manga_title, chapter_title))) => {
                    updates
                        .entry(manga_title)
                        .and_modify(|chapters| chapters.push(chapter_title.clone()))
                        .or_insert_with(|| vec![chapter_title]);
                }
                Some(None) => break,
                None => {
                    for (manga_title, chapters) in updates.iter() {
                        let opts = NotificationOptions::new();
                        if chapters.len() > 1 {
                            opts.set_body(&format!("{} chapter updates", chapters.len()));
                        } else if chapters.len() == 1 {
                            opts.set_body(&chapters[0]);
                        } else {
                            opts.set_body("no chapter updates");
                        }
                        if let Err(error) = Notification::new_with_options(manga_title, &opts) {
                            warn!("cannot show notification: {error:?}");
                        }
                    }
                    updates.clear();
                }
            }
        }
    };
    match select(Box::pin(ws_fut), Box::pin(notify_fut)).await {
        Either::Left((res, _)) => res,
        Either::Right((_, _)) => Err("disconnected".into()),
    }
}

pub async fn fetch_histories(
    cursor: Option<String>,
) -> Result<fetch_histories::FetchHistoriesRecentChapters, Box<dyn Error>> {
    progress::saved().await;
    Ok(post_graphql::<FetchHistories>(fetch_histories::Variables {
        first: Some(20),
        cursor,
    })
    .await?
    .recent_chapters)
}

pub async fn fetch_sources()
-> Result<std::vec::Vec<fetch_sources::FetchSourcesInstalledSources>, Box<dyn Error>> {
    Ok(post_graphql::<FetchSources>(fetch_sources::Variables {})
        .await?
        .installed_sources)
}

pub async fn fetch_all_sources() -> Result<fetch_all_sources::ResponseData, Box<dyn Error>> {
    post_graphql::<FetchAllSources>(fetch_all_sources::Variables {}).await
}

pub async fn fetch_source(
    source_id: i64,
) -> Result<fetch_source_detail::FetchSourceDetailSource, Box<dyn Error>> {
    Ok(
        post_graphql::<FetchSourceDetail>(fetch_source_detail::Variables {
            source_id: Some(source_id),
        })
        .await?
        .source,
    )
}

pub async fn set_preferences(source_id: i64, preferences: InputList) -> Result<(), Box<dyn Error>> {
    send::<SetPreferences>(set_preferences::Variables {
        source_id,
        preferences,
    })
    .await
}

pub async fn install_source(source_id: i64) -> Result<i64, Box<dyn Error>> {
    Ok(post_graphql::<InstallSource>(install_source::Variables {
        source_id: Some(source_id),
    })
    .await?
    .install_source)
}

pub async fn update_source(source_id: i64) -> Result<i64, Box<dyn Error>> {
    Ok(post_graphql::<UpdateSource>(update_source::Variables {
        source_id: Some(source_id),
    })
    .await?
    .update_source)
}

pub async fn uninstall_source(source_id: i64) -> Result<i64, Box<dyn Error>> {
    Ok(
        post_graphql::<UninstallSource>(uninstall_source::Variables {
            source_id: Some(source_id),
        })
        .await?
        .uninstall_source,
    )
}

pub async fn user_login(username: String, password: String) -> Result<String, Box<dyn Error>> {
    Ok(post_graphql::<UserLogin>(user_login::Variables {
        login: user_login::LoginInput { username, password },
    })
    .await?
    .login)
}

pub async fn fetch_users() -> Result<
    (
        fetch_user_list::FetchUserListMe,
        Vec<fetch_user_list::FetchUserListUsers>,
    ),
    Box<dyn Error>,
> {
    let var = fetch_user_list::Variables {};
    let data = post_graphql::<FetchUserList>(var).await?;
    Ok((data.me, data.users))
}

pub async fn fetch_me() -> Result<fetch_me::FetchMeMe, Box<dyn Error>> {
    Ok(post_graphql::<FetchMe>(fetch_me::Variables {}).await?.me)
}

pub async fn user_register(
    username: String,
    password: String,
    is_admin: bool,
) -> Result<(), Box<dyn Error>> {
    send::<UserRegister>(user_register::Variables {
        login: user_register::LoginInput { username, password },
        is_admin,
    })
    .await
}

pub async fn delete_user(user_id: i64) -> Result<(), Box<dyn Error>> {
    send::<DeleteUser>(delete_user::Variables { user_id }).await
}

/// Ends every session of the user and returns the token of a new one.
pub async fn change_password(
    old_password: String,
    new_password: String,
) -> Result<String, Box<dyn Error>> {
    let var = change_user_password::Variables {
        input: change_user_password::ChangePasswordInput {
            old_password,
            new_password,
        },
    };
    Ok(post_graphql::<ChangeUserPassword>(var).await?.change_password)
}

pub async fn update_profile(
    telegram_chat_id: Option<i64>,
    pushover_user_key: Option<String>,
    gotify_token: Option<String>,
) -> Result<(), Box<dyn Error>> {
    send::<UpdateProfile>(update_profile::Variables {
        input: update_profile::ProfileInput {
            telegram_chat_id,
            pushover_user_key,
            gotify_token,
        },
    })
    .await
}

pub async fn fetch_server_status()
-> Result<fetch_server_status::FetchServerStatusServerStatus, Box<dyn Error>> {
    Ok(
        post_graphql::<FetchServerStatus>(fetch_server_status::Variables {})
            .await?
            .server_status,
    )
}

pub async fn test_telegram(chat_id: i64) -> Result<(), Box<dyn Error>> {
    send::<TestTelegram>(test_telegram::Variables {
        chat_id: Some(chat_id),
    })
    .await
}

pub async fn test_pushover(user_key: &str) -> Result<(), Box<dyn Error>> {
    send::<TestPushover>(test_pushover::Variables {
        user_key: Some(user_key.to_string()),
    })
    .await
}

pub async fn test_gotify(token: &str) -> Result<(), Box<dyn Error>> {
    send::<TestGotify>(test_gotify::Variables {
        token: Some(token.to_string()),
    })
    .await
}

pub async fn mark_chapter_as_read(chapter_ids: &[i64]) -> Result<(), Box<dyn Error>> {
    send::<MarkChapterAsRead>(mark_chapter_as_read::Variables {
        chapter_ids: id_list(chapter_ids),
    })
    .await
}

pub async fn mark_chapter_as_unread(chapter_ids: &[i64]) -> Result<(), Box<dyn Error>> {
    send::<MarkChapterAsUnread>(mark_chapter_as_unread::Variables {
        chapter_ids: id_list(chapter_ids),
    })
    .await
}

pub async fn download_chapters(chapter_ids: &[i64]) -> Result<(), Box<dyn Error>> {
    send::<DownloadChapters>(download_chapters::Variables {
        ids: id_list(chapter_ids),
    })
    .await
}

pub async fn remove_downloaded_chapters(chapter_ids: &[i64]) -> Result<(), Box<dyn Error>> {
    send::<RemoveDownloadedChapters>(remove_downloaded_chapters::Variables {
        ids: id_list(chapter_ids),
    })
    .await
}

/// Own the WebSocket in the subscription future. Dropping it on navigation
/// closes the socket, and reconnecting always starts with a snapshot.
/// Set localStorage.downloadQueueDebug to "true" to log received queue JSON.
pub async fn subscribe_download_queue(
    mut receive: impl FnMut(DownloadQueueUpdate) -> bool + 'static,
) -> Result<(), Box<dyn Error>> {
    run_graphql_ws::<SubscribeDownloadQueue>(
        subscribe_download_queue::Variables {},
        move |resp| {
            let data = resp.download_queue_updates;
            if download_queue_debug_enabled()
                && let Ok(payload) = serde_json::to_string(&data)
            {
                let msg = format!(
                    "[tanoshi_web::download_queue] queue received: snapshot={} from_version={} version={} updates={} removed={} resync_required={} payload_bytes={} payload={}",
                    data.snapshot,
                    data.from_version,
                    data.version,
                    data.updates.len(),
                    data.removed_ids.len(),
                    data.resync_required,
                    payload.len(),
                    payload,
                );
                web_sys::console::debug_1(&JsValue::from_str(&msg));
            }
            let update = DownloadQueueUpdate {
                snapshot: data.snapshot,
                from_version: data.from_version,
                version: data.version,
                removed_ids: data.removed_ids,
                resync_required: data.resync_required,
                download_status: data.download_status,
                updates: data
                    .updates
                    .into_iter()
                    .map(|entry| DownloadQueue {
                        source_name: entry.source_name,
                        manga_title: entry.manga_title,
                        chapter_id: entry.chapter_id,
                        chapter_title: entry.chapter_title,
                        downloaded: entry.downloaded,
                        total: entry.total,
                        priority: entry.priority,
                        date_added: entry.date_added,
                    })
                    .collect(),
            };
            if !receive(update) {
                if download_queue_debug_enabled() {
                    web_sys::console::debug_1(&JsValue::from_str(
                        "[tanoshi_web::download_queue] queue subscription requested a fresh snapshot",
                    ));
                }
                return Ok(false);
            }
            Ok(true)
        },
    )
    .await
}

fn download_queue_debug_enabled() -> bool {
    local_storage()
        .get("downloadQueueDebug")
        .ok()
        .flatten()
        .as_deref()
        == Some("true")
}

pub async fn move_chapter_in_queue(chapter_id: i64, up: bool) -> Result<(), Box<dyn Error>> {
    send::<MoveChapterInQueue>(move_chapter_in_queue::Variables { id: chapter_id, up }).await
}

pub async fn remove_chapter_from_queue(ids: &[i64]) -> Result<(), Box<dyn Error>> {
    send::<RemoveChapterFromQueue>(remove_chapter_from_queue::Variables { ids: id_list(ids) }).await
}

pub async fn pause_download() -> Result<bool, Box<dyn Error>> {
    Ok(post_graphql::<PauseDownload>(pause_download::Variables {})
        .await?
        .pause_download)
}

pub async fn resume_download() -> Result<bool, Box<dyn Error>> {
    Ok(
        post_graphql::<ResumeDownload>(resume_download::Variables {})
            .await?
            .resume_download,
    )
}

pub async fn download_status() -> Result<bool, Box<dyn Error>> {
    Ok(
        post_graphql::<DownloadStatus>(download_status::Variables {})
            .await?
            .download_status,
    )
}

/// Returns the address where the user can sign in.
pub async fn myanimelist_login_start() -> Result<String, Box<dyn Error>> {
    Ok(
        post_graphql::<MyanimelistLoginStart>(myanimelist_login_start::Variables {})
            .await?
            .myanimelist_login_start
            .authorize_url,
    )
}

pub async fn myanimelist_login_end(code: String, state: String) -> Result<(), Box<dyn Error>> {
    send::<MyanimelistLoginEnd>(myanimelist_login_end::Variables { code, state }).await
}

pub async fn tracker_logout(tracker: String) -> Result<(), Box<dyn Error>> {
    send::<TrackerLogout>(tracker_logout::Variables { tracker }).await
}

/// Returns the address where the user can sign in.
pub async fn anilist_login_start() -> Result<String, Box<dyn Error>> {
    Ok(
        post_graphql::<AnilistLoginStart>(anilist_login_start::Variables {})
            .await?
            .anilist_login_start
            .authorize_url,
    )
}

pub async fn anilist_login_end(code: String, state: String) -> Result<(), Box<dyn Error>> {
    send::<AnilistLoginEnd>(anilist_login_end::Variables { code, state }).await
}

pub async fn search_tracker_manga(
    tracker: String,
    title: String,
) -> Result<Vec<search_tracker_manga::SearchTrackerMangaSearchTrackerManga>, Box<dyn Error>> {
    Ok(
        post_graphql::<SearchTrackerManga>(search_tracker_manga::Variables { tracker, title })
            .await?
            .search_tracker_manga,
    )
}

pub async fn track_manga(
    manga_id: i64,
    tracker: String,
    tracker_manga_id: String,
) -> Result<(), Box<dyn Error>> {
    send::<TrackManga>(track_manga::Variables {
        manga_id,
        tracker,
        tracker_manga_id,
    })
    .await
}

pub async fn untrack_manga(manga_id: i64, tracker: String) -> Result<(), Box<dyn Error>> {
    send::<UntrackManga>(untrack_manga::Variables { manga_id, tracker }).await
}

pub async fn fetch_manga_tracker_status(
    manga_id: i64,
) -> Result<
    Vec<fetch_manga_tracker_status::FetchMangaTrackerStatusMangaTrackerStatus>,
    Box<dyn Error>,
> {
    Ok(
        post_graphql::<FetchMangaTrackerStatus>(fetch_manga_tracker_status::Variables { manga_id })
            .await?
            .manga_tracker_status,
    )
}

pub async fn update_tracker_status(
    tracker: String,
    tracker_manga_id: String,
    status: Option<String>,
    score: Option<i64>,
    num_chapters_read: Option<i64>,
    start_date: Option<String>,
    finish_date: Option<String>,
) -> Result<(), Box<dyn Error>> {
    send::<UpdateTrackerStatus>(update_tracker_status::Variables {
        tracker,
        tracker_manga_id,
        status: update_tracker_status::TrackerStatusInput {
            status,
            score,
            num_chapters_read,
            start_date,
            finish_date,
        },
    })
    .await
}

pub async fn refresh_chapters(manga_id: Option<i64>, wait: bool) -> Result<(), Box<dyn Error>> {
    send::<RefreshChapters>(refresh_chapters::Variables { manga_id, wait }).await
}

/// Migrate a library manga to another source: the server moves the library
/// entry (with categories), read progress, and trackers to the manga at
/// `to_path` on `to_source_id` in one transaction. Returns what carried over.
pub async fn migrate_manga(
    from_manga_id: i64,
    to_source_id: i64,
    to_path: String,
) -> Result<migrate_manga::MigrateMangaMigrateManga, Box<dyn Error>> {
    Ok(post_graphql::<MigrateManga>(migrate_manga::Variables {
        manga_id: from_manga_id,
        to_source_id,
        to_path,
    })
    .await?
    .migrate_manga)
}
