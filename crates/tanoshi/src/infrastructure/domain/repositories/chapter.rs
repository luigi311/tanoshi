use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{NaiveDateTime, Utc};
use sqlx::{AssertSqlSafe, Row, Sqlite, SqliteConnection, sqlite::SqliteRow};

use crate::{
    domain::{
        entities::chapter::{Chapter, ChapterChanges},
        repositories::chapter::{ChapterRepository, ChapterRepositoryError},
    },
    infrastructure::database::Pool,
};

// Leave headroom below SQLite's variable limit, including eight bindings per insert.
const CHAPTER_CHUNK_SIZE: usize = 1_000;

// Next and previous skip removed chapters that are not downloaded, since the
// reader could not open them.
const SELECT_CHAPTER: &str = r#"
    SELECT
        id, source_id, manga_id, title, path, number, scanlator, uploaded,
        date_added, downloaded_path, removed_at,
        (SELECT c.id FROM chapter c
            WHERE c.manga_id = chapter.manga_id AND c.number > chapter.number
                AND (c.removed_at IS NULL OR c.downloaded_path IS NOT NULL)
            ORDER BY c.number ASC LIMIT 1) AS next,
        (SELECT c.id FROM chapter c
            WHERE c.manga_id = chapter.manga_id AND c.number < chapter.number
                AND (c.removed_at IS NULL OR c.downloaded_path IS NOT NULL)
            ORDER BY c.number DESC LIMIT 1) AS prev
    FROM chapter"#;

fn chapter_from_row(row: &SqliteRow) -> Chapter {
    Chapter {
        id: row.get("id"),
        source_id: row.get("source_id"),
        manga_id: row.get("manga_id"),
        title: row.get("title"),
        path: row.get("path"),
        number: row.get("number"),
        scanlator: row.get("scanlator"),
        uploaded: row.get("uploaded"),
        date_added: row.get("date_added"),
        downloaded_path: row.get("downloaded_path"),
        removed_at: row.get("removed_at"),
        next: row.get("next"),
        prev: row.get("prev"),
    }
}

/// `condition` must be a constant; values belong in bindings.
fn select_chapters(
    condition: &'static str,
) -> sqlx::query::Query<'static, Sqlite, sqlx::sqlite::SqliteArguments> {
    sqlx::query(AssertSqlSafe(format!("{SELECT_CHAPTER} {condition}")))
}

async fn upsert_chapters(
    conn: &mut SqliteConnection,
    chapters: &[Chapter],
) -> Result<(), sqlx::Error> {
    let date_added = Utc::now().naive_utc();
    for chunk in chapters.chunks(CHAPTER_CHUNK_SIZE) {
        let query_str = format!(
            r#"INSERT INTO chapter(
                source_id,
                manga_id,
                title,
                path,
                number,
                scanlator,
                uploaded,
                date_added
            ) VALUES {} ON CONFLICT(source_id, path) DO UPDATE SET
                manga_id=excluded.manga_id,
                title=excluded.title,
                number=excluded.number,
                scanlator=excluded.scanlator,
                uploaded=excluded.uploaded,
                removed_at=NULL
            WHERE (chapter.title, chapter.number, chapter.scanlator, chapter.uploaded, chapter.manga_id, chapter.removed_at)
                IS NOT (excluded.title, excluded.number, excluded.scanlator, excluded.uploaded, excluded.manga_id, NULL)
            "#,
            vec!["(?, ?, ?, ?, ?, ?, ?, ?)"; chunk.len()].join(",")
        );

        let mut query = sqlx::query(AssertSqlSafe(query_str));
        for chapter in chunk {
            query = query
                .bind(chapter.source_id)
                .bind(chapter.manga_id)
                .bind(&chapter.title)
                .bind(&chapter.path)
                .bind(chapter.number)
                .bind(&chapter.scanlator)
                .bind(chapter.uploaded)
                .bind(date_added);
        }
        query.execute(&mut *conn).await?;
    }

    Ok(())
}

#[derive(Clone)]
pub struct ChapterRepositoryImpl {
    pool: Pool,
}

impl ChapterRepositoryImpl {
    pub fn new<P: Into<Pool>>(pool: P) -> Self {
        Self { pool: pool.into() }
    }
}

#[async_trait]
impl ChapterRepository for ChapterRepositoryImpl {
    async fn sync_chapters(
        &self,
        source_id: i64,
        manga_id: i64,
        chapters: &[Chapter],
    ) -> Result<ChapterChanges, ChapterRepositoryError> {
        // Saving these could take over another source's chapter with the same path.
        if let Some(chapter) = chapters.iter().find(|c| c.source_id != source_id) {
            return Err(ChapterRepositoryError::SourceMismatch {
                expected: source_id,
                actual: chapter.source_id,
            });
        }
        if chapters.is_empty() {
            return Ok(ChapterChanges::default());
        }

        // Keep the whole list atomic even if a later chunk fails.
        let mut tx = self.pool.write().begin().await?;
        let last_id: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM chapter")
            .fetch_one(&mut *tx)
            .await?;
        let known = sqlx::query(
            "SELECT id, path, number, title, removed_at IS NOT NULL AS is_removed \
             FROM chapter WHERE source_id = ? AND manga_id = ?",
        )
        .bind(source_id)
        .bind(manga_id)
        .fetch_all(&mut *tx)
        .await?;
        upsert_chapters(&mut tx, chapters).await?;

        // Compare against the complete path set: separate NOT IN queries would
        // include chapters whose paths occur in a different chunk.
        let listed: HashSet<&str> = chapters.iter().map(|c| c.path.as_str()).collect();
        let unlisted: Vec<_> = known
            .iter()
            .filter(|row| !listed.contains(row.get::<&str, _>("path")))
            .collect();
        let removed: Vec<i64> = unlisted
            .iter()
            .filter(|row| !row.get::<bool, _>("is_removed"))
            .map(|row| row.get("id"))
            .collect();

        let removed_at = Utc::now().naive_utc();
        for chunk in removed.chunks(CHAPTER_CHUNK_SIZE) {
            let query_str = format!(
                "UPDATE chapter SET removed_at = ? WHERE id IN ({})",
                vec!["?"; chunk.len()].join(",")
            );
            let mut query = sqlx::query(AssertSqlSafe(query_str)).bind(removed_at);
            for chapter_id in chunk {
                query = query.bind(chapter_id);
            }
            query.execute(&mut *tx).await?;
        }

        let replaced: HashSet<(u64, &str)> = unlisted
            .iter()
            .map(|row| (row.get::<f64, _>("number").to_bits(), row.get("title")))
            .collect();
        // New rows get an ID above all existing ones.
        let mut added: Vec<(i64, f64, String, NaiveDateTime)> = sqlx::query_as(
            "SELECT id, number, title, uploaded FROM chapter WHERE manga_id = ? AND id > ?",
        )
        .bind(manga_id)
        .bind(last_id)
        .fetch_all(&mut *tx)
        .await?;
        added.retain(|(_, number, title, _)| {
            !replaced.contains(&(number.to_bits(), title.as_str()))
        });
        if known.is_empty() {
            // The back catalogue isn't news, but the first release of a manga
            // that was saved before it is. Some sources only give the day.
            let saved: NaiveDateTime =
                sqlx::query_scalar("SELECT date_added FROM manga WHERE id = ?")
                    .bind(manga_id)
                    .fetch_one(&mut *tx)
                    .await?;
            added.retain(|(.., uploaded)| uploaded.date() >= saved.date());
        }
        for (id, ..) in &added {
            sqlx::query(
                "INSERT INTO new_chapter (chapter_id)
                 SELECT ? WHERE EXISTS (SELECT 1 FROM user_library WHERE manga_id = ?)",
            )
            .bind(id)
            .bind(manga_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        Ok(ChapterChanges {
            added: added.len(),
            removed: removed.len(),
        })
    }

    async fn get_new_chapters(
        &self,
        manga_id: Option<i64>,
    ) -> Result<Vec<Chapter>, ChapterRepositoryError> {
        let rows = select_chapters(
            "WHERE id IN (SELECT chapter_id FROM new_chapter) AND manga_id = COALESCE(?, manga_id)
            ORDER BY manga_id, number DESC",
        )
        .bind(manga_id)
        .fetch_all(self.pool.read())
        .await?;

        Ok(rows.iter().map(chapter_from_row).collect())
    }

    async fn delete_new_chapter(&self, chapter_id: i64) -> Result<(), ChapterRepositoryError> {
        sqlx::query("DELETE FROM new_chapter WHERE chapter_id = ?")
            .bind(chapter_id)
            .execute(self.pool.write())
            .await?;

        Ok(())
    }

    async fn request_new_chapters(&self) -> Result<(), ChapterRepositoryError> {
        // It runs again for a chapter whose announcement was interrupted. The
        // local source has nothing to download.
        sqlx::query(
            "INSERT OR IGNORE INTO download_request (chapter_id)
             SELECT id FROM new_chapter JOIN chapter ON id = chapter_id
             WHERE source_id < 10000 AND downloaded_path IS NULL
                AND id NOT IN (SELECT chapter_id FROM download_queue)",
        )
        .execute(self.pool.write())
        .await?;

        Ok(())
    }

    async fn get_chapter_by_id(&self, id: i64) -> Result<Chapter, ChapterRepositoryError> {
        let row = select_chapters("WHERE id = ?")
            .bind(id)
            .fetch_one(self.pool.read())
            .await?;

        Ok(chapter_from_row(&row))
    }

    async fn get_chapter_by_source_id_path(
        &self,
        source_id: i64,
        path: &str,
    ) -> Result<Chapter, ChapterRepositoryError> {
        let row = select_chapters("WHERE source_id = ? AND path = ?")
            .bind(source_id)
            .bind(path.to_owned())
            .fetch_one(self.pool.read())
            .await?;

        Ok(chapter_from_row(&row))
    }

    async fn get_visible_chapters_by_manga_id(
        &self,
        manga_id: i64,
        user_id: Option<i64>,
    ) -> Result<Vec<Chapter>, ChapterRepositoryError> {
        let rows = select_chapters(
            "WHERE manga_id = ? AND (
                removed_at IS NULL
                OR downloaded_path IS NOT NULL
                OR EXISTS (
                    SELECT 1 FROM user_history
                    WHERE user_history.user_id = ? AND user_history.chapter_id = chapter.id
                )
            ) ORDER BY number DESC",
        )
        .bind(manga_id)
        .bind(user_id)
        .fetch_all(self.pool.read())
        .await?;

        Ok(rows.iter().map(chapter_from_row).collect())
    }

    async fn get_first_readable_chapter(
        &self,
        manga_id: i64,
    ) -> Result<Option<Chapter>, ChapterRepositoryError> {
        let row = select_chapters(
            "WHERE manga_id = ? AND (removed_at IS NULL OR downloaded_path IS NOT NULL)
            ORDER BY number ASC LIMIT 1",
        )
        .bind(manga_id)
        .fetch_optional(self.pool.read())
        .await?;

        Ok(row.as_ref().map(chapter_from_row))
    }

    async fn delete_chapter_by_id(&self, chapter_id: i64) -> Result<(), ChapterRepositoryError> {
        sqlx::query("DELETE FROM chapter WHERE id = ?")
            .bind(chapter_id)
            .execute(self.pool.write())
            .await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests;
