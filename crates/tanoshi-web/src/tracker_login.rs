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
                "myanimelist" => query::myanimelist_login_start().await.map(|session| {
                    let session_storage = session_storage();
                    session_storage
                        .set("csrf-state", &session.csrf_state)
                        .unwrap_throw();
                    if let Some(pkce_code_verifier) = session.pkce_code_verifier {
                        session_storage
                            .set("pkce-code-verifier", &pkce_code_verifier)
                            .unwrap_throw();
                    }
                    session.authorize_url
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
