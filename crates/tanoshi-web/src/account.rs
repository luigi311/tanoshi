//! Whose data the browser holds. Anyone can sign in next, so whatever belongs to
//! one account is saved along with its user id.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;

use crate::{catalogue, catalogue_list, migration, query, utils::local_storage};

/// The signed in user's id, read from the stored token. The server checks the
/// token; this only tells accounts apart.
pub fn user_id() -> Option<i64> {
    #[derive(Deserialize)]
    struct Session {
        sub: i64,
    }
    let token = query::current_token();
    let session = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    serde_json::from_slice::<Session>(&session)
        .ok()
        .map(|session| session.sub)
}

/// Whether data saved for `user_id` belongs to the signed in user.
pub fn is_current(user_id: Option<i64>) -> bool {
    user_id.is_some() && user_id == self::user_id()
}

/// Drops what the pages kept for going back to them.
pub fn clear_page_data() {
    let _ = local_storage().delete(catalogue::STORAGE_KEY);
    catalogue_list::clear_saved();
    migration::clear();
}
