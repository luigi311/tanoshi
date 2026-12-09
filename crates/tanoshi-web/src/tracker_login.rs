use dioxus::prelude::*;
use wasm_bindgen::UnwrapThrowExt;

use crate::common::snackbar;
use crate::login::{CONTENT_STYLE, Logo};
use crate::query;
use crate::utils::{session_storage, window};

/// Starts a tracker OAuth flow and leaves for the tracker's sign-in page.
#[component]
pub fn TrackerLogin(tracker: String) -> Element {
    let name = tracker.clone();
    use_future(move || {
        let name = name.clone();
        async move {
            let authorize_url = match name.as_str() {
                "myanimelist" => query::myanimelist_login_start().await.and_then(|session| {
                    let saved = session_storage().is_some_and(|storage| {
                        storage.set("csrf-state", &session.csrf_state).is_ok()
                            && session.pkce_code_verifier.as_ref().is_none_or(|verifier| {
                                storage.set("pkce-code-verifier", verifier).is_ok()
                            })
                    });
                    if saved {
                        Ok(session.authorize_url)
                    } else {
                        Err("session storage is not available".into())
                    }
                }),
                "anilist" => query::anilist_login_start()
                    .await
                    .map(|session| session.authorize_url),
                _ => return,
            };
            match authorize_url {
                Ok(url) => window().location().replace(&url).unwrap_throw(),
                Err(e) => snackbar::show(format!("error redirecting: {e}")),
            }
        }
    });

    rsx! {
        div { class: "content", style: CONTENT_STYLE,
            Logo {}
            div { style: "padding: 0.5rem; margin: 0.5rem; text-align: center;",
                "Redirecting to {tracker}"
            }
        }
    }
}
