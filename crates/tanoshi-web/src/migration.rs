use serde::{Deserialize, Serialize};

use crate::utils::{load_json, local_storage};

pub const MIGRATION_KEY: &str = "migration:state";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationState {
    // What we are migrating FROM (usually in your library)
    pub from_manga_id: i64,
    pub from_source_id: i64,
    pub from_title: String,

    // Where we are migrating TO
    pub to_source_id: i64,
}

/// Fails when local storage can't save it, in which case the catalogue
/// would not know it is picking a target.
pub fn set(state: &MigrationState) -> Result<(), String> {
    let value = serde_json::to_string(state).map_err(|e| e.to_string())?;
    local_storage()
        .set_item(MIGRATION_KEY, &value)
        .map_err(|e| format!("{e:?}"))
}

pub fn get() -> Option<MigrationState> {
    load_json(MIGRATION_KEY)
}

pub fn clear() {
    let _ = local_storage().delete(MIGRATION_KEY);
}

/// The message shown after a migration. A tracker is only mentioned when the old
/// manga's link was dropped for a different one.
pub fn summary(matched: i64, read: i64, replaced_trackers: &[String]) -> String {
    let mut message = "Migration complete.".to_string();
    if read > 0 {
        let chapters = if read == 1 { "chapter" } else { "chapters" };
        message.push_str(&format!(" {matched} of {read} read {chapters} matched."));
    }
    if !replaced_trackers.is_empty() {
        let names: Vec<_> = replaced_trackers
            .iter()
            .map(|tracker| match tracker.as_str() {
                "anilist" => "AniList",
                "myanimelist" => "MyAnimeList",
                other => other,
            })
            .collect();
        message.push_str(&format!(
            " Kept this manga's own {} {}.",
            names.join(" and "),
            if names.len() == 1 { "link" } else { "links" }
        ));
    }
    message
}
