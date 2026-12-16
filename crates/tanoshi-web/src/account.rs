//! Whose data the browser holds. Anyone can sign in next, so whatever belongs to
//! one account is saved along with its user id.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;

use crate::{catalogue, catalogue_list, common::snackbar, migration, query, storage};

pub const TOKEN_KEY: &str = "token";

/// Read the persistent account ID from the token to tell accounts apart.
/// The server checks the token on every request.
pub fn user_id() -> Option<i64> {
    #[derive(Deserialize)]
    struct Session {
        sub: i64,
        // Absent from sessions issued before accounts had permanent IDs.
        account_id: Option<i64>,
    }
    let token = query::current_token();
    let session = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    serde_json::from_slice::<Session>(&session)
        .ok()
        .map(|session| session.account_id.unwrap_or(session.sub))
}

/// Whether data saved for `user_id` belongs to the signed in user.
pub fn is_current(user_id: Option<i64>) -> bool {
    user_id.is_some() && user_id == self::user_id()
}

/// Keeps the session, only on this page if the browser refuses to store it.
pub fn save_token(token: &str) {
    let saved = storage::set(TOKEN_KEY, token) || {
        // An older token must not come back with the next page.
        storage::delete(TOKEN_KEY);
        storage::set(TOKEN_KEY, token)
    };
    if !saved {
        snackbar::show(
            "Your browser can't save your sign-in, so it ends when you close or reload this page"
                .to_string(),
        );
    }
}

/// Drops what the pages kept for going back to them.
pub fn clear_page_data() {
    storage::delete(catalogue::STORAGE_KEY);
    catalogue_list::clear_saved();
    migration::clear();
}
