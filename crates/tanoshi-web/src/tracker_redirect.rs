use dioxus::prelude::*;

use crate::login::{CONTENT_STYLE, Logo};
use crate::query;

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
            let result = match (name.as_str(), state) {
                ("myanimelist", Some(state)) => query::myanimelist_login_end(code, state).await,
                ("anilist", Some(state)) => query::anilist_login_end(code, state).await,
                (_, None) => Err(format!("no state from {name}").into()),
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
