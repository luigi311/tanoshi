use dioxus::prelude::*;
use wasm_bindgen::UnwrapThrowExt;

use crate::app::AppState;
use crate::common::snackbar;
use crate::query;
use crate::route::Route;
use crate::utils::{local_storage, use_loader};

pub const CONTENT_STYLE: &str =
    "display: flex; flex-direction: column; max-width: 1024px; margin: auto; padding: 0.5rem;";

/// The app logo shown on the sign-in and tracker pages.
#[component]
pub fn Logo() -> Element {
    rsx! {
        img {
            style: "width: 8rem; height: 8rem; border-radius: 0.5rem; margin: auto;",
            src: "/icons/512.png",
        }
    }
}

#[component]
pub fn Login() -> Element {
    let app = use_context::<AppState>();
    let loader = use_loader();
    let mut username = use_signal(String::new);
    let mut password = use_signal(String::new);
    let activated = app.server_status.read().as_ref().map(|s| s.activated);

    let login = move |e: MouseEvent| {
        e.prevent_default();
        let (username, password) = (username(), password());
        loader.load(async move {
            match query::user_login(username, password).await {
                Ok(token) => {
                    local_storage().set("token", &token).unwrap_throw();
                    navigator().push(Route::Root {});
                    app.refresh_server_status();
                }
                Err(e) => snackbar::show(format!("Login failed: {e}")),
            }
        });
    };
    let register = move |e: MouseEvent| {
        e.prevent_default();
        let (name, pass) = (username(), password());
        loader.load(async move {
            match query::user_register(name, pass, true).await {
                Ok(_) => {
                    username.set(String::new());
                    password.set(String::new());
                    app.refresh_server_status();
                }
                Err(e) => snackbar::show(format!("Register failed: {e:?}")),
            }
        });
    };

    rsx! {
        div { class: "main",
            div { class: "topbar" }
            div { class: "topbar-spacing" }
            div { class: "content", style: CONTENT_STYLE,
                Logo {}
                if activated == Some(false) {
                    div { style: "color: white; background-color: var(--primary-color); border-radius: 0.5rem; padding: 0.5rem; margin: 0.5rem;",
                        "Server is not activated, activate by create an account"
                    }
                }
                form {
                    style: "display: flex; flex-direction: column;",
                    onsubmit: move |e| e.prevent_default(),
                    input {
                        r#type: "username",
                        placeholder: "Username",
                        value: "{username}",
                        oninput: move |e| username.set(e.value()),
                    }
                    input {
                        r#type: "password",
                        placeholder: "Password",
                        value: "{password}",
                        oninput: move |e| password.set(e.value()),
                    }
                    div { style: "display: flex; justify-content: flex-end;",
                        match activated {
                            Some(true) => rsx! { button { onclick: login, "Login" } },
                            Some(false) => rsx! { button { onclick: register, "Create Account" } },
                            None => rsx! {},
                        }
                    }
                }
            }
        }
    }
}
