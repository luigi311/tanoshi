//! Brings a database to the current schema, or refuses to use it.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use sqlx::{
    AssertSqlSafe, SqlSafeStr,
    migrate::{Migration, MigrationType, Migrator},
    sqlite::{SqlitePool, SqlitePoolOptions},
};

static MIGRATOR: Migrator = sqlx_macros::migrate!("./migrations");

const RECOVERY: &str = "Restore a backup of the database, or report this message at \
     https://github.com/luigi311/tanoshi/issues";

/// Applies every pending migration and checks the resulting schema. An error
/// means the database must not be used.
pub(super) async fn run(pool: &SqlitePool) -> Result<()> {
    reconcile_history(pool).await?;
    MIGRATOR.run(pool).await?;
    validate_schema(pool).await
}

/// sqlx stops at the first applied migration whose checksum differs, leaving
/// later ones unapplied. Accept different line endings first, and change nothing
/// if any other difference remains.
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

        if !differs_only_in_line_endings(migration, &checksum) {
            bail!(
                "database migration {version} was applied from a different file \
                 (checksum {}), so later upgrades are not safe to apply. \
                 The database was not changed. {RECOVERY}",
                hex(&checksum)
            );
        }
        debug!("migration {version} was applied with different line endings");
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
