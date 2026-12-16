//! Local storage, which a browser can deny or stop accepting writes to. What it
//! refuses still counts on this page, until the page is closed.

use std::{cell::RefCell, collections::HashMap};

use web_sys::Storage;

use crate::utils::window;

thread_local! {
    static STORAGE: Option<Storage> = window().local_storage().ok().flatten();
    /// The values that could not be saved, and `None` for those that could not
    /// be deleted.
    static REFUSED: RefCell<HashMap<String, Option<String>>> = RefCell::default();
}

pub fn get(key: &str) -> Option<String> {
    if let Some(value) = REFUSED.with_borrow(|refused| refused.get(key).cloned()) {
        return value;
    }
    STORAGE.with(|storage| storage.as_ref()?.get_item(key).ok().flatten())
}

/// Returns whether the value outlives this page.
pub fn set(key: &str, value: &str) -> bool {
    let saved = STORAGE.with(|storage| {
        storage
            .as_ref()
            .is_some_and(|storage| storage.set_item(key, value).is_ok())
    });
    remember(key, saved, || Some(value.to_string()));
    saved
}

pub fn delete(key: &str) {
    let deleted = STORAGE.with(|storage| {
        // Without storage there is nothing to delete.
        storage.as_ref().is_none_or(|storage| {
            storage.remove_item(key).is_ok() || matches!(storage.get_item(key), Ok(None))
        })
    });
    remember(key, deleted, || None);
}

/// Whether a deleted value is still stored, and comes back with the next page.
pub fn is_left_behind(key: &str) -> bool {
    REFUSED.with_borrow(|refused| refused.get(key) == Some(&None))
}

/// Follows what another tab just stored instead of this page's own value.
pub fn follow_other_tabs(key: &str) {
    REFUSED.with_borrow_mut(|refused| refused.remove(key));
}

fn remember(key: &str, stored: bool, value: impl FnOnce() -> Option<String>) {
    REFUSED.with_borrow_mut(|refused| {
        if stored {
            refused.remove(key);
        } else {
            refused.insert(key.to_string(), value());
        }
    });
}
