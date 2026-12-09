use dioxus::prelude::*;

use crate::login::{CONTENT_STYLE, Logo};
use crate::query;
use crate::utils::session_storage;

#[derive(Debug, Clone, PartialEq, Eq)]
enum AuthorizationState {
    Authorizing,
    Success,
    Failed(String),
}

/// Finishes a tracker OAuth flow with the code the tracker redirected with.
#[component]
pub fn TrackerRedirect(tracker: String, code: String, state: Option<String>) -> Element {
    let name = tracker.clone();
    let authorization = use_resource(move || {
        let (name, code, state) = (name.clone(), code.clone(), state.clone());
        async move {
            let result = match name.as_str() {
                "myanimelist" => {
                    // The callback's state is checked before storage, which
                    // the browser can deny.
                    let session = state.as_ref().and_then(|_| session_storage());
                    let stored = |key| session.as_ref()?.get(key).ok().flatten();
                    match (state, stored("csrf-state"), stored("pkce-code-verifier")) {
                        (Some(state), Some(csrf_state), Some(pkce_code_verifier)) => {
                            query::myanimelist_login_end(
                                code,
                                state,
                                csrf_state,
                                pkce_code_verifier,
                            )
                            .await
                        }
                        (None, ..) => Err("no state code".into()),
                        _ => Err("no login session, start again".into()),
                    }
                }
                "anilist" => query::anilist_login_end(code).await,
                _ => Err("unknown tracker".into()),
            };
            match result {
                Ok(()) => AuthorizationState::Success,
                Err(e) => AuthorizationState::Failed(e.to_string()),
            }
        }
    });
    let authorization = authorization
        .read()
        .clone()
        .unwrap_or(AuthorizationState::Authorizing);

    rsx! {
        div { class: "content", style: CONTENT_STYLE,
            Logo {}
            div { style: "padding: 0.5rem; margin: 0.5rem; text-align: center;",
                match authorization {
                    AuthorizationState::Authorizing => format!("Authorizing {tracker}..."),
                    AuthorizationState::Success => {
                        format!("Authorization {tracker} success. You can close this window")
                    }
                    AuthorizationState::Failed(e) => format!("Authorization {tracker} failed: {e}"),
                }
            }
        }
    }
}
