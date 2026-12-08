use dioxus::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Notification, NotificationPermission};

use crate::common::snackbar;
use crate::query;
use crate::route::Route;
use crate::utils::{local_storage, use_loader};

const FORM_STYLE: &str = "display: flex; flex-direction: column; max-width: 1024px; margin-left: auto; margin-right: auto; margin-bottom: 0.5rem; padding: 0.5rem; border-radius: 0.5rem; border: var(--list-group-border);";
const TITLE_STYLE: &str = "margin-left: 0.25rem; margin-bottom: 0.5rem;";
const ERROR_STYLE: &str = "margin-left: 0.5rem; margin-right: 0.5rem; color: red;";

#[derive(Clone, Default, PartialEq)]
struct Me {
    telegram_chat_id: Option<String>,
    pushover_user_key: Option<String>,
    gotify_token: Option<String>,
    myanimelist_status: bool,
    anilist_status: bool,
}

/// The signed in user's settings: password, notifications and trackers.
#[component]
pub fn Profile() -> Element {
    let loader = use_loader();
    let mut me = use_signal(Me::default);
    let fetch_me = move || {
        loader.load(async move {
            match query::fetch_me().await {
                Ok(result) => me.set(Me {
                    telegram_chat_id: result.telegram_chat_id.map(|id| id.to_string()),
                    pushover_user_key: result.pushover_user_key,
                    gotify_token: result.gotify_token,
                    myanimelist_status: result.myanimelist_status,
                    anilist_status: result.anilist_status,
                }),
                Err(err) => snackbar::show(format!("{err}")),
            }
        })
    };
    use_hook(fetch_me);

    rsx! {
        div {
            ChangePassword {}
            NotificationSettings { me }
            TrackerSettings {
                myanimelist: me.read().myanimelist_status,
                anilist: me.read().anilist_status,
                on_logout: move |tracker: &'static str| {
                    loader.load(async move {
                        match query::tracker_logout(tracker.to_string()).await {
                            Ok(_) => fetch_me(),
                            Err(err) => snackbar::show(format!("{err}")),
                        }
                    })
                },
            }
            div {
                style: "max-width: 1024px; margin-left: auto; margin-right: auto;",
                onclick: |_| {
                    let _ = local_storage().delete("token");
                    navigator().push(Route::Login {});
                },
                button { class: "uninstall-btn", span { "Logout" } }
            }
        }
    }
}

#[component]
fn ChangePassword() -> Element {
    let loader = use_loader();
    let mut old_password = use_signal(String::new);
    let mut new_password = use_signal(String::new);
    let mut confirm_password = use_signal(String::new);
    let mismatch = confirm_password() != new_password();
    let too_short = new_password().len() < 8;

    rsx! {
        form {
            style: FORM_STYLE,
            onsubmit: move |e| {
                e.prevent_default();
                loader.load(async move {
                    if let Err(e) = query::change_password(old_password(), new_password()).await {
                        snackbar::show(format!("change password error: {e}"));
                    }
                });
            },
            span { style: TITLE_STYLE, "Change Password" }
            input {
                r#type: "password",
                placeholder: "Current Password",
                autocomplete: "current-password",
                value: "{old_password}",
                oninput: move |e| old_password.set(e.value()),
            }
            if mismatch {
                span { style: ERROR_STYLE, "Password do not match" }
            }
            if too_short {
                span { style: ERROR_STYLE, "Minimum password length is 8" }
            }
            input {
                class: if mismatch { "error" },
                r#type: "password",
                placeholder: "New Password",
                autocomplete: "new-password",
                value: "{new_password}",
                oninput: move |e| new_password.set(e.value()),
            }
            input {
                class: if mismatch { "error" },
                r#type: "password",
                placeholder: "Confirm Password",
                autocomplete: "new-password",
                value: "{confirm_password}",
                oninput: move |e| confirm_password.set(e.value()),
            }
            div { style: "display: flex; justify-content: flex-end; margin-top: 0.5rem;",
                input {
                    r#type: "submit",
                    value: "Submit",
                    disabled: mismatch || confirm_password().len() < 8,
                }
            }
        }
    }
}

#[component]
fn NotificationSettings(me: Signal<Me>) -> Element {
    let loader = use_loader();

    let test_browser_notification = move |_| {
        loader.load(async move {
            match Notification::permission() {
                NotificationPermission::Denied => {
                    snackbar::show("Notification perimission is not granted".to_string());
                }
                NotificationPermission::Granted => {
                    let _ = Notification::new("Notification enabled");
                }
                _ => {
                    let Ok(promise) = Notification::request_permission() else {
                        return;
                    };
                    if let Ok(value) = JsFuture::from(promise).await {
                        let permission = NotificationPermission::from_js_value(&value)
                            .unwrap_or(NotificationPermission::Default);
                        debug!("notification: {permission:?}");
                        if permission == NotificationPermission::Granted {
                            let _ = Notification::new("Notification enabled");
                        }
                    }
                }
            }
        })
    };

    let test_telegram = move |_| {
        let chat_id = me
            .read()
            .telegram_chat_id
            .as_ref()
            .map(|id| id.parse().unwrap_or_default());
        if let Some(chat_id) = chat_id {
            loader.load(async move {
                if let Err(err) = query::test_telegram(chat_id).await {
                    snackbar::show(format!("{err}"));
                }
            });
        }
    };
    let test_pushover = move |_| {
        if let Some(user_key) = me.read().pushover_user_key.clone() {
            loader.load(async move {
                if let Err(err) = query::test_pushover(&user_key).await {
                    snackbar::show(format!("{err}"));
                }
            });
        }
    };
    let test_gotify = move |_| {
        if let Some(token) = me.read().gotify_token.clone() {
            loader.load(async move {
                if let Err(err) = query::test_gotify(&token).await {
                    snackbar::show(format!("{err}"));
                }
            });
        }
    };

    let telegram = me.read().telegram_chat_id.clone().unwrap_or_default();
    let pushover = me.read().pushover_user_key.clone().unwrap_or_default();
    let gotify = me.read().gotify_token.clone().unwrap_or_default();
    rsx! {
        form {
            class: "content",
            style: FORM_STYLE,
            onsubmit: move |e| {
                e.prevent_default();
                loader.load(async move {
                    let (telegram_chat_id, pushover_user_key, gotify_token) = {
                        let me = me.read();
                        (
                            me.telegram_chat_id.as_ref().and_then(|id| id.parse().ok()),
                            me.pushover_user_key.clone(),
                            me.gotify_token.clone(),
                        )
                    };
                    if let Err(e) = query::update_profile(telegram_chat_id, pushover_user_key, gotify_token).await {
                        snackbar::show(format!("update profile error: {e}"));
                    }
                });
            },
            span { style: TITLE_STYLE, "Notification" }
            div { style: "display: flex; justify-content: flex-end; margin-right: 0.5rem; margin-top: 0.5rem;",
                input {
                    r#type: "button",
                    value: "Test Browser Notification",
                    onclick: test_browser_notification,
                }
            }
            div { style: "display: flex;",
                input {
                    style: "width: 100%",
                    r#type: "text",
                    placeholder: "Telegram chat id, get from telegram bot",
                    value: "{telegram}",
                    oninput: move |e| me.write().telegram_chat_id = Some(e.value()),
                }
                input { r#type: "button", value: "Test", onclick: test_telegram }
            }
            div { style: "display: flex;",
                input {
                    style: "width: 100%",
                    r#type: "text",
                    placeholder: "Pushover user key, get from pushover dashboard",
                    value: "{pushover}",
                    oninput: move |e| me.write().pushover_user_key = Some(e.value()),
                }
                input { r#type: "button", value: "Test", onclick: test_pushover }
            }
            div { style: "display: flex;",
                input {
                    style: "width: 100%",
                    r#type: "text",
                    placeholder: "Gotify token, get from Gotify dashboard",
                    value: "{gotify}",
                    oninput: move |e| me.write().gotify_token = Some(e.value()),
                }
                input { r#type: "button", value: "Test", onclick: test_gotify }
            }
            div { style: "display: flex; justify-content: flex-end; margin-top: 0.5rem;",
                input { r#type: "submit", value: "Submit" }
            }
        }
    }
}

#[component]
fn TrackerSettings(
    myanimelist: bool,
    anilist: bool,
    on_logout: EventHandler<&'static str>,
) -> Element {
    rsx! {
        form { class: "content", style: FORM_STYLE,
            span { style: TITLE_STYLE, "Tracker" }
            TrackerRow {
                id: "myanimelist",
                name: "MyAnimeList",
                icon: "https://myanimelist.net/img/common/pwa/launcher-icon-0-75x.png",
                logged_in: myanimelist,
                on_logout,
            }
            TrackerRow {
                id: "anilist",
                name: "AniList",
                icon: "https://upload.wikimedia.org/wikipedia/commons/6/61/AniList_logo.svg",
                logged_in: anilist,
                on_logout,
            }
        }
    }
}

#[component]
fn TrackerRow(
    id: &'static str,
    name: &'static str,
    icon: &'static str,
    logged_in: bool,
    on_logout: EventHandler<&'static str>,
) -> Element {
    rsx! {
        div { id, style: "display: flex; margin-bottom: 0.5rem;",
            div { style: "display: flex; align-items: center; width: 100%;",
                img { style: "height: 20px; width: 20px; margin-right: 0.5rem;", src: icon }
                span { "{name}" }
            }
            if logged_in {
                button {
                    style: "color: red",
                    onclick: move |e| {
                        e.prevent_default();
                        on_logout.call(id);
                    },
                    "Logout"
                }
            } else {
                a {
                    class: "button",
                    href: Route::tracker_login(id).to_string(),
                    target: "_blank",
                    "Login"
                }
            }
        }
    }
}
