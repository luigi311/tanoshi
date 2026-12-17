use async_trait::async_trait;
use chrono::Utc;
use futures::{StreamExt, stream::BoxStream};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use sqlx::{AssertSqlSafe, QueryBuilder, Row};
use std::collections::{HashMap, HashSet};

use crate::{
    domain::{
        entities::{
            library::{Category, LibraryUpdate, LibraryUpdateCursor, MangaMigration},
            manga::Manga,
            page::Page,
            user::User,
        },
        repositories::library::{LibraryRepository, LibraryRepositoryError},
    },
    infrastructure::database::Pool,
};

#[derive(Clone)]
pub struct LibraryRepositoryImpl {
    pool: Pool,
}

impl LibraryRepositoryImpl {
    pub fn new<P: Into<Pool>>(pool: P) -> Self {
        Self { pool: pool.into() }
    }
}

#[async_trait]
impl LibraryRepository for LibraryRepositoryImpl {
    async fn get_categories_by_user_id(
        &self,
        user_id: i64,
    ) -> Result<Vec<Category>, LibraryRepositoryError> {
        let categories = sqlx::query(
            r#"
        SELECT
            id,
            name
        FROM user_category
        WHERE user_id = ?
        ORDER BY name"#,
        )
        .bind(user_id)
        .fetch_all(self.pool.read())
        .await?
        .into_par_iter()
        .map(|row| Category {
            id: row.get(0),
            name: row.get(1),
        })
        .collect();

        Ok(categories)
    }

    async fn get_category_by_id(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<Category, LibraryRepositoryError> {
        let row = sqlx::query(
            r#"
        SELECT
            id,
            name
        FROM user_category
        WHERE id = ? AND user_id = ?"#,
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(self.pool.read())
        .await?
        .ok_or(LibraryRepositoryError::CategoryNotFound)?;

        Ok(Category {
            id: row.get(0),
            name: row.get(1),
        })
    }

    async fn create_category(
        &self,
        user_id: i64,
        name: &str,
    ) -> Result<Category, LibraryRepositoryError> {
        let row = sqlx::query(
            "INSERT INTO user_category (user_id, name) VALUES (?, ?) RETURNING id, name",
        )
        .bind(user_id)
        .bind(name)
        .fetch_one(self.pool.write())
        .await?;

        Ok(Category {
            id: row.get(0),
            name: row.get(1),
        })
    }

    async fn rename_category(
        &self,
        user_id: i64,
        id: i64,
        name: &str,
    ) -> Result<Category, LibraryRepositoryError> {
        let row = sqlx::query(
            "UPDATE user_category SET name = ? WHERE id = ? AND user_id = ? RETURNING id, name",
        )
        .bind(name)
        .bind(id)
        .bind(user_id)
        .fetch_optional(self.pool.write())
        .await?
        .ok_or(LibraryRepositoryError::CategoryNotFound)?;

        Ok(Category {
            id: row.get(0),
            name: row.get(1),
        })
    }

    async fn delete_category(&self, user_id: i64, id: i64) -> Result<(), LibraryRepositoryError> {
        let deleted = sqlx::query("DELETE FROM user_category WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(self.pool.write())
            .await?
            .rows_affected();
        if deleted == 0 {
            return Err(LibraryRepositoryError::CategoryNotFound);
        }

        Ok(())
    }

    async fn get_category_count(
        &self,
        user_id: i64,
    ) -> Result<HashMap<Option<i64>, i64>, LibraryRepositoryError> {
        let data = sqlx::query(
            r#"
        SELECT
            user_category.id,
            COUNT(1)
        FROM manga
            INNER JOIN user_library
                ON user_library.user_id = ?
                AND manga.id = user_library.manga_id
            LEFT JOIN library_category
                ON user_library.id = library_category.library_id
            LEFT JOIN user_category
                ON library_category.category_id = user_category.id
        GROUP BY user_category.id"#,
        )
        .bind(user_id)
        .fetch_all(self.pool.read())
        .await?
        .into_par_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();

        Ok(data)
    }

    async fn get_users_by_manga_id(
        &self,
        manga_id: i64,
    ) -> Result<Vec<User>, LibraryRepositoryError> {
        let users = sqlx::query(
            r#"
        SELECT
            user.*
        FROM user_library
            JOIN user
                ON user_library.user_id = user.id
        WHERE user_library.manga_id = ?"#,
        )
        .bind(manga_id)
        .fetch_all(self.pool.read())
        .await?
        .into_par_iter()
        .map(|row| User {
            id: row.get(0),
            account_id: row.get("account_id"),
            username: row.get(1),
            password: String::new(),
            is_admin: row.get(3),
            created_at: row.get(4),
            updated_at: row.get(5),
            telegram_chat_id: row.get(6),
            pushover_user_key: row.get(7),
            gotify_token: row.get(8),
        })
        .collect();

        Ok(users)
    }

    fn get_manga_from_all_users_library_stream(
        &self,
    ) -> BoxStream<'_, Result<Manga, LibraryRepositoryError>> {
        sqlx::query(
            r#"
        SELECT DISTINCT
            manga.*,
            MAX(chapter.uploaded) as last_uploaded
        FROM manga
            JOIN user_library
                ON manga.id = user_library.manga_id
            JOIN chapter
                ON manga.id = chapter.manga_id
        GROUP by manga.id"#,
        )
        .fetch(self.pool.read())
        .map(|row| {
            row.map(|row| Manga {
                id: row.get(0),
                source_id: row.get(1),
                title: row.get(2),
                author: serde_json::from_str(row.get::<String, _>(3).as_str()).unwrap_or_default(),
                genre: serde_json::from_str(row.get::<String, _>(4).as_str()).unwrap_or_default(),
                status: row.get(5),
                description: row.get(6),
                path: row.get(7),
                cover_url: row.get(8),
                date_added: row.get(9),
                last_uploaded_at: row.get(10),
            })
            .map_err(LibraryRepositoryError::DbError)
        })
        .boxed()
    }

    fn get_manga_from_all_users_library_by_manga_id_stream(
        &self,
        id: i64,
    ) -> BoxStream<'_, Result<Manga, LibraryRepositoryError>> {
        sqlx::query(
            r#"
        SELECT DISTINCT
            manga.*,
            MAX(chapter.uploaded) as last_uploaded
        FROM manga
            JOIN user_library
                ON manga.id = user_library.manga_id
            JOIN chapter
                ON manga.id = chapter.manga_id
        WHERE manga.id = ?
        GROUP by manga.id"#,
        )
        .bind(id)
        .fetch(self.pool.read())
        .map(|row| {
            row.map(|row| Manga {
                id: row.get(0),
                source_id: row.get(1),
                title: row.get(2),
                author: serde_json::from_str(row.get::<String, _>(3).as_str()).unwrap_or_default(),
                genre: serde_json::from_str(row.get::<String, _>(4).as_str()).unwrap_or_default(),
                status: row.get(5),
                description: row.get(6),
                path: row.get(7),
                cover_url: row.get(8),
                date_added: row.get(9),
                last_uploaded_at: row.get(10),
            })
            .map_err(LibraryRepositoryError::DbError)
        })
        .boxed()
    }

    fn get_manga_from_user_library_stream(
        &self,
        user_id: i64,
    ) -> BoxStream<'_, Result<Manga, LibraryRepositoryError>> {
        sqlx::query(
            r#"
        SELECT DISTINCT
            manga.*,
            MAX(chapter.uploaded) as last_uploaded
        FROM manga
            JOIN user_library
                ON manga.id = user_library.manga_id
            JOIN chapter
                ON manga.id = chapter.manga_id
        WHERE user_library.user_id = ?
        GROUP by manga.id"#,
        )
        .bind(user_id)
        .fetch(self.pool.read())
        .map(|row| {
            row.map(|row| Manga {
                id: row.get(0),
                source_id: row.get(1),
                title: row.get(2),
                author: serde_json::from_str(row.get::<String, _>(3).as_str()).unwrap_or_default(),
                genre: serde_json::from_str(row.get::<String, _>(4).as_str()).unwrap_or_default(),
                status: row.get(5),
                description: row.get(6),
                path: row.get(7),
                cover_url: row.get(8),
                date_added: row.get(9),
                last_uploaded_at: row.get(10),
            })
            .map_err(LibraryRepositoryError::DbError)
        })
        .boxed()
    }

    async fn get_favorite_manga_ids(
        &self,
        user_id: i64,
        manga_ids: &[i64],
    ) -> Result<HashSet<i64>, LibraryRepositoryError> {
        if manga_ids.is_empty() {
            return Ok(HashSet::new());
        }

        let query_str = format!(
            "SELECT manga_id FROM user_library WHERE user_id = ? AND manga_id IN ({})",
            vec!["?"; manga_ids.len()].join(",")
        );
        let mut query = sqlx::query_scalar::<_, i64>(AssertSqlSafe(query_str)).bind(user_id);
        for manga_id in manga_ids {
            query = query.bind(manga_id);
        }

        Ok(query
            .fetch_all(self.pool.read())
            .await?
            .into_iter()
            .collect())
    }

    async fn get_favorite_manga_paths(
        &self,
        user_id: i64,
        source_id: i64,
        paths: &[String],
    ) -> Result<HashSet<String>, LibraryRepositoryError> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }

        let query_str = format!(
            r#"
        SELECT manga.path
        FROM manga
        WHERE manga.source_id = ?
            AND manga.path IN ({})
            AND EXISTS (
                SELECT 1 FROM user_library
                WHERE user_library.user_id = ?
                    AND user_library.manga_id = manga.id
            )"#,
            vec!["?"; paths.len()].join(",")
        );
        let mut query = sqlx::query_scalar::<_, String>(AssertSqlSafe(query_str)).bind(source_id);
        for path in paths {
            query = query.bind(path);
        }

        Ok(query
            .bind(user_id)
            .fetch_all(self.pool.read())
            .await?
            .into_iter()
            .collect())
    }

    async fn get_manga_from_library_by_category_id(
        &self,
        user_id: i64,
        category_id: Option<i64>,
    ) -> Result<Vec<Manga>, LibraryRepositoryError> {
        let manga = sqlx::query(
            r#"
        SELECT
            manga.*,
            library_category.category_id
        FROM manga
            INNER JOIN user_library
                ON user_library.user_id = ?
                AND manga.id = user_library.manga_id
            LEFT JOIN library_category
                ON user_library.id = library_category.library_id
        WHERE category_id IS ?
        ORDER BY title"#,
        )
        .bind(user_id)
        .bind(category_id)
        .fetch_all(self.pool.read())
        .await?
        .into_par_iter()
        .map(|row| Manga {
            id: row.get(0),
            source_id: row.get(1),
            title: row.get(2),
            author: serde_json::from_str(row.get::<String, _>(3).as_str()).unwrap_or_default(),
            genre: serde_json::from_str(row.get::<String, _>(4).as_str()).unwrap_or_default(),
            status: row.get(5),
            description: row.get(6),
            path: row.get(7),
            cover_url: row.get(8),
            date_added: row.get(9),
            last_uploaded_at: None,
        })
        .collect();

        Ok(manga)
    }

    async fn insert_manga_to_library(
        &self,
        user_id: i64,
        manga_id: i64,
        category_ids: &[i64],
    ) -> Result<(), LibraryRepositoryError> {
        let mut tx = self.pool.write().begin().await?;

        let library_id = sqlx::query("INSERT INTO user_library(user_id, manga_id) VALUES (?, ?)")
            .bind(user_id)
            .bind(manga_id)
            .execute(&mut *tx)
            .await
            .map(|res| res.last_insert_rowid())?;

        for category_id in category_ids {
            let added = sqlx::query(
                "INSERT INTO library_category(library_id, category_id)
                SELECT ?, id FROM user_category WHERE id = ? AND user_id = ?",
            )
            .bind(library_id)
            .bind(category_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if added == 0 {
                return Err(LibraryRepositoryError::CategoryNotFound);
            }
        }

        tx.commit().await?;

        Ok(())
    }

    async fn delete_manga_from_library(
        &self,
        user_id: i64,
        manga_id: i64,
    ) -> Result<(), LibraryRepositoryError> {
        sqlx::query("DELETE FROM user_library WHERE user_id = ? AND manga_id = ?")
            .bind(user_id)
            .bind(manga_id)
            .execute(self.pool.write())
            .await?;

        Ok(())
    }

    async fn migrate_manga(
        &self,
        user_id: i64,
        from_manga_id: i64,
        to_manga_id: i64,
    ) -> Result<MangaMigration, LibraryRepositoryError> {
        let mut tx = self.pool.write().begin().await?;

        let has_chapters: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM chapter WHERE manga_id = ?
                AND (removed_at IS NULL OR downloaded_path IS NOT NULL))",
        )
        .bind(to_manga_id)
        .fetch_one(&mut *tx)
        .await?;
        if !has_chapters {
            return Err(LibraryRepositoryError::EmptyDestination);
        }

        // When the destination is already in the library, add the old entry's
        // categories to it before that entry is deleted.
        sqlx::query(
            r#"
        INSERT OR IGNORE INTO library_category(library_id, category_id)
        SELECT destination.id, library_category.category_id
        FROM user_library old
            JOIN library_category ON library_category.library_id = old.id
            JOIN user_library destination
                ON destination.user_id = old.user_id
                AND destination.manga_id = ?
        WHERE old.user_id = ? AND old.manga_id = ?"#,
        )
        .bind(to_manga_id)
        .bind(user_id)
        .bind(from_manga_id)
        .execute(&mut *tx)
        .await?;

        // Move the library entry. Keeping the user_library row id carries its
        // library_category rows along. OR IGNORE skips the move when the
        // destination is already in the library.
        sqlx::query(
            "UPDATE OR IGNORE user_library SET manga_id = ? WHERE user_id = ? AND manga_id = ?",
        )
        .bind(to_manga_id)
        .bind(user_id)
        .bind(from_manga_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query("DELETE FROM user_library WHERE user_id = ? AND manga_id = ?")
            .bind(user_id)
            .bind(from_manga_id)
            .execute(&mut *tx)
            .await?;

        // Prefer number over title and listed chapters over removed downloads.
        // A tie in either direction is unsafe to copy. Keep that history only
        // on the old manga and count each affected source chapter once.
        let matches: Vec<(i64, Option<i64>, bool)> = sqlx::query_as(
            r#"
            WITH old AS (
                SELECT c.id, c.number, c.title FROM chapter c
                JOIN user_history h ON h.chapter_id = c.id
                WHERE h.user_id = ?1 AND c.manga_id = ?2
            ), numbered AS (
                SELECT o.id AS src, c.id AS dst, c.removed_at IS NOT NULL AS removed
                FROM old o JOIN chapter c ON c.number = o.number
                WHERE c.manga_id = ?3 AND (c.removed_at IS NULL OR c.downloaded_path IS NOT NULL)
            ), candidates AS (
                SELECT * FROM numbered
                UNION ALL
                -- Skip title lookups entirely when a number matched, including ties.
                SELECT o.id, c.id, c.removed_at IS NOT NULL
                FROM old o CROSS JOIN chapter c ON c.title = o.title COLLATE NOCASE
                WHERE o.id NOT IN (SELECT src FROM numbered)
                    AND c.manga_id = ?3 AND trim(o.title) <> ''
                    AND (c.removed_at IS NULL OR c.downloaded_path IS NOT NULL)
            ), ranked AS (
                SELECT src, dst, RANK() OVER (PARTITION BY src ORDER BY removed) AS preference
                FROM candidates
            ), best AS (
                SELECT src, dst, COUNT(*) OVER (PARTITION BY dst) AS sources
                FROM ranked WHERE preference = 1
            )
            SELECT old.id, MIN(dst), COUNT(dst) > 1 OR COALESCE(MAX(sources), 0) > 1
            FROM old LEFT JOIN best ON src = old.id GROUP BY old.id"#,
        )
        .bind(user_id)
        .bind(from_manga_id)
        .bind(to_manga_id)
        .fetch_all(&mut *tx)
        .await?;
        let read_chapters = matches.len() as i64;
        let mut ambiguous_chapters = 0;
        let mut pairs = Vec::new();
        for (src, dst, ambiguous) in matches {
            if ambiguous {
                ambiguous_chapters += 1;
            } else if let Some(dst) = dst {
                pairs.push((src, dst));
            }
        }

        // Bind the pairs as one value to avoid SQLite's parameter limit.
        // CROSS JOIN keeps the pairs on the outside of the loop so each
        // history lookup uses both user_id and chapter_id.
        let matched_chapters = sqlx::query(
            r#"INSERT INTO user_history(user_id, chapter_id, last_page, read_at, is_complete)
            SELECT h.user_id, json_extract(pair.value, '$[1]'), h.last_page, h.read_at, h.is_complete
            FROM json_each(?) pair CROSS JOIN user_history h
            WHERE h.user_id = ? AND h.chapter_id = json_extract(pair.value, '$[0]')
            ON CONFLICT(user_id, chapter_id) DO UPDATE SET
                last_page = MAX(user_history.last_page, excluded.last_page),
                read_at = MAX(user_history.read_at, excluded.read_at),
                is_complete = MAX(user_history.is_complete, excluded.is_complete)"#,
        )
        .bind(sqlx::types::Json(pairs))
        .bind(user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64;

        let replaced_trackers = sqlx::query_scalar(
            r#"
        SELECT old.tracker
        FROM tracker_manga old
            JOIN tracker_manga destination
                ON destination.user_id = old.user_id
                AND destination.tracker = old.tracker
                AND destination.manga_id = ?
        WHERE old.user_id = ? AND old.manga_id = ?
            AND old.tracker_manga_id <> destination.tracker_manga_id
        ORDER BY old.tracker"#,
        )
        .bind(to_manga_id)
        .bind(user_id)
        .bind(from_manga_id)
        .fetch_all(&mut *tx)
        .await?;

        // Two links to the same remote entry share the outstanding progress.
        sqlx::query(
            r#"UPDATE tracker_manga AS dest SET
                pending_progress = CASE WHEN old.pending_progress IS NULL THEN dest.pending_progress
                    ELSE MAX(IFNULL(dest.pending_progress, 0), old.pending_progress) END,
                progress_during_change = CASE
                    WHEN dest.progress_during_change IS NOT NULL OR old.progress_during_change IS NOT NULL
                    THEN MAX(IFNULL(dest.progress_during_change, 0), IFNULL(old.progress_during_change, 0))
                END
            FROM tracker_manga old
            WHERE dest.user_id = ? AND dest.manga_id = ? AND old.manga_id = ?
                AND old.user_id = dest.user_id AND old.tracker = dest.tracker
                AND old.tracker_manga_id = dest.tracker_manga_id
                AND (old.pending_progress IS NOT NULL OR old.progress_during_change IS NOT NULL)"#,
        )
        .bind(user_id)
        .bind(to_manga_id)
        .bind(from_manga_id)
        .execute(&mut *tx)
        .await?;

        // Move trackers. OR IGNORE skips trackers already attached to the
        // destination; leftovers on the old manga are removed after.
        sqlx::query(
            "UPDATE OR IGNORE tracker_manga SET manga_id = ? WHERE user_id = ? AND manga_id = ?",
        )
        .bind(to_manga_id)
        .bind(user_id)
        .bind(from_manga_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query("DELETE FROM tracker_manga WHERE user_id = ? AND manga_id = ?")
            .bind(user_id)
            .bind(from_manga_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;

        Ok(MangaMigration {
            read_chapters,
            matched_chapters,
            ambiguous_chapters,
            replaced_trackers,
        })
    }

    async fn get_library_updates(
        &self,
        user_id: i64,
        page: Page<LibraryUpdateCursor>,
    ) -> Result<Vec<LibraryUpdate>, LibraryRepositoryError> {
        let mut query = QueryBuilder::new(
            r#"
        SELECT
            manga.id,
            chapter.id,
            manga.title,
            manga.cover_url,
            chapter.title,
            chapter.uploaded,
            manga.source_id,
            chapter.number
        FROM chapter
        JOIN manga ON manga.id = chapter.manga_id
        JOIN user_library ON
            user_library.manga_id = manga.id
            AND user_library.user_id = "#,
        );
        query
            .push_bind(user_id)
            .push(" WHERE (chapter.removed_at IS NULL OR chapter.downloaded_path IS NOT NULL)");
        if page.after.is_none() {
            query
                .push(" AND chapter.uploaded <= ")
                .push_bind(Utc::now().naive_utc());
        }
        for (cursor, comparison) in [(page.after, "<"), (page.before, ">")] {
            if let Some(cursor) = cursor {
                query
                    .push(format!(
                        " AND (chapter.uploaded, chapter.number, chapter.id) {comparison} ("
                    ))
                    .push_bind(cursor.uploaded)
                    .push(", ")
                    .push_bind(cursor.number)
                    .push(", ")
                    .push_bind(cursor.chapter_id)
                    .push(")");
            }
        }
        query.push(if page.last.is_some() {
            " ORDER BY chapter.uploaded ASC, chapter.number ASC, chapter.id ASC"
        } else {
            " ORDER BY chapter.uploaded DESC, chapter.number DESC, chapter.id DESC"
        });
        if let Some(limit) = page.first.or(page.last) {
            query.push(" LIMIT ").push_bind(limit as i64);
        }

        let mut updates: Vec<_> = query
            .build()
            .fetch_all(self.pool.read())
            .await?
            .into_par_iter()
            .map(|row| LibraryUpdate {
                manga_id: row.get(0),
                chapter_id: row.get(1),
                manga_title: row.get(2),
                cover_url: row.get(3),
                chapter_title: row.get(4),
                uploaded: row.get(5),
                source_id: row.get(6),
                number: row.get(7),
            })
            .collect();
        if page.last.is_some() {
            updates.reverse();
        }

        Ok(updates)
    }
}
