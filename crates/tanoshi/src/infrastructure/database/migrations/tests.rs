use std::{fs, path::PathBuf};

use sqlx::{
    AssertSqlSafe, SqlSafeStr,
    migrate::{Migration, Migrator},
    sqlite::{SqliteConnectOptions, SqlitePool},
};

use super::{MIGRATOR, hex};
use crate::infrastructure::database::{Pool, establish_connection};

const LIBRARY: &[&str] = &[
    "INSERT INTO user(id, username, password) VALUES (1, 'reader', 'hash')",
    "INSERT INTO manga(id, source_id, title, path, cover_url, date_added) \
     VALUES (1, 2, 'Manga', '/manga', '/cover', '2021-01-01 00:00:00')",
    "INSERT INTO chapter(id, source_id, manga_id, title, path, number, uploaded, date_added) \
     VALUES (1, 2, 1, 'One', '/1', 1, '2021-01-01 00:00:00', '2021-01-01 00:00:00'), \
            (2, 2, 1, 'Two', '/2', 2, '2021-01-02 00:00:00', '2021-01-02 00:00:00')",
    "INSERT INTO user_history(user_id, chapter_id, last_page, read_at) \
     VALUES (1, 1, 3, '2021-01-03 00:00:00'), (1, 2, 1, '2021-01-04 00:00:00')",
];

struct Database(PathBuf);

impl Database {
    /// Creates a database from an older or different set of migrations.
    async fn new(migrations: Vec<Migration>, statements: &[&'static str]) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-database-migrations-{:016x}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let database = Self(dir);
        let pool = database.open().await;
        Migrator::with_migrations(migrations)
            .run(&pool)
            .await
            .unwrap();
        for sql in LIBRARY.iter().chain(statements) {
            sqlx::query(*sql).execute(&pool).await.unwrap();
        }
        pool.close().await;
        database
    }

    fn path(&self) -> PathBuf {
        self.0.join("test.db")
    }

    /// Opens the file without running migrations.
    async fn open(&self) -> SqlitePool {
        let options = SqliteConnectOptions::new()
            .filename(self.path())
            .create_if_missing(true);
        SqlitePool::connect_with(options).await.unwrap()
    }

    async fn start(&self) -> anyhow::Result<Pool> {
        establish_connection(self.path().to_str().unwrap(), false).await
    }

    async fn history(&self) -> Vec<(i64, Vec<u8>)> {
        let pool = self.open().await;
        let history =
            sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .unwrap();
        pool.close().await;
        history
    }

    /// Startup must fail, and must not have changed the migration history.
    async fn assert_refused(&self) -> String {
        let before = self.history().await;
        let error = match self.start().await {
            Ok(_) => panic!("started with an unusable database"),
            Err(error) => error.to_string(),
        };
        assert_eq!(self.history().await, before);
        error
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn migrations_until(version: i64) -> Vec<Migration> {
    MIGRATOR
        .iter()
        .filter(|migration| migration.version <= version)
        .cloned()
        .collect()
}

fn latest_version() -> i64 {
    MIGRATOR.iter().map(|m| m.version).max().unwrap()
}

fn with_sql(migration: &Migration, sql: String) -> Migration {
    Migration::new(
        migration.version,
        migration.description.clone(),
        migration.migration_type,
        AssertSqlSafe(sql).into_sql_str(),
        migration.no_tx,
    )
}

fn current_history() -> Vec<(i64, Vec<u8>)> {
    MIGRATOR
        .iter()
        .map(|migration| (migration.version, migration.checksum.to_vec()))
        .collect()
}

async fn progress(pool: &Pool) -> Vec<(i64, i64, i64, bool)> {
    sqlx::query_as(
        "SELECT chapter_id, manga_id, last_page, is_complete FROM user_history ORDER BY chapter_id",
    )
    .fetch_all(pool.read())
    .await
    .unwrap()
}

#[tokio::test]
async fn line_endings_do_not_block_upgrades() {
    // Once with upgrades still pending, and once fully migrated.
    for version in [202206120746, latest_version()] {
        let migrations: Vec<_> = migrations_until(version)
            .iter()
            .map(|migration| {
                let sql = migration.sql.as_str().replace("\r\n", "\n");
                let crlf = with_sql(migration, sql.replace('\n', "\r\n"));
                // Guards the test itself: a one-line file has no line endings.
                assert!(
                    !sql.contains('\n') || *crlf.checksum != *with_sql(migration, sql).checksum
                );
                crlf
            })
            .collect();
        let database = Database::new(migrations, &[]).await;

        let pool = database.start().await.unwrap();

        assert_eq!(progress(&pool).await.len(), 2);
        pool.close().await;
        assert_eq!(database.history().await, current_history());
        // Nothing is left to correct on the next start.
        database.start().await.unwrap().close().await;
    }
}

#[tokio::test]
async fn unknown_edits_stop_startup_before_any_change() {
    let mut migrations = migrations_until(202206120746);
    // An accepted difference comes first, and must not be recorded on its own.
    let crlf = migrations[0].sql.as_str().replace('\n', "\r\n");
    migrations[0] = with_sql(&migrations[0], crlf);
    let edited = migrations
        .iter_mut()
        .find(|migration| migration.version == 202111101449)
        .unwrap();
    *edited = with_sql(edited, format!("{} -- edited", edited.sql.as_str()));
    let checksum = hex(&edited.checksum);
    let database = Database::new(migrations, &[]).await;

    let error = database.assert_refused().await;

    assert!(error.contains("202111101449"), "{error}");
    assert!(error.contains(&checksum), "{error}");
}

#[tokio::test]
async fn databases_from_newer_versions_are_refused() {
    let mut migrations = migrations_until(latest_version());
    let mut newer = with_sql(&migrations[0], "CREATE TABLE later(id INTEGER)".into());
    newer.version = latest_version() + 1;
    migrations.push(newer);
    let database = Database::new(migrations, &[]).await;

    let error = database.assert_refused().await;

    assert!(error.contains("newer version of Tanoshi"), "{error}");
}

#[tokio::test]
async fn schema_must_match_the_migration_history() {
    for (statement, problem) in [
        (
            "DROP TRIGGER user_history_latest_delete",
            "trigger user_history_latest_delete is missing",
        ),
        (
            "ALTER TABLE user DROP COLUMN gotify_token",
            "column user.gotify_token is missing",
        ),
        (
            "DROP TABLE tracker_manga",
            "unique constraint tracker_manga(user_id,manga_id,tracker) is missing",
        ),
    ] {
        let database = Database::new(migrations_until(latest_version()), &[statement]).await;
        let error = database.assert_refused().await;
        assert!(error.contains(problem), "{error}");
    }

    // A missing index only costs speed, and additions are not ours to judge.
    let database = Database::new(
        migrations_until(latest_version()),
        &[
            "DROP INDEX idx_manga_title",
            "CREATE TABLE notes(id INTEGER)",
            "CREATE INDEX idx_mine ON chapter(scanlator)",
        ],
    )
    .await;
    database.start().await.unwrap().close().await;
}

#[tokio::test]
async fn queued_pages_survive_the_move_to_chapter_positions() {
    let columns = "INSERT INTO download_queue(id, source_id, source_name, manga_id, manga_title, \
         chapter_id, chapter_title, rank, url, priority, downloaded, date_added) VALUES ";
    // The source's name looks like a number, and chapter 99 no longer exists.
    let values = "(1, 2, '123', 1, 'Manga', 1, 'One', 0, '/a', 7, true, 1700000000), \
         (2, 2, '123', 1, 'Manga', 1, 'One', 1, '/b', 7, NULL, 1700000000), \
         (3, 2, '123', 1, 'Manga', 2, 'Two', 0, '/c', 3, false, 1700000001), \
         (4, 2, '123', 1, 'Manga', 99, 'Gone', 0, '/d', 9, NULL, 1700000002)";
    let database = Database::new(migrations_until(202612150000), &[]).await;
    let old = database.open().await;
    sqlx::query(AssertSqlSafe(format!("{columns}{values}")))
        .execute(&old)
        .await
        .unwrap();
    // A shared image used to be refused.
    let shared =
        format!("{columns}(5, 2, '123', 1, 'Manga', 2, 'Two', 1, '/b', 3, false, 1700000001)");
    sqlx::query(AssertSqlSafe(shared.clone()))
        .execute(&old)
        .await
        .unwrap_err();
    old.close().await;

    let pool = database.start().await.unwrap();

    type Row = (i64, String, i64, i64, String, i64, bool, i64);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, source_name, chapter_id, rank, url, priority, downloaded, date_added \
         FROM download_queue ORDER BY priority, rank",
    )
    .fetch_all(pool.read())
    .await
    .unwrap();
    let row = |id, chapter, rank, url: &str, priority, downloaded, date| {
        let source = "123".to_string();
        (
            id,
            source,
            chapter,
            rank,
            url.to_string(),
            priority,
            downloaded,
            date,
        )
    };
    assert_eq!(
        rows,
        [
            row(3, 2, 0, "/c", 3, false, 1700000001),
            row(1, 1, 0, "/a", 7, true, 1700000000),
            row(2, 1, 1, "/b", 7, false, 1700000000),
        ]
    );
    sqlx::query(AssertSqlSafe(shared))
        .execute(pool.write())
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn category_links_survive_the_move_to_names_per_user() {
    let database = Database::new(
        migrations_until(202612160000),
        &[
            "INSERT INTO user(id, username, password) VALUES (2, 'other', 'hash')",
            "INSERT INTO manga(id, source_id, title, path, cover_url, date_added) \
             VALUES (2, 2, 'Two', '/two', '', '2021-01-01 00:00:00')",
            "INSERT INTO user_category(id, user_id, name) \
             VALUES (3, 1, 'Action'), (5, 1, 'Weekly'), (8, 2, 'Reading')",
            "INSERT INTO user_library(id, user_id, manga_id) \
             VALUES (10, 1, 1), (11, 1, 2), (20, 2, 1)",
            // Entry 11 is only in the other user's category.
            "INSERT INTO library_category(library_id, category_id) \
             VALUES (10, 3), (10, 5), (10, 8), (11, 8), (20, 8)",
        ],
    )
    .await;

    let pool = database.start().await.unwrap();

    let categories: Vec<(i64, i64, String)> =
        sqlx::query_as("SELECT id, user_id, name FROM user_category ORDER BY id")
            .fetch_all(pool.read())
            .await
            .unwrap();
    assert_eq!(
        categories,
        [
            (3, 1, "Action".into()),
            (5, 1, "Weekly".into()),
            (8, 2, "Reading".into())
        ]
    );
    let links = "SELECT user_library.id, category_id FROM user_library \
         LEFT JOIN library_category ON library_id = user_library.id ORDER BY 1, 2";
    let rows: Vec<(i64, Option<i64>)> = sqlx::query_as(links).fetch_all(pool.read()).await.unwrap();
    assert_eq!(
        rows,
        [(10, Some(3)), (10, Some(5)), (11, None), (20, Some(8))]
    );
    // The links still follow their category.
    sqlx::raw_sql(
        "INSERT INTO user_category(user_id, name) VALUES (1, 'Reading'); \
         DELETE FROM user_category WHERE id = 3",
    )
    .execute(pool.write())
    .await
    .unwrap();
    let rows: Vec<(i64, Option<i64>)> = sqlx::query_as(links).fetch_all(pool.read()).await.unwrap();
    assert_eq!(rows, [(10, Some(5)), (11, None), (20, Some(8))]);
    pool.close().await;
}
