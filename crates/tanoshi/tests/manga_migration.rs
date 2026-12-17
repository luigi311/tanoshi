//! Moving a library entry from one manga to another.

use std::{fs, path::PathBuf};

use tanoshi::{
    domain::{
        entities::library::MangaMigration,
        services::library::{LibraryError, LibraryService},
    },
    infrastructure::{
        database::{Pool, establish_connection},
        domain::repositories::library::LibraryRepositoryImpl,
    },
};

/// User 1 moves manga 1 to manga 2. User 2 has manga 1 in a category too.
const SEED: &str = "
INSERT INTO user (id, username, password) VALUES (1, 'reader', 'unused'), (2, 'other', 'unused');
INSERT INTO manga (id, source_id, title, path, cover_url, date_added) VALUES
    (1, 1, 'Old', '/old', '', CURRENT_TIMESTAMP),
    (2, 2, 'New', '/new', '', CURRENT_TIMESTAMP);
INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added) VALUES
    (1, 1, 1, 'One', '/old/1', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
    (2, 2, 2, 'One', '/new/1', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);
INSERT INTO user_category (id, user_id, name) VALUES
    (1, 1, 'Action'), (2, 1, 'Weekly'), (3, 1, 'Favorites'), (4, 2, 'Theirs');
INSERT INTO user_library (id, user_id, manga_id) VALUES (10, 1, 1), (20, 2, 1);
INSERT INTO library_category (library_id, category_id) VALUES (10, 1), (10, 2), (20, 4);
INSERT INTO user_history (user_id, chapter_id, last_page) VALUES (1, 1, 5);
INSERT INTO tracker_manga (user_id, manga_id, tracker, tracker_manga_id) VALUES (1, 1, 'anilist', '77');
";

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    service: LibraryService<LibraryRepositoryImpl>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    async fn new(extra: &'static str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-manga-migration-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        for statements in [SEED, extra] {
            sqlx::raw_sql(statements)
                .execute(pool.write())
                .await
                .unwrap();
        }
        let service = LibraryService::new(LibraryRepositoryImpl::new(pool.clone()));
        Self { dir, pool, service }
    }

    /// `(user, manga, category)` for every library entry.
    async fn library(&self) -> Vec<(i64, i64, Option<i64>)> {
        sqlx::query_as(
            "SELECT user_id, manga_id, category_id FROM user_library
             LEFT JOIN library_category ON library_id = id
             ORDER BY user_id, manga_id, category_id",
        )
        .fetch_all(self.pool.read())
        .await
        .unwrap()
    }

    /// Reading history and trackers as `(manga, value)`.
    async fn progress(&self) -> Vec<(i64, String)> {
        sqlx::query_as(
            "SELECT manga_id, 'page ' || last_page FROM user_history
             UNION ALL SELECT manga_id, tracker_manga_id FROM tracker_manga ORDER BY 1, 2",
        )
        .fetch_all(self.pool.read())
        .await
        .unwrap()
    }
}

const OTHER_USER: (i64, i64, Option<i64>) = (2, 1, Some(4));

#[tokio::test]
async fn a_destination_without_readable_chapters_changes_nothing() {
    for empty in [
        "DELETE FROM chapter WHERE manga_id = 2",
        "UPDATE chapter SET removed_at = CURRENT_TIMESTAMP WHERE manga_id = 2",
    ] {
        let fixture = Fixture::new(empty).await;
        let library = fixture.library().await;
        let progress = fixture.progress().await;

        let error = fixture.service.migrate_manga(1, 1, 2).await.unwrap_err();

        assert!(matches!(error, LibraryError::EmptyDestination), "{error}");
        assert_eq!(fixture.library().await, library);
        assert_eq!(fixture.progress().await, progress);

        // It works once the source has chapters.
        sqlx::query(
            "INSERT INTO chapter (source_id, manga_id, title, path, number, uploaded, date_added)
             VALUES (2, 2, 'Two', '/new/2', 2, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .execute(fixture.pool.write())
        .await
        .unwrap();
        fixture.service.migrate_manga(1, 1, 2).await.unwrap();
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn categories_move_with_the_library_entry() {
    let fixture = Fixture::new("").await;
    fixture.service.migrate_manga(1, 1, 2).await.unwrap();
    assert_eq!(
        fixture.library().await,
        [(1, 2, Some(1)), (1, 2, Some(2)), OTHER_USER]
    );
    assert_eq!(
        fixture.progress().await,
        [
            (1, "page 5".to_string()),
            (2, "77".to_string()),
            (2, "page 5".to_string())
        ]
    );
    fixture.pool.close().await;
}

#[tokio::test]
async fn categories_merge_when_the_destination_is_already_in_the_library() {
    // The destination shares "Weekly" and has "Favorites" of its own.
    let fixture = Fixture::new(
        "INSERT INTO user_library (id, user_id, manga_id) VALUES (11, 1, 2);
         INSERT INTO library_category (library_id, category_id) VALUES (11, 2), (11, 3);",
    )
    .await;
    let merged = [
        (1, 2, Some(1)),
        (1, 2, Some(2)),
        (1, 2, Some(3)),
        OTHER_USER,
    ];
    fixture.service.migrate_manga(1, 1, 2).await.unwrap();
    assert_eq!(fixture.library().await, merged);
    fixture.service.migrate_manga(1, 1, 2).await.unwrap();
    assert_eq!(fixture.library().await, merged);
    fixture.pool.close().await;
}

#[tokio::test]
async fn the_result_counts_matches_and_replaced_trackers() {
    // Chapter 1 matches by number and 3 by title, as the one with its number
    // can't be read; 4 has no match and 5 is unread. 8 matches by number,
    // although an earlier one has its title, and prefers the listed chapter
    // to the downloaded one. MyAnimeList has the same entry on both manga,
    // AniList doesn't.
    let fixture = Fixture::new(
        "INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added) VALUES
             (3, 1, 1, 'Side story', '/old/3', 3, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (4, 1, 1, 'Only here', '/old/4', 4, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (5, 1, 1, 'Unread', '/old/5', 5, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (6, 2, 2, 'SIDE STORY', '/new/6', 30, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (7, 2, 2, 'Removed', '/new/7', 3, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (8, 1, 1, 'Side story', '/old/8', 8, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (9, 2, 2, 'Eight', '/new/9', 8, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (10, 2, 2, 'Eight', '/new/10', 8, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);
         UPDATE chapter SET removed_at = CURRENT_TIMESTAMP WHERE id IN (7, 9);
         UPDATE chapter SET downloaded_path = '/9.cbz' WHERE id = 9;
         INSERT INTO user_history (user_id, chapter_id, last_page) VALUES (1, 3, 1), (1, 4, 1), (2, 5, 1), (1, 8, 1);
         INSERT INTO tracker_manga (user_id, manga_id, tracker, tracker_manga_id) VALUES
             (1, 2, 'anilist', '88'), (1, 1, 'myanimelist', '9'), (1, 2, 'myanimelist', '9');",
    )
    .await;
    let migration = fixture.service.migrate_manga(1, 1, 2).await.unwrap();
    assert_eq!(
        migration,
        MangaMigration {
            read_chapters: 4,
            matched_chapters: 3,
            ambiguous_chapters: 0,
            replaced_trackers: vec!["anilist".into()],
        }
    );
    // The count agrees with what was copied, and the destination's links stay.
    let copied: Vec<i64> = sqlx::query_scalar(
        "SELECT chapter_id FROM user_history WHERE user_id = 1 AND manga_id = 2 ORDER BY 1",
    )
    .fetch_all(fixture.pool.read())
    .await
    .unwrap();
    assert_eq!(copied, [2, 6, 10]);
    let links: Vec<(i64, String)> =
        sqlx::query_as("SELECT manga_id, tracker_manga_id FROM tracker_manga ORDER BY 2")
            .fetch_all(fixture.pool.read())
            .await
            .unwrap();
    assert_eq!(links, [(2, "88".to_string()), (2, "9".to_string())]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn repeated_titles_do_not_compete_with_number_matches() {
    let fixture = Fixture::new(
        "WITH RECURSIVE numbers(i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM numbers WHERE i < 1000)
         INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added)
         SELECT i+5, 1, 1, 'One', '/old/'||i, i, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP FROM numbers
         UNION ALL
         SELECT i+2000, 2, 2, 'One', '/new/'||i, i, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP FROM numbers;
         INSERT INTO user_history (user_id, chapter_id, last_page)
         SELECT 1, id, 2 FROM chapter WHERE manga_id = 1 AND id > 1;",
    ).await;
    let result = fixture.service.migrate_manga(1, 1, 2).await.unwrap();
    assert_eq!(result.matched_chapters, 1000);
    assert_eq!(result.ambiguous_chapters, 0);
    fixture.pool.close().await;
}

#[tokio::test]
async fn migration_skips_ambiguous_matches_in_both_directions() {
    let fixture = Fixture::new(
        "INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added) VALUES
             (3, 2, 2, 'Alternate', '/new/3', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (4, 1, 1, 'Part A', '/old/4', 2, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (5, 1, 1, 'Part B', '/old/5', 2, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
             (6, 2, 2, 'Two', '/new/6', 2, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);
         INSERT INTO user_history (user_id, chapter_id, last_page) VALUES (1, 4, 1), (1, 5, 8);",
    ).await;
    let result = fixture.service.migrate_manga(1, 1, 2).await.unwrap();
    assert_eq!(result.read_chapters, 3);
    assert_eq!(result.ambiguous_chapters, 3);
    assert_eq!(result.matched_chapters, 0);
    assert_eq!(
        fixture.progress().await,
        [
            (1, "page 1".into()),
            (1, "page 5".into()),
            (1, "page 8".into()),
            (2, "77".into())
        ]
    );
    fixture.pool.close().await;
}

#[tokio::test]
async fn merging_the_same_tracker_entry_keeps_the_highest_pending_chapter() {
    let fixture = Fixture::new(
        "UPDATE tracker_manga SET pending_progress = 9;
         INSERT INTO tracker_manga (user_id, manga_id, tracker, tracker_manga_id, pending_progress)
         VALUES (1, 2, 'anilist', '77', 3);",
    )
    .await;
    fixture.service.migrate_manga(1, 1, 2).await.unwrap();
    let pending: Vec<(i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT manga_id, pending_progress, progress_during_change FROM tracker_manga",
    )
    .fetch_all(fixture.pool.read())
    .await
    .unwrap();
    assert_eq!(pending, [(2, 9, None)]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn merging_tracker_links_preserves_a_correction_on_either_side() {
    for (old, dest, expected) in [
        (Some(0), None, 0),
        (Some(7), None, 7),
        (None, Some(5), 5),
        (Some(7), Some(5), 7),
        (Some(5), Some(7), 7),
    ] {
        let fixture = Fixture::new(
            "INSERT INTO tracker_manga (user_id, manga_id, tracker, tracker_manga_id, pending_progress)
             VALUES (1, 2, 'anilist', '77', 9);",
        ).await;
        sqlx::query("UPDATE tracker_manga SET pending_progress = CASE manga_id WHEN 1 THEN NULLIF(?, 0) ELSE 9 END,
            progress_during_change = CASE manga_id WHEN 1 THEN ? ELSE ? END")
            .bind(old).bind(old).bind(dest).execute(fixture.pool.write()).await.unwrap();
        fixture.service.migrate_manga(1, 1, 2).await.unwrap();
        let merged: (i64, Option<i64>) = sqlx::query_as(
            "SELECT pending_progress, progress_during_change FROM tracker_manga WHERE manga_id = 2",
        )
        .fetch_one(fixture.pool.read())
        .await
        .unwrap();
        assert_eq!(merged, (9, Some(expected)));
        fixture.pool.close().await;
    }
}
