//! Brings a database to the current schema, or refuses to use it.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use sqlx::{
    AssertSqlSafe, SqlSafeStr,
    migrate::{Migration, MigrationType, Migrator},
    sqlite::{SqlitePool, SqlitePoolOptions},
};

static MIGRATOR: Migrator = sqlx_macros::migrate!("./migrations");

const RECOVERY: &str = "Restore a backup of the database, or report this message at \
     https://github.com/luigi311/tanoshi/issues";

/// An earlier revision of a migration file. None of these were in a tagged
/// release, but `faldez/tanoshi:master` images were built between the edits.
struct EditedMigration {
    version: i64,
    /// SHA-384 of the earlier revision, as sqlx recorded it.
    checksum: &'static str,
    /// Turns the result of the earlier revision into that of the current file.
    repair: &'static str,
}

const EDITED_MIGRATIONS: &[EditedMigration] = &[
    // These only computed `is_complete` differently. The next migration,
    // 202109132358, recomputes it for every row.
    EditedMigration {
        version: 202109112128,
        checksum: "d4bec3f7efadc502bf488101b62f31e4c244f50d26da85029cba7b8e713c0c8a31185286c995de1c02f105905e640a58",
        repair: "",
    },
    EditedMigration {
        version: 202109112128,
        checksum: "08b07ac01053871f385455309ad12eb614c39c7141e7cdb6e24a323144788b9ded32802620606c681555229f0ba40c06",
        repair: "",
    },
    EditedMigration {
        version: 202109112128,
        checksum: "8b1184465dd04a4d895e95907a1cfe2a08c3158da3afda84fe94179232f62d454355847b5522268a8618c131fedad136",
        repair: "",
    },
    // Had a required `state` column and no `id`. Its rows do not record which
    // chapter they belong to, so they cannot be carried over.
    EditedMigration {
        version: 202110311553,
        checksum: "3ab9ddf338c105d88a593cdeaed519d322e856bb5ac214cbba0e667d7e8c3d23493a361cb455cedabb89b0f5feb3299c",
        repair: "
            DROP TABLE download_queue;
            CREATE TABLE download_queue (
                id INTEGER PRIMARY KEY,
                source_name INTEGER NOT NULL,
                manga_title TEXT NOT NULL,
                chapter_title TEXT NOT NULL,
                rank INTEGER NOT NULL,
                url TEXT NOT NULL UNIQUE,
                date_added TIMESTAMP NOT NULL
            );",
    },
    // Had no `user_id`. Nothing wrote to this table at the time.
    EditedMigration {
        version: 202203271713,
        checksum: "db5ad23b99930f126a70164d7f1dc663947b5fc3a7b9a6f4dbb75d72575c54c89d0b8ded0c4a6f4d7729c0b97f67a816",
        repair: "
            DROP TABLE tracker_manga;
            CREATE TABLE tracker_manga (
                id INTEGER PRIMARY KEY,
                user_id INTEGER NOT NULL,
                manga_id INTEGER NOT NULL,
                tracker VARCHAR(256) NOT NULL,
                tracker_manga_id VARCHAR(256) NOT NULL,
                UNIQUE(user_id, manga_id, tracker),
                FOREIGN KEY (user_id) REFERENCES user(id) ON DELETE CASCADE,
                FOREIGN KEY (manga_id) REFERENCES manga(id) ON DELETE CASCADE
            );",
    },
    // Also referenced `tracker_credential`, so signing out of a tracker
    // deleted the links to its manga.
    EditedMigration {
        version: 202203271713,
        checksum: "8546476fbb38e24407328e2e652b46689e5f13f763f1852ebce06b8fa98793d14ebd5175493f6f4c385310488ddd334f",
        repair: "
            ALTER TABLE tracker_manga RENAME TO tracker_manga_old;
            CREATE TABLE tracker_manga (
                id INTEGER PRIMARY KEY,
                user_id INTEGER NOT NULL,
                manga_id INTEGER NOT NULL,
                tracker VARCHAR(256) NOT NULL,
                tracker_manga_id VARCHAR(256) NOT NULL,
                UNIQUE(user_id, manga_id, tracker),
                FOREIGN KEY (user_id) REFERENCES user(id) ON DELETE CASCADE,
                FOREIGN KEY (manga_id) REFERENCES manga(id) ON DELETE CASCADE
            );
            INSERT INTO tracker_manga(id, user_id, manga_id, tracker, tracker_manga_id)
            SELECT id, user_id, manga_id, tracker, tracker_manga_id FROM tracker_manga_old;
            DROP TABLE tracker_manga_old;",
    },
];

/// Applies every pending migration and checks the resulting schema. An error
/// means the database must not be used.
pub(super) async fn run(pool: &SqlitePool) -> Result<()> {
    reconcile_history(pool).await?;
    MIGRATOR.run(pool).await?;
    validate_schema(pool).await
}

/// sqlx stops at the first applied migration whose checksum differs, leaving
/// later ones unapplied. Resolve the differences with a known cause first, and
/// change nothing if any other difference remains.
async fn reconcile_history(pool: &SqlitePool) -> Result<()> {
    let has_history: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_sqlx_migrations')",
    )
    .fetch_one(pool)
    .await?;
    if !has_history {
        return Ok(());
    }

    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let applied: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *tx)
            .await?;
    let latest_applied = applied.last().map(|(version, _)| *version);

    for (version, checksum) in applied {
        let Some(migration) = MIGRATOR.iter().find(|m| m.version == version) else {
            if MIGRATOR.iter().all(|m| m.version < version) {
                bail!(
                    "the database was upgraded by a newer version of Tanoshi (migration {version}). \
                     Install that version or a later one, or restore a backup from before the upgrade"
                );
            }
            bail!(
                "this version of Tanoshi cannot upgrade database migration {version}. {RECOVERY}"
            );
        };
        if *migration.checksum == *checksum {
            continue;
        }

        if differs_only_in_line_endings(migration, &checksum) {
            debug!("migration {version} was applied with different line endings");
        } else {
            let checksum = hex(&checksum);
            // Repairs expect the schema as the edited migration left it.
            let edit = EDITED_MIGRATIONS.iter().find(|edit| {
                edit.version == version
                    && edit.checksum == checksum
                    && latest_applied == Some(version)
            });
            let Some(edit) = edit else {
                bail!(
                    "database migration {version} was applied from a different file \
                     (checksum {checksum}), so later upgrades are not safe to apply. \
                     The database was not changed. {RECOVERY}"
                );
            };
            warn!("repairing migration {version}, which was applied by a development build");
            sqlx::raw_sql(edit.repair)
                .execute(&mut *tx)
                .await
                .with_context(|| format!("failed to repair database migration {version}"))?;
        }
        sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
            .bind(&*migration.checksum)
            .bind(version)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    Ok(())
}

/// The checksum covers the raw file, so a build from a CRLF checkout, the
/// default on Windows, records different checksums for identical SQL.
fn differs_only_in_line_endings(migration: &Migration, checksum: &[u8]) -> bool {
    let lf = migration.sql.as_str().replace("\r\n", "\n");
    let crlf = lf.replace('\n', "\r\n");
    [lf, crlf].into_iter().any(|sql| {
        let sql = AssertSqlSafe(sql).into_sql_str();
        let migration = Migration::new(0, "".into(), MigrationType::Simple, sql, false);
        *migration.checksum == *checksum
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Compares the database with a newly migrated one, in case its migration
/// history claims more than its schema provides. Additions are left alone.
async fn validate_schema(pool: &SqlitePool) -> Result<()> {
    // Each connection to an in-memory database gets its own, so allow only one.
    let reference = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    MIGRATOR.run(&reference).await?;
    let expected = describe_schema(&reference).await?;
    reference.close().await;
    let actual = describe_schema(pool).await?;

    let mut problems = vec![];
    for (object, definition) in &expected {
        let problem = match actual.get(object) {
            Some(actual) if actual == definition => continue,
            Some(_) => format!("{object} is different"),
            None => format!("{object} is missing"),
        };
        if object.starts_with("index ") {
            // These affect speed, not results.
            warn!("database {problem}; some queries may be slow");
        } else {
            problems.push(problem);
        }
    }
    if !problems.is_empty() {
        bail!(
            "the database does not match its migration history: {}. {RECOVERY}",
            problems.join(", ")
        );
    }

    Ok(())
}

/// Maps everything queries depend on to its definition. Column positions are
/// included because rows are read by position.
async fn describe_schema(pool: &SqlitePool) -> Result<BTreeMap<String, String>> {
    let objects: Vec<(String, String)> = sqlx::query_as(
        r#"
        WITH object AS (
            SELECT type, name, replace(sql, char(13), '') AS sql FROM sqlite_schema
            WHERE name NOT LIKE 'sqlite~_%' ESCAPE '~' AND name <> '_sqlx_migrations'
        )
        SELECT 'column ' || o.name || '.' || c.name,
            printf('%d|%s|%d|%s|%d', c.cid, c.type, c."notnull", c.dflt_value, c.pk)
        FROM object o JOIN pragma_table_info(o.name) c WHERE o.type = 'table'
        UNION ALL
        SELECT 'foreign key ' || o.name || '.' || f."from" || ' to ' || f."table",
            printf('%s|%s|%s', f."to", f.on_update, f.on_delete)
        FROM object o JOIN pragma_foreign_key_list(o.name) f WHERE o.type = 'table'
        UNION ALL
        SELECT 'unique constraint ' || o.name || '(' || (
                SELECT group_concat(name) FROM (
                    SELECT name FROM pragma_index_info(i.name) ORDER BY seqno
                )
            ) || ')', printf('%d', i.partial)
        FROM object o JOIN pragma_index_list(o.name) i
        WHERE o.type = 'table' AND i."unique"
        UNION ALL
        SELECT type || ' ' || name, sql FROM object WHERE type IN ('index', 'trigger')
        "#,
    )
    .fetch_all(pool)
    .await?;

    Ok(objects.into_iter().collect())
}

#[cfg(test)]
mod tests;
