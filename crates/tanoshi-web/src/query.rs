use futures::future::{Either, select};
use gloo_timers::future::TimeoutFuture;
use graphql_client::GraphQLQuery;
use std::{collections::HashMap, error::Error};
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::JsFuture;

use crate::{
    common::{Cover, DownloadQueue, DownloadQueueUpdate, Input},
    utils::{graphql_host, graphql_ws_host, local_storage},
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
    // Non-2xx responses can still carry GraphQL errors, so always try to
    // parse the body and only fall back to the HTTP status if that fails.
    let response: graphql_client::Response<Q::ResponseData> =
        serde_json::from_str(&response_body).map_err(|e| parse_error(status, e))?;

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

/// POST a JSON body to the GraphQL endpoint with the browser's fetch and
/// return the HTTP status and raw response text.
async fn post_json(body: String) -> Result<(u16, String), Box<dyn Error>> {
    let token = local_storage()
        .get("token")
        .unwrap_throw()
        .unwrap_or_default();

    let headers = web_sys::Headers::new().map_err(js_error)?;
    headers
        .set("Content-Type", "application/json")
        .map_err(js_error)?;
    if !token.is_empty() {
        headers
            .set("Authorization", &format!("Bearer {token}"))
            .map_err(js_error)?;
    }

    // Held until the body is read so dropping the future at either await
    // aborts the request.
    let abort = AbortOnDrop(web_sys::AbortController::new().map_err(js_error)?);

    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(&body));
    init.set_signal(Some(&abort.0.signal()));

    let response: web_sys::Response =
        JsFuture::from(crate::utils::window().fetch_with_str_and_init(&graphql_host(), &init))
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
    let var = browse_favorites::Variables { category_id };
    let data = post_graphql::<BrowseFavorites>(var).await?;

    Ok(data
        .library
        .iter()
        .map(|item| {
            Cover::new(
                item.id,
                item.source.id,
                item.path.clone(),
                item.title.clone(),
                item.cover_url.clone(),
                false,
                item.last_read_at.as_ref().and_then(|read_at| {
                    chrono::NaiveDateTime::parse_from_str(read_at, "%Y-%m-%dT%H:%M:%S%.f").ok()
                }),
                item.unread_chapter_count,
            )
        })
        .collect())
}

pub async fn fetch_manga_by_source_path(
    source_id: i64,
    path: String,
) -> Result<fetch_manga_by_source_path::FetchMangaBySourcePathMangaBySourcePath, Box<dyn Error>> {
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

pub async fn update_page_read_at(
    chapter_id: i64,
    page: i64,
    is_complete: bool,
) -> Result<(), Box<dyn Error>> {
    send::<UpdatePageReadAt>(update_page_read_at::Variables {
        chapter_id: Some(chapter_id),
        page: Some(page),
        is_complete: Some(is_complete),
    })
    .await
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

pub async fn subscribe_recent_updates() -> Result<(), Box<dyn Error>> {
    use futures::StreamExt;
    use graphql_ws_client::{Client, graphql::StreamingOperation};
    use web_sys::{Notification, NotificationOptions};

    let token = local_storage()
        .get("token")
        .map_err(|error| format!("Cannot read sign-in token: {error:?}"))?
        .unwrap_or_default();
    let connect = async {
        let socket =
            ws_stream_wasm::WsMeta::connect(graphql_ws_host(), Some(vec!["graphql-transport-ws"]))
                .await?;
        let connection = graphql_ws_client::ws_stream_wasm::Connection::new(socket).await;
        // The server rejects connections without the sign-in token. The
        // stream drives the connection, so the socket lives as long as it
        // does, and keep alive pings end it when the connection silently
        // drops.
        Ok::<_, Box<dyn Error>>(
            Client::build(connection)
                .payload(serde_json::json!({ "token": token }))?
                .keep_alive_interval(std::time::Duration::from_secs(15))
                .subscribe(StreamingOperation::<SubscribeChapterUpdates>::new(
                    subscribe_chapter_updates::Variables {},
                ))
                .await?,
        )
    };
    let mut stream = match select(Box::pin(connect), Box::pin(TimeoutFuture::new(10_000))).await {
        Either::Left((result, _)) => result?,
        Either::Right(_) => return Err("connection timed out".into()),
    };

    let mut updates = HashMap::<String, Vec<String>>::new();
    loop {
        let selected = select(stream.next(), TimeoutFuture::new(1_000)).await;
        match selected {
            Either::Left((val, timeout)) => {
                drop(timeout);
                // Every way the stream ends is an error, so the caller logs
                // why before reconnecting.
                let item = match val {
                    Some(Ok(item)) => item,
                    Some(Err(error)) => return Err(error.into()),
                    None => return Err("disconnected".into()),
                };
                if let Some(errors) = item.errors {
                    return Err(errors
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                        .into());
                }
                if let Some(data) = item.data.map(|data| data.recent_updates_subscription) {
                    updates
                        .entry(data.manga_title.clone())
                        .and_modify(|chapters| chapters.push(data.chapter_title.clone()))
                        .or_insert(vec![data.chapter_title.clone()]);
                }
            }
            Either::Right((_, _)) => {
                for (manga_title, chapters) in updates.iter() {
                    let opts = NotificationOptions::new();
                    if chapters.len() > 1 {
                        opts.set_body(&format!("{} chapter updates", chapters.len()));
                    } else if chapters.len() == 1 {
                        opts.set_body(&chapters[0]);
                    } else {
                        opts.set_body("no chapter updates");
                    }

                    // Throws where pages cannot construct notifications,
                    // such as Chrome on Android.
                    if let Err(error) = Notification::new_with_options(manga_title, &opts) {
                        warn!("cannot show notification: {error:?}");
                    }
                }
                updates.clear();
            }
        }
    }
}

pub async fn fetch_histories(
    cursor: Option<String>,
) -> Result<fetch_histories::FetchHistoriesRecentChapters, Box<dyn Error>> {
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

pub async fn change_password(
    old_password: String,
    new_password: String,
) -> Result<(), Box<dyn Error>> {
    send::<ChangeUserPassword>(change_user_password::Variables {
        input: change_user_password::ChangePasswordInput {
            old_password,
            new_password,
        },
    })
    .await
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

/// Own the connection and its actor in the subscription future. Dropping it on
/// navigation closes the socket, and reconnecting always starts with a snapshot.
/// Set localStorage.downloadQueueDebug to "true" to log received queue JSON.
pub async fn subscribe_download_queue(
    mut receive: impl FnMut(DownloadQueueUpdate) -> bool,
) -> Result<(), Box<dyn Error>> {
    use futures::StreamExt;
    use graphql_ws_client::{Client, graphql::StreamingOperation};

    let token = local_storage()
        .get("token")
        .map_err(|error| format!("Cannot read sign-in token: {error:?}"))?
        .unwrap_or_default();
    let connect = async {
        let socket =
            ws_stream_wasm::WsMeta::connect(graphql_ws_host(), Some(vec!["graphql-transport-ws"]))
                .await?;
        let connection = graphql_ws_client::ws_stream_wasm::Connection::new(socket).await;
        let operation = StreamingOperation::<SubscribeDownloadQueue>::new(
            subscribe_download_queue::Variables {},
        );
        Ok::<_, Box<dyn Error>>(
            Client::build(connection)
                .payload(serde_json::json!({ "token": token }))?
                .keep_alive_interval(std::time::Duration::from_secs(15))
                .subscribe(operation)
                .await?,
        )
    };
    let mut stream = match select(Box::pin(connect), Box::pin(TimeoutFuture::new(10_000))).await {
        Either::Left((result, _)) => result?,
        Either::Right(_) => return Err("Queue subscription connection timed out".into()),
    };
    while let Some(response) = stream.next().await {
        let response = response?;
        if let Some(errors) = response.errors {
            return Err(errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
                .into());
        }
        let data = response
            .data
            .ok_or("Queue subscription returned no data")?
            .download_queue_updates;
        // The WASM logger enables debug by default, so payload logging also
        // requires an explicit opt-in. Read it per message to allow toggling
        // from the browser console without reloading or reconnecting.
        if download_queue_debug_enabled()
            && let Ok(payload) = serde_json::to_string(&data)
        {
            debug!(
                target: "tanoshi_web::download_queue",
                "queue received: snapshot={} from_version={} version={} updates={} removed={} resync_required={} payload_bytes={} payload={}",
                data.snapshot,
                data.from_version,
                data.version,
                data.updates.len(),
                data.removed_ids.len(),
                data.resync_required,
                payload.len(),
                payload,
            );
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
                debug!(target: "tanoshi_web::download_queue", "queue subscription requested a fresh snapshot");
            }
            return Err("Queue subscription needs a fresh snapshot".into());
        }
    }
    Err("Queue subscription disconnected".into())
}

fn download_queue_debug_enabled() -> bool {
    log::log_enabled!(target: "tanoshi_web::download_queue", log::Level::Debug)
        && local_storage()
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

pub async fn myanimelist_login_start()
-> Result<myanimelist_login_start::MyanimelistLoginStartMyanimelistLoginStart, Box<dyn Error>> {
    Ok(
        post_graphql::<MyanimelistLoginStart>(myanimelist_login_start::Variables {})
            .await?
            .myanimelist_login_start,
    )
}

pub async fn myanimelist_login_end(
    code: String,
    state: String,
    csrf_state: String,
    pkce_code_verifier: String,
) -> Result<(), Box<dyn Error>> {
    send::<MyanimelistLoginEnd>(myanimelist_login_end::Variables {
        code,
        state,
        csrf_state,
        pkce_code_verifier,
    })
    .await
}

pub async fn tracker_logout(tracker: String) -> Result<(), Box<dyn Error>> {
    send::<TrackerLogout>(tracker_logout::Variables { tracker }).await
}

pub async fn anilist_login_start()
-> Result<anilist_login_start::AnilistLoginStartAnilistLoginStart, Box<dyn Error>> {
    Ok(
        post_graphql::<AnilistLoginStart>(anilist_login_start::Variables {})
            .await?
            .anilist_login_start,
    )
}

pub async fn anilist_login_end(code: String) -> Result<(), Box<dyn Error>> {
    send::<AnilistLoginEnd>(anilist_login_end::Variables { code }).await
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
/// `to_path` on `to_source_id` in one transaction. Returns the destination
/// manga id.
pub async fn migrate_manga(
    from_manga_id: i64,
    to_source_id: i64,
    to_path: String,
) -> Result<i64, Box<dyn Error>> {
    Ok(post_graphql::<MigrateManga>(migrate_manga::Variables {
        manga_id: from_manga_id,
        to_source_id,
        to_path,
    })
    .await?
    .migrate_manga)
}
