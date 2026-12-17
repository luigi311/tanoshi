use std::{fs, path::PathBuf};

use chrono::{NaiveDateTime, Utc};

use super::ChapterRepositoryImpl;
use crate::{
    domain::{
        entities::{chapter::Chapter, page::Page},
        repositories::{chapter::ChapterRepository, download::DownloadRepository},
    },
    infrastructure::{
        database::{Pool, establish_connection},
        domain::repositories::download::DownloadRepositoryImpl,
    },
};

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    repo: ChapterRepositoryImpl,
    chapters: Vec<Chapter>,
}

impl Fixture {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-chapter-upsert-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO manga (id, source_id, title, path, cover_url, date_added) \
             VALUES (1, 1, 'Manga 1', '/manga/1', '/cover/1', CURRENT_TIMESTAMP), \
                    (2, 1, 'Manga 2', '/manga/2', '/cover/2', CURRENT_TIMESTAMP)",
        )
        .execute(pool.write())
        .await
        .unwrap();

        let repo = ChapterRepositoryImpl::new(pool.clone());
        let mut chapters: Vec<_> = (1..=2)
            .map(|id| Chapter {
                id: 0,
                source_id: 1,
                manga_id: id,
                title: format!("Chapter {id}"),
                path: format!("/chapter/{id}"),
                number: id as f64,
                scanlator: "Original group".into(),
                uploaded: Utc::now().naive_utc(),
                date_added: Utc::now().naive_utc(),
                downloaded_path: None,
                removed_at: None,
                next: None,
                prev: None,
            })
            .collect();
        repo.sync_chapters(1, 1, &chapters).await.unwrap();
        // Give the downloads an established order opposite to their insert order.
        sqlx::query(
            "UPDATE chapter SET date_added = CASE manga_id \
                 WHEN 1 THEN '2020-01-02 00:00:00' ELSE '2020-01-01 00:00:00' END, \
                 downloaded_path = '/downloads/' || id || '.cbz'",
        )
        .execute(pool.write())
        .await
        .unwrap();
        for chapter in &mut chapters {
            *chapter = repo
                .get_chapter_by_source_id_path(chapter.source_id, &chapter.path)
                .await
                .unwrap();
        }

        sqlx::query("CREATE TABLE chapter_updates (chapter_id INTEGER NOT NULL)")
            .execute(pool.write())
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER record_chapter_update AFTER UPDATE ON chapter \
             BEGIN INSERT INTO chapter_updates VALUES (new.id); END",
        )
        .execute(pool.write())
        .await
        .unwrap();

        Self {
            dir,
            pool,
            repo,
            chapters,
        }
    }

    async fn execute(&self, statement: &'static str) {
        sqlx::raw_sql(statement)
            .execute(self.pool.write())
            .await
            .unwrap();
    }

    async fn removed_paths(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT path FROM chapter WHERE removed_at IS NOT NULL ORDER BY path")
            .fetch_all(self.pool.read())
            .await
            .unwrap()
    }

    async fn visible_ids(&self, user_id: Option<i64>) -> Vec<i64> {
        self.repo
            .get_visible_chapters_by_manga_id(1, user_id)
            .await
            .unwrap()
            .into_iter()
            .map(|chapter| chapter.id)
            .collect()
    }

    async fn updated_ids(&self) -> Vec<i64> {
        sqlx::query_scalar("SELECT chapter_id FROM chapter_updates ORDER BY rowid")
            .fetch_all(self.pool.read())
            .await
            .unwrap()
    }

    fn new_chapters(&self, count: usize) -> Vec<Chapter> {
        (0..count)
            .map(|index| {
                let mut chapter = self.chapters[0].clone();
                chapter.id = 0;
                chapter.title = format!("New chapter {index}");
                chapter.path = format!("/chapter/new/{index}");
                chapter.number = index as f64 + 3.0;
                chapter.downloaded_path = None;
                chapter
            })
            .collect()
    }

    async fn chapter_dates(&self) -> Vec<(String, NaiveDateTime)> {
        sqlx::query_as("SELECT path, date_added FROM chapter ORDER BY path")
            .fetch_all(self.pool.read())
            .await
            .unwrap()
    }

    async fn downloaded_ids(&self) -> Vec<i64> {
        DownloadRepositoryImpl::new(self.pool.clone())
            .get_downloaded_chapters(Page {
                after: None,
                before: None,
                first: Some(10),
                last: None,
            })
            .await
            .unwrap()
            .into_iter()
            .map(|chapter| chapter.id)
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn unchanged_chapters_do_not_update_rows_or_reorder_downloads() {
    let fixture = Fixture::new().await;
    let downloaded_ids = fixture.downloaded_ids().await;
    assert_eq!(
        downloaded_ids,
        fixture
            .chapters
            .iter()
            .map(|chapter| chapter.id)
            .collect::<Vec<_>>()
    );

    fixture.repo.sync_chapters(1, 1, &[]).await.unwrap();
    fixture
        .repo
        .sync_chapters(1, 1, &fixture.chapters)
        .await
        .unwrap();

    assert!(fixture.updated_ids().await.is_empty());
    assert_eq!(fixture.downloaded_ids().await, downloaded_ids);
    for original in &fixture.chapters {
        let stored = fixture.repo.get_chapter_by_id(original.id).await.unwrap();
        assert_eq!(stored.date_added, original.date_added);
        assert_eq!(stored.downloaded_path, original.downloaded_path);
    }
    fixture.pool.close().await;
}

#[tokio::test]
async fn changed_metadata_updates_only_changed_chapters_and_preserves_date_added() {
    let fixture = Fixture::new().await;
    let downloaded_ids = fixture.downloaded_ids().await;
    let original = &fixture.chapters[0];
    let mut chapters = fixture.chapters.clone();

    for field in ["title", "number", "scanlator", "uploaded", "manga_id"] {
        match field {
            "title" => chapters[0].title = "Renamed chapter".into(),
            "number" => chapters[0].number = 3.5,
            "scanlator" => chapters[0].scanlator = "New group".into(),
            "uploaded" => chapters[0].uploaded += chrono::Duration::days(1),
            "manga_id" => chapters[0].manga_id = 2,
            _ => unreachable!(),
        }
        fixture.repo.sync_chapters(1, 1, &chapters).await.unwrap();
        assert_eq!(fixture.updated_ids().await, vec![original.id], "{field}");

        let stored = fixture.repo.get_chapter_by_id(original.id).await.unwrap();
        assert_eq!(stored.title, chapters[0].title);
        assert_eq!(stored.number, chapters[0].number);
        assert_eq!(stored.scanlator, chapters[0].scanlator);
        assert_eq!(stored.uploaded, chapters[0].uploaded);
        assert_eq!(stored.manga_id, chapters[0].manga_id);
        assert_eq!(stored.date_added, original.date_added);
        assert_eq!(stored.downloaded_path, original.downloaded_path);
        assert_eq!(fixture.downloaded_ids().await, downloaded_ids);

        fixture.repo.sync_chapters(1, 1, &chapters).await.unwrap();
        assert_eq!(fixture.updated_ids().await, vec![original.id], "{field}");
        sqlx::query("DELETE FROM chapter_updates")
            .execute(fixture.pool.write())
            .await
            .unwrap();
    }
    fixture.pool.close().await;
}

#[tokio::test]
async fn new_chapters_get_date_added_without_updating_existing_chapters() {
    let fixture = Fixture::new().await;
    let mut chapters = fixture.chapters.clone();
    let mut new = chapters[0].clone();
    new.id = 0;
    new.title = "New chapter".into();
    new.path = "/chapter/3".into();
    new.number = 3.0;
    new.downloaded_path = None;
    chapters.push(new);

    let before = Utc::now().naive_utc();
    fixture.repo.sync_chapters(1, 1, &chapters).await.unwrap();
    let after = Utc::now().naive_utc();
    let stored = fixture
        .repo
        .get_chapter_by_source_id_path(1, "/chapter/3")
        .await
        .unwrap();
    assert!(stored.date_added >= before && stored.date_added <= after);
    assert_eq!(stored.title, "New chapter");
    assert_eq!(stored.number, 3.0);
    assert_eq!(stored.downloaded_path, None);
    assert!(fixture.updated_ids().await.is_empty());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chapter")
        .fetch_one(fixture.pool.read())
        .await
        .unwrap();
    assert_eq!(count, 3);
    fixture.pool.close().await;
}

#[tokio::test]
async fn nullable_metadata_is_replaced_on_refresh() {
    let fixture = Fixture::new().await;
    let original = &fixture.chapters[0];
    sqlx::query("UPDATE chapter SET title = NULL, scanlator = NULL WHERE id = ?")
        .bind(original.id)
        .execute(fixture.pool.write())
        .await
        .unwrap();
    sqlx::query("DELETE FROM chapter_updates")
        .execute(fixture.pool.write())
        .await
        .unwrap();

    fixture
        .repo
        .sync_chapters(1, 1, &fixture.chapters)
        .await
        .unwrap();

    let stored = fixture.repo.get_chapter_by_id(original.id).await.unwrap();
    assert_eq!(stored.title, original.title);
    assert_eq!(stored.scanlator, original.scanlator);
    assert_eq!(stored.date_added, original.date_added);
    assert_eq!(fixture.updated_ids().await, vec![original.id]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn large_chapter_lists_are_inserted_and_refreshed_across_chunks() {
    let fixture = Fixture::new().await;
    let downloaded_ids = fixture.downloaded_ids().await;
    let mut chapters = fixture.chapters.clone();
    // Exceeds the 32,766-variable limit for one statement and leaves a partial chunk.
    chapters.extend(fixture.new_chapters(5_001));

    fixture.repo.sync_chapters(1, 1, &chapters).await.unwrap();

    let stored_dates = fixture.chapter_dates().await;
    let mut expected_paths: Vec<_> = chapters
        .iter()
        .map(|chapter| chapter.path.as_str())
        .collect();
    expected_paths.sort_unstable();
    assert_eq!(
        stored_dates
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        expected_paths
    );
    let mut new_dates = stored_dates
        .iter()
        .filter(|(path, _)| path.starts_with("/chapter/new/"))
        .map(|(_, date_added)| date_added);
    let date_added = new_dates.next().unwrap();
    assert!(new_dates.all(|date| date == date_added));
    assert!(fixture.updated_ids().await.is_empty());
    assert_eq!(fixture.downloaded_ids().await, downloaded_ids);

    fixture.repo.sync_chapters(1, 1, &chapters).await.unwrap();

    assert!(fixture.updated_ids().await.is_empty());
    assert_eq!(fixture.chapter_dates().await, stored_dates);
    assert_eq!(fixture.downloaded_ids().await, downloaded_ids);
    fixture.pool.close().await;
}

#[tokio::test]
async fn later_chunk_failure_rolls_back_inserts_and_metadata_updates() {
    let fixture = Fixture::new().await;
    let original = &fixture.chapters[0];
    let original_dates = fixture.chapter_dates().await;
    let downloaded_ids = fixture.downloaded_ids().await;
    let mut chapters = fixture.chapters.clone();
    chapters[0].title = "Changed in the first chunk".into();
    chapters.extend(fixture.new_chapters(2_001));
    chapters.last_mut().unwrap().path = "/chapter/failing".into();
    sqlx::query(
        "CREATE TRIGGER reject_chapter_insert BEFORE INSERT ON chapter \
         WHEN new.path = '/chapter/failing' \
         BEGIN SELECT RAISE(ABORT, 'injected later chunk failure'); END",
    )
    .execute(fixture.pool.write())
    .await
    .unwrap();

    let error = fixture
        .repo
        .sync_chapters(1, 1, &chapters)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("injected later chunk failure"));
    assert_eq!(fixture.chapter_dates().await, original_dates);
    assert!(fixture.updated_ids().await.is_empty());
    assert_eq!(
        fixture
            .repo
            .get_chapter_by_id(original.id)
            .await
            .unwrap()
            .title,
        original.title
    );
    assert_eq!(fixture.downloaded_ids().await, downloaded_ids);

    // The writer remains usable and a retry commits the whole list.
    sqlx::query("DROP TRIGGER reject_chapter_insert")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    fixture.repo.sync_chapters(1, 1, &chapters).await.unwrap();
    assert_eq!(fixture.chapter_dates().await.len(), chapters.len());
    assert_eq!(fixture.updated_ids().await, vec![original.id]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn chapters_that_return_keep_their_id_progress_and_download() {
    let fixture = Fixture::new().await;
    let mut three = vec![fixture.chapters[0].clone()];
    three.extend(fixture.new_chapters(2));
    assert_eq!(
        fixture
            .repo
            .sync_chapters(1, 1, &three)
            .await
            .unwrap()
            .removed,
        0
    );
    let original = fixture.chapters[0].clone();
    fixture
        .execute(
            "INSERT INTO user (id, username, password) VALUES (1, 'reader', 'unused');
             INSERT INTO user_history (user_id, chapter_id, last_page)
             SELECT 1, id, 7 FROM chapter WHERE path = '/chapter/1';",
        )
        .await;

    assert_eq!(
        fixture
            .repo
            .sync_chapters(1, 1, &three[1..])
            .await
            .unwrap()
            .removed,
        1
    );
    let removed = fixture.repo.get_chapter_by_id(original.id).await.unwrap();
    assert!(removed.removed_at.is_some());
    assert_eq!(removed.downloaded_path, original.downloaded_path);

    // Repeating the same list neither counts nor re-dates the removal.
    assert_eq!(
        fixture
            .repo
            .sync_chapters(1, 1, &three[1..])
            .await
            .unwrap()
            .removed,
        0
    );
    let repeated = fixture.repo.get_chapter_by_id(original.id).await.unwrap();
    assert_eq!(repeated.removed_at, removed.removed_at);

    assert_eq!(
        fixture
            .repo
            .sync_chapters(1, 1, &three)
            .await
            .unwrap()
            .removed,
        0
    );
    let returned = fixture
        .repo
        .get_chapter_by_source_id_path(1, &original.path)
        .await
        .unwrap();
    assert_eq!(returned.id, original.id);
    assert_eq!(returned.removed_at, None);
    assert_eq!(returned.date_added, original.date_added);
    assert_eq!(returned.downloaded_path, original.downloaded_path);
    let last_page: i64 = sqlx::query_scalar("SELECT last_page FROM user_history")
        .fetch_one(fixture.pool.read())
        .await
        .unwrap();
    assert_eq!(last_page, 7);
    fixture.pool.close().await;
}

#[tokio::test]
async fn only_chapters_that_were_not_known_are_added() {
    let fixture = Fixture::new().await;
    // Saved before all of its chapters were released.
    fixture
        .execute(
            "INSERT INTO manga (id, source_id, title, path, cover_url, date_added)
             VALUES (3, 1, 'Manga 3', '/manga/3', '/cover/3', '2000-01-01 00:00:00')",
        )
        .await;
    let sync = async |manga_id, mut list: Vec<Chapter>| {
        for chapter in &mut list {
            chapter.manga_id = manga_id;
        }
        let changes = fixture
            .repo
            .sync_chapters(1, manga_id, &list)
            .await
            .unwrap();
        let paths: Vec<_> = changes.added.into_iter().map(|c| c.path).collect();
        (paths, changes.is_first_list)
    };

    // More than fit in one statement, the last of them twice.
    let mut list = fixture.new_chapters(1_001);
    list.push(list[1_000].clone());
    let (added, is_first_list) = sync(3, list.clone()).await;
    assert_eq!(added.len(), 1_001);
    assert!(is_first_list);

    // Changed, and from another manga.
    list[0].title = "Renamed".into();
    list.push(fixture.chapters[0].clone());
    assert_eq!(sync(3, list.clone()).await, (vec![], false));

    // A new address, also when the old one was gone for a while.
    let mut moved = list.remove(0);
    assert_eq!(sync(3, list.clone()).await, (vec![], false));
    moved.path = "/moved".into();
    list.push(moved);
    assert_eq!(sync(3, list.clone()).await, (vec![], false));

    // Another group's release, while the first is still listed.
    let mut other = list[0].clone();
    other.path = "/other-group".into();
    other.scanlator = "Other group".into();
    list.push(other);
    assert_eq!(sync(3, list).await, (vec!["/other-group".into()], false));
    fixture.pool.close().await;
}

#[tokio::test]
async fn an_empty_list_changes_nothing() {
    let fixture = Fixture::new().await;
    assert_eq!(
        fixture.repo.sync_chapters(1, 1, &[]).await.unwrap().removed,
        0
    );
    assert!(fixture.updated_ids().await.is_empty());
    assert!(fixture.removed_paths().await.is_empty());
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_list_with_another_sources_chapter_changes_nothing() {
    let fixture = Fixture::new().await;
    fixture
        .execute(
            "INSERT INTO chapter (source_id, manga_id, title, path, number, uploaded, date_added)
             SELECT 2, 2, 'Other', '/other', number, uploaded, date_added
             FROM chapter WHERE path = '/chapter/1'",
        )
        .await;
    let dates = fixture.chapter_dates().await;

    // Leaves out chapter 1, and only the last entry is wrong.
    let mut chapters = fixture.new_chapters(2);
    chapters[1].source_id = 2;
    chapters[1].path = "/other".into();
    let error = fixture
        .repo
        .sync_chapters(1, 1, &chapters)
        .await
        .unwrap_err();

    assert_eq!(error.to_string(), "source 1 returned a chapter of source 2");
    assert_eq!(fixture.chapter_dates().await, dates);
    assert!(fixture.updated_ids().await.is_empty());
    assert!(fixture.removed_paths().await.is_empty());
    fixture.pool.close().await;
}

#[tokio::test]
async fn removal_respects_the_complete_path_set_and_scope() {
    let fixture = Fixture::new().await;
    // Three chunks, so a listed path is absent from most of them.
    let mut chapters = fixture.new_chapters(2_501);
    chapters[1_200].path = "/source/quoted's/第千章".into();
    fixture
        .execute(
            "INSERT INTO chapter (source_id, manga_id, title, path, number, uploaded, date_added)
             SELECT 2, manga_id, title, '/other', number, uploaded, date_added
             FROM chapter WHERE path = '/chapter/1'",
        )
        .await;
    assert_eq!(
        fixture
            .repo
            .sync_chapters(1, 1, &chapters)
            .await
            .unwrap()
            .removed,
        1
    );
    // Manga 2's chapter and source 2's chapter are out of scope.
    assert_eq!(fixture.removed_paths().await, ["/chapter/1"]);

    assert_eq!(
        fixture
            .repo
            .sync_chapters(1, 1, &fixture.chapters[..1])
            .await
            .unwrap()
            .removed,
        2_501
    );
    assert_eq!(fixture.removed_paths().await.len(), 2_501);
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_failed_removal_rolls_back_the_whole_refresh() {
    let fixture = Fixture::new().await;
    let chapters = fixture.new_chapters(2_001);
    fixture.repo.sync_chapters(1, 1, &chapters).await.unwrap();
    assert_eq!(fixture.removed_paths().await, ["/chapter/1"]);
    let dates = fixture.chapter_dates().await;
    fixture
        .execute(
            "CREATE TRIGGER reject_removal BEFORE UPDATE OF removed_at ON chapter
             WHEN new.removed_at IS NOT NULL AND new.path = '/chapter/new/2000'
             BEGIN SELECT RAISE(ABORT, 'injected removal failure'); END",
        )
        .await;

    let mut list = vec![fixture.chapters[0].clone()];
    list.push(Chapter {
        path: "/chapter/added".into(),
        ..chapters[0].clone()
    });
    let error = fixture.repo.sync_chapters(1, 1, &list).await.unwrap_err();
    assert!(error.to_string().contains("injected removal failure"));
    assert_eq!(fixture.removed_paths().await, ["/chapter/1"]);
    assert_eq!(fixture.chapter_dates().await, dates);

    fixture.execute("DROP TRIGGER reject_removal").await;
    assert_eq!(
        fixture
            .repo
            .sync_chapters(1, 1, &list)
            .await
            .unwrap()
            .removed,
        2_001
    );
    fixture.pool.close().await;
}

#[tokio::test]
async fn concurrent_refreshes_each_apply_completely() {
    let fixture = Fixture::new().await;
    let chapters = fixture.new_chapters(1_500);
    let (first, second) = chapters.split_at(750);
    for _ in 0..5 {
        let (a, b) = tokio::join!(
            fixture.repo.sync_chapters(1, 1, first),
            fixture.repo.sync_chapters(1, 1, second),
        );
        a.unwrap();
        b.unwrap();
        // Whichever ran last decides, with no mixture of the two lists.
        let mut listed: Vec<String> = sqlx::query_scalar(
            "SELECT path FROM chapter WHERE manga_id = 1 AND removed_at IS NULL",
        )
        .fetch_all(fixture.pool.read())
        .await
        .unwrap();
        listed.sort_unstable();
        let sorted = |list: &[Chapter]| {
            let mut paths: Vec<_> = list.iter().map(|chapter| chapter.path.clone()).collect();
            paths.sort_unstable();
            paths
        };
        assert!(listed == sorted(first) || listed == sorted(second));
    }
    fixture.pool.close().await;
}

#[tokio::test]
async fn removed_chapters_are_shown_only_with_a_download_or_the_users_history() {
    let fixture = Fixture::new().await;
    // 1 listed, 2 downloaded, 3 read by user 1, 4 neither.
    fixture
        .execute(
            "DELETE FROM chapter;
             INSERT INTO chapter (id, source_id, manga_id, title, path, number, uploaded, date_added, downloaded_path, removed_at) VALUES
                 (1, 1, 1, '', '/1', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL, NULL),
                 (2, 1, 1, '', '/2', 2, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, '/2.cbz', CURRENT_TIMESTAMP),
                 (3, 1, 1, '', '/3', 3, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL, CURRENT_TIMESTAMP),
                 (4, 1, 1, '', '/4', 4, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL, CURRENT_TIMESTAMP),
                 (5, 1, 1, '', '/5', 5, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL, NULL);
             INSERT INTO user (id, username, password) VALUES (1, 'reader', 'unused'), (2, 'other', 'unused');
             INSERT INTO user_history (user_id, chapter_id, last_page) VALUES (1, 3, 1);",
        )
        .await;
    assert_eq!(fixture.visible_ids(Some(1)).await, [5, 3, 2, 1]);
    assert_eq!(fixture.visible_ids(Some(2)).await, [5, 2, 1]);
    assert_eq!(fixture.visible_ids(None).await, [5, 2, 1]);

    // The reader steps over chapters it can't open.
    let chapter = fixture.repo.get_chapter_by_id(2).await.unwrap();
    assert_eq!((chapter.prev, chapter.next), (Some(1), Some(5)));
    let chapter = fixture.repo.get_chapter_by_id(5).await.unwrap();
    assert_eq!((chapter.prev, chapter.next), (Some(2), None));

    let first = fixture.repo.get_first_readable_chapter(1).await.unwrap();
    assert_eq!(first.unwrap().id, 1);
    fixture
        .execute("UPDATE chapter SET removed_at = CURRENT_TIMESTAMP, downloaded_path = NULL")
        .await;
    assert!(
        fixture
            .repo
            .get_first_readable_chapter(1)
            .await
            .unwrap()
            .is_none()
    );
    fixture.pool.close().await;
}
