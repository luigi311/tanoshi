use serde::{Deserialize, Serialize};

use crate::utils::{load_json, local_storage, save_json};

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

pub fn set(state: &MigrationState) {
    save_json(MIGRATION_KEY, state);
}

pub fn get() -> Option<MigrationState> {
    load_json(MIGRATION_KEY)
}

pub fn clear() {
    let _ = local_storage().delete(MIGRATION_KEY);
}
