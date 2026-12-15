use async_trait::async_trait;
use futures::{StreamExt, stream::BoxStream};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use sqlx::{AssertSqlSafe, Row};
use std::collections::{HashMap, HashSet};

use crate::{
    domain::{
        entities::{
            library::{Category, LibraryUpdate, MangaMigration},
            manga::Manga,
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

    async fn get_category_by_id(&self, id: i64) -> Result<Category, LibraryRepositoryError> {
        let row = sqlx::query(
            r#"
        SELECT
            id,
            name
        FROM user_category
        WHERE id = ?"#,
        )
        .bind(id)
        .fetch_one(self.pool.read())
        .await?;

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
        id: i64,
        name: &str,
    ) -> Result<Category, LibraryRepositoryError> {
        let row = sqlx::query("UPDATE user_category SET name = ? WHERE id = ? RETURNING id, name")
            .bind(name)
            .bind(id)
            .fetch_one(self.pool.write())
            .await?;

        Ok(Category {
            id: row.get(0),
            name: row.get(1),
        })
    }

    async fn delete_category(&self, id: i64) -> Result<(), LibraryRepositoryError> {
        sqlx::query("DELETE FROM user_category WHERE id = ?")
            .bind(id)
            .execute(self.pool.write())
            .await?;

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

        if !category_ids.is_empty() {
            let query_str = format!(
                "INSERT INTO library_category(library_id, category_id) VALUES {}",
                vec!["(?,?)".to_string(); category_ids.len()].join(",")
            );

            let mut query = sqlx::query(AssertSqlSafe(query_str));
            for category_id in category_ids {
                query = query.bind(library_id).bind(category_id);
            }
            query.execute(&mut *tx).await?;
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

        // Copy read progress onto destination chapters matched by chapter
        // number, preserving the original read_at. The scalar subquery
        // (ORDER BY ... LIMIT 1) picks exactly one destination chapter even
        // when the destination has duplicate chapter numbers, preferring one
        // the source still lists; unmatched
        // chapters resolve to NULL and are filtered out. On conflict keep the
        // furthest progress.
        sqlx::query(
            r#"
        INSERT INTO user_history(user_id, chapter_id, last_page, read_at, is_complete)
        SELECT user_id, to_chapter_id, last_page, read_at, is_complete
        FROM (
            SELECT uh.user_id AS user_id,
                   (SELECT tc.id FROM chapter tc
                    WHERE tc.manga_id = ? AND tc.number = fc.number
                    ORDER BY tc.removed_at IS NOT NULL, tc.id LIMIT 1) AS to_chapter_id,
                   uh.last_page AS last_page,
                   uh.read_at AS read_at,
                   uh.is_complete AS is_complete
            FROM user_history uh
                JOIN chapter fc
                    ON fc.id = uh.chapter_id
                    AND fc.manga_id = ?
            WHERE uh.user_id = ?
        )
        WHERE to_chapter_id IS NOT NULL
        ON CONFLICT(user_id, chapter_id) DO UPDATE SET
            last_page = MAX(user_history.last_page, excluded.last_page),
            read_at = MAX(user_history.read_at, excluded.read_at),
            is_complete = MAX(user_history.is_complete, excluded.is_complete)"#,
        )
        .bind(to_manga_id)
        .bind(from_manga_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

        // Fall back to title matching for chapters whose number has no
        // counterpart in the destination. Same single-match + NULL-filter
        // scheme as above.
        sqlx::query(
            r#"
        INSERT INTO user_history(user_id, chapter_id, last_page, read_at, is_complete)
        SELECT user_id, to_chapter_id, last_page, read_at, is_complete
        FROM (
            SELECT uh.user_id AS user_id,
                   (SELECT tc.id FROM chapter tc
                    WHERE tc.manga_id = ? AND tc.title = fc.title COLLATE NOCASE
                    ORDER BY tc.removed_at IS NOT NULL, tc.id LIMIT 1) AS to_chapter_id,
                   uh.last_page AS last_page,
                   uh.read_at AS read_at,
                   uh.is_complete AS is_complete
            FROM user_history uh
                JOIN chapter fc
                    ON fc.id = uh.chapter_id
                    AND fc.manga_id = ?
            WHERE uh.user_id = ?
                AND NOT EXISTS (
                    SELECT 1 FROM chapter t2 WHERE t2.manga_id = ? AND t2.number = fc.number
                )
        )
        WHERE to_chapter_id IS NOT NULL
        ON CONFLICT(user_id, chapter_id) DO UPDATE SET
            last_page = MAX(user_history.last_page, excluded.last_page),
            read_at = MAX(user_history.read_at, excluded.read_at),
            is_complete = MAX(user_history.is_complete, excluded.is_complete)"#,
        )
        .bind(to_manga_id)
        .bind(from_manga_id)
        .bind(user_id)
        .bind(to_manga_id)
        .execute(&mut *tx)
        .await?;

        // The old manga keeps its history, which may include chapters the
        // destination doesn't have. Count those with a match by the same rules
        // as the two copies above.
        let (read_chapters, matched_chapters) = sqlx::query_as(
            r#"
        SELECT COUNT(*), COUNT(CASE WHEN EXISTS (
            SELECT 1 FROM chapter tc
            WHERE tc.manga_id = ?
                AND (tc.number = fc.number OR tc.title = fc.title COLLATE NOCASE)
        ) THEN 1 END)
        FROM user_history uh
            JOIN chapter fc
                ON fc.id = uh.chapter_id
                AND fc.manga_id = ?
        WHERE uh.user_id = ?"#,
        )
        .bind(to_manga_id)
        .bind(from_manga_id)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;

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
            replaced_trackers,
        })
    }

    async fn get_first_library_updates(
        &self,
        user_id: i64,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
        first: i32,
    ) -> Result<Vec<LibraryUpdate>, LibraryRepositoryError> {
        let chapters = sqlx::query(
            r#"
        SELECT
            manga.id,
            chapter.id,
            manga.title,
            manga.cover_url,
            chapter.title,
            chapter.uploaded,
            manga.source_id
        FROM chapter
        JOIN manga ON manga.id = chapter.manga_id
        JOIN user_library ON
            user_library.manga_id = manga.id
            AND user_library.user_id = ?
        WHERE
            (uploaded, chapter.id) < (datetime(?, 'unixepoch'), ?) AND
            (uploaded, chapter.id) > (datetime(?, 'unixepoch'), ?) AND
            (chapter.removed_at IS NULL OR chapter.downloaded_path IS NOT NULL)
        ORDER BY chapter.uploaded DESC, chapter.number DESC
        LIMIT ?"#,
        )
        .bind(user_id)
        .bind(after_timestamp)
        .bind(after_id)
        .bind(before_timestamp)
        .bind(before_id)
        .bind(first)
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
        })
        .collect();

        Ok(chapters)
    }

    async fn get_last_library_updates(
        &self,
        user_id: i64,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
        last: i32,
    ) -> Result<Vec<LibraryUpdate>, LibraryRepositoryError> {
        let chapters = sqlx::query(
            r#"
        SELECT * FROM (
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
                AND user_library.user_id = ?
            WHERE
                (uploaded, chapter.id) < (datetime(?, 'unixepoch'), ?) AND
                (uploaded, chapter.id) > (datetime(?, 'unixepoch'), ?) AND
                (chapter.removed_at IS NULL OR chapter.downloaded_path IS NOT NULL)
            ORDER BY chapter.uploaded ASC, chapter.number DESC
            LIMIT ?) c
        ORDER BY c.uploaded DESC, c.number DESC"#,
        )
        .bind(user_id)
        .bind(after_timestamp)
        .bind(after_id)
        .bind(before_timestamp)
        .bind(before_id)
        .bind(last)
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
        })
        .collect();

        Ok(chapters)
    }

    async fn get_library_updates(
        &self,
        user_id: i64,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
    ) -> Result<Vec<LibraryUpdate>, LibraryRepositoryError> {
        let chapters = sqlx::query(
            r#"
        SELECT
            manga.id,
            chapter.id,
            manga.title,
            manga.cover_url,
            chapter.title,
            chapter.uploaded,
            manga.source_id
        FROM chapter
        JOIN manga ON manga.id = chapter.manga_id
        JOIN user_library ON
            user_library.manga_id = manga.id
            AND user_library.user_id = ?
        WHERE
            (uploaded, chapter.id) < (datetime(?, 'unixepoch'), ?) AND
            (uploaded, chapter.id) > (datetime(?, 'unixepoch'), ?) AND
            (chapter.removed_at IS NULL OR chapter.downloaded_path IS NOT NULL)
        ORDER BY chapter.uploaded DESC, chapter.number DESC"#,
        )
        .bind(user_id)
        .bind(after_timestamp)
        .bind(after_id)
        .bind(before_timestamp)
        .bind(before_id)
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
        })
        .collect();

        Ok(chapters)
    }
}
