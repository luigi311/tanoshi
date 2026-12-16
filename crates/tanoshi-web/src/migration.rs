use std::cell::RefCell;

thread_local! {
    /// The migration picked on the settings page, until the catalogue it opens
    /// takes it.
    static PICKED: RefCell<Option<MigrationState>> = const { RefCell::new(None) };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationState {
    // What we are migrating FROM (usually in your library)
    pub from_manga_id: i64,
    pub from_source_id: i64,
    pub from_title: String,

    // Where we are migrating TO
    pub to_source_id: i64,
}

/// Hands the migration to the target source's catalogue.
pub fn set(state: MigrationState) {
    PICKED.set(Some(state));
}

/// The migration handed to this source's catalogue, only once.
pub fn take(source_id: i64) -> Option<MigrationState> {
    PICKED.with_borrow_mut(|picked| picked.take_if(|state| state.to_source_id == source_id))
}

pub fn clear() {
    PICKED.take();
}

/// The message shown after a migration. A tracker is only mentioned when the old
/// manga's link was dropped for a different one.
pub fn summary(matched: i64, read: i64, ambiguous: i64, replaced_trackers: &[String]) -> String {
    let mut message = "Migration complete.".to_string();
    if read > 0 {
        let chapters = if read == 1 { "chapter" } else { "chapters" };
        message.push_str(&format!(" {matched} of {read} read {chapters} matched."));
    }
    if ambiguous > 0 {
        let matches = if ambiguous == 1 { "match" } else { "matches" };
        message.push_str(&format!(" Skipped {ambiguous} ambiguous {matches}."));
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
