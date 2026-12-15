use async_trait::async_trait;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use sqlx::{AssertSqlSafe, Row};

use crate::{
    domain::{
        entities::download::{DownloadQueue, DownloadQueueEntry, DownloadedChapter},
        repositories::download::{DownloadRepository, DownloadRepositoryError},
    },
    infrastructure::database::Pool,
};

mod repro;
mod updates;

#[derive(Clone)]
pub struct DownloadRepositoryImpl {
    pool: Pool,
    updates: updates::QueueUpdates,
}

impl DownloadRepositoryImpl {
    pub fn new<P: Into<Pool>>(pool: P) -> Self {
        Self {
            pool: pool.into(),
            updates: updates::QueueUpdates::default(),
        }
    }
}

#[async_trait]
impl DownloadRepository for DownloadRepositoryImpl {
    async fn notify_download_status_changed(&self) {
        self.updates.mutation().await.complete([]);
    }

    async fn get_first_downloaded_chapters(
        &self,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
        first: i32,
    ) -> Result<Vec<DownloadedChapter>, DownloadRepositoryError> {
        let chapters = sqlx::query(
            r#"
        SELECT * FROM chapter
        WHERE
            (date_added, id) < (datetime(?, 'unixepoch'), ?) AND
            (date_added, id) > (datetime(?, 'unixepoch'), ?) AND
            downloaded_path IS NOT NULL
        ORDER BY date_added DESC, id DESC
        LIMIT ?"#,
        )
        .bind(after_timestamp)
        .bind(after_id)
        .bind(before_timestamp)
        .bind(before_id)
        .bind(first)
        .fetch_all(self.pool.read())
        .await?
        .into_par_iter()
        .map(|row| DownloadedChapter {
            id: row.get(0),
            source_id: row.get(1),
            manga_id: row.get(2),
            title: row.get(3),
            path: row.get(4),
            number: row.get(5),
            scanlator: row.get(6),
            uploaded: row.get(7),
            date_added: row.get(8),
            downloaded_path: row.get(9),
            removed_at: row.get("removed_at"),
        })
        .collect();

        Ok(chapters)
    }

    async fn get_last_downloaded_chapters(
        &self,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
        last: i32,
    ) -> Result<Vec<DownloadedChapter>, DownloadRepositoryError> {
        let chapters = sqlx::query(
            r#"
            SELECT * FROM (
                SELECT * FROM chapter
                WHERE
                    (date_added, id) < (datetime(?, 'unixepoch'), ?) AND
                    (date_added, id) > (datetime(?, 'unixepoch'), ?) AND
                    downloaded_path IS NOT NULL
                ORDER BY date_added ASC, id ASC
                LIMIT ?) c
            ORDER BY c.date_added DESC, c.id DESC"#,
        )
        .bind(after_timestamp)
        .bind(after_id)
        .bind(before_timestamp)
        .bind(before_id)
        .bind(last)
        .fetch_all(self.pool.read())
        .await?
        .into_par_iter()
        .map(|row| DownloadedChapter {
            id: row.get(0),
            source_id: row.get(1),
            manga_id: row.get(2),
            title: row.get(3),
            path: row.get(4),
            number: row.get(5),
            scanlator: row.get(6),
            uploaded: row.get(7),
            date_added: row.get(8),
            downloaded_path: row.get(9),
            removed_at: row.get("removed_at"),
        })
        .collect();

        Ok(chapters)
    }

    async fn get_downloaded_chapters(
        &self,
        after_timestamp: i64,
        after_id: i64,
        before_timestamp: i64,
        before_id: i64,
    ) -> Result<Vec<DownloadedChapter>, DownloadRepositoryError> {
        let chapters = sqlx::query(
            r#"
            SELECT * FROM chapter
            WHERE
                (date_added, id) < (datetime(?, 'unixepoch'), ?) AND
                (date_added, id) > (datetime(?, 'unixepoch'), ?) AND
                downloaded_path IS NOT NULL
            ORDER BY date_added DESC, id DESC"#,
        )
        .bind(after_timestamp)
        .bind(after_id)
        .bind(before_timestamp)
        .bind(before_id)
        .fetch_all(self.pool.read())
        .await?
        .into_par_iter()
        .map(|row| DownloadedChapter {
            id: row.get(0),
            source_id: row.get(1),
            manga_id: row.get(2),
            title: row.get(3),
            path: row.get(4),
            number: row.get(5),
            scanlator: row.get(6),
            uploaded: row.get(7),
            date_added: row.get(8),
            downloaded_path: row.get(9),
            removed_at: row.get("removed_at"),
        })
        .collect();

        Ok(chapters)
    }

    async fn get_chapter_downloaded_path(
        &self,
        chapter_id: i64,
    ) -> Result<Option<String>, DownloadRepositoryError> {
        let downloaded_path = sqlx::query_scalar(
            "SELECT downloaded_path FROM chapter WHERE id = ? AND downloaded_path IS NOT NULL",
        )
        .bind(chapter_id)
        .fetch_optional(self.pool.read())
        .await?;

        Ok(downloaded_path)
    }

    async fn is_archive_shared(
        &self,
        chapter_id: i64,
        path: &str,
    ) -> Result<bool, DownloadRepositoryError> {
        let shared = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM chapter WHERE downloaded_path = ? AND id <> ?)",
        )
        .bind(path)
        .bind(chapter_id)
        .fetch_one(self.pool.read())
        .await?;

        Ok(shared)
    }

    async fn update_chapter_downloaded_path(
        &self,
        chapter_id: i64,
        path: Option<String>,
    ) -> Result<(), DownloadRepositoryError> {
        sqlx::query(r#"UPDATE chapter SET downloaded_path = ? WHERE id = ?"#)
            .bind(path)
            .bind(chapter_id)
            .execute(self.pool.write())
            .await?;

        Ok(())
    }

    async fn insert_download_queue(
        &self,
        items: &[DownloadQueue],
    ) -> Result<(), DownloadRepositoryError> {
        if items.is_empty() {
            return Ok(());
        }
        let mutation = self.updates.mutation().await;

        let mut values = vec![];
        values.resize(items.len(), "(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)");

        let query_str = format!(
            r#"INSERT INTO download_queue(
                source_id,
                source_name,
                manga_id,
                manga_title,
                chapter_id,
                chapter_title,
                rank,
                url,
                priority,
                date_added 
        ) VALUES {}"#,
            values.join(",")
        );

        let mut query = sqlx::query(AssertSqlSafe(query_str));
        for item in items {
            query = query
                .bind(item.source_id)
                .bind(&item.source_name)
                .bind(item.manga_id)
                .bind(&item.manga_title)
                .bind(item.chapter_id)
                .bind(&item.chapter_title)
                .bind(item.rank)
                .bind(&item.url)
                .bind(item.priority)
                .bind(item.date_added.and_utc().timestamp());
        }

        query.execute(self.pool.write()).await?;
        mutation.complete(items.iter().map(|item| item.chapter_id));

        Ok(())
    }

    async fn get_single_download_queue(
        &self,
    ) -> Result<Option<DownloadQueue>, DownloadRepositoryError> {
        // Keep fully downloaded chapters eligible until their archive has been
        // finalized and their queue rows deleted, including across restarts.
        let data = sqlx::query(
            r#"SELECT 
                    id,
                    source_id,
                    source_name,
                    manga_id,
                    manga_title,
                    chapter_id,
                    chapter_title,
                    rank,
                    url,
                    priority,
                    date_added 
                FROM download_queue
                ORDER BY priority ASC, date_added ASC, chapter_id ASC,
                    downloaded IS true ASC, rank ASC
                LIMIT 1"#,
        )
        .fetch_optional(self.pool.read())
        .await?
        .map(|row| DownloadQueue {
            id: row.get(0),
            source_id: row.get(1),
            source_name: row.get(2),
            manga_id: row.get(3),
            manga_title: row.get(4),
            chapter_id: row.get(5),
            chapter_title: row.get(6),
            rank: row.get(7),
            url: row.get(8),
            priority: row.get(9),
            date_added: row.get(10),
        });

        Ok(data)
    }

    async fn get_single_chapter_download_status(
        &self,
        chapter_id: i64,
    ) -> Result<bool, DownloadRepositoryError> {
        let row = sqlx::query(
            r#"SELECT SUM(downloaded) = COUNT(1)
                FROM download_queue
                WHERE chapter_id = ?"#,
        )
        .bind(chapter_id)
        .fetch_one(self.pool.read())
        .await?;

        Ok(row.get(0))
    }

    async fn mark_single_download_queue_as_completed(
        &self,
        id: i64,
    ) -> Result<(), DownloadRepositoryError> {
        let mutation = self.updates.mutation().await;
        let chapter: Option<i64> = sqlx::query_scalar(r#"UPDATE download_queue SET downloaded = true WHERE id = ? AND downloaded IS NOT true RETURNING chapter_id"#)
            .bind(id)
            .fetch_optional(self.pool.write())
            .await?;
        if let Some(chapter) = chapter {
            mutation.complete([chapter]);
        } else {
            mutation.unchanged();
        }

        Ok(())
    }

    async fn get_download_queue_last_priority(
        &self,
    ) -> Result<Option<i64>, DownloadRepositoryError> {
        let data = sqlx::query(r#"SELECT MAX(priority) FROM download_queue"#)
            .fetch_optional(self.pool.read())
            .await?
            .and_then(|row| row.try_get(0).ok());

        Ok(data)
    }

    async fn reset_chapter_download_progress(
        &self,
        chapter_id: i64,
    ) -> Result<(), DownloadRepositoryError> {
        let mutation = self.updates.mutation().await;
        let result = sqlx::query("UPDATE download_queue SET downloaded = false WHERE chapter_id = ? AND downloaded IS NOT false")
            .bind(chapter_id)
            .execute(self.pool.write())
            .await?;
        if result.rows_affected() > 0 {
            mutation.complete([chapter_id]);
        } else {
            mutation.unchanged();
        }

        Ok(())
    }

    async fn get_download_queue(
        &self,
        chapter_ids: &[i64],
    ) -> Result<Vec<DownloadQueueEntry>, DownloadRepositoryError> {
        let mut query = r#"
        SELECT
            dq.source_id,
            dq.source_name,
            dq.manga_id,
            dq.manga_title, 
            dq.chapter_id,
            dq.chapter_title, 
            COALESCE(SUM(dq.downloaded), 0),
            COUNT(1),
            dq.priority,
            dq.date_added
        FROM download_queue dq"#
            .to_string();

        if !chapter_ids.is_empty() {
            query = format!(
                r#"{query}
                WHERE dq.chapter_id IN ({})"#,
                vec!["?"; chapter_ids.len()].join(",")
            );
        }

        query = format!(
            r#"{query}
            GROUP BY dq.chapter_id
            ORDER BY dq.priority ASC, dq.date_added ASC, dq.chapter_id ASC"#
        );

        let mut query = sqlx::query(AssertSqlSafe(query));
        for chapter_id in chapter_ids {
            query = query.bind(chapter_id);
        }

        let data = query
            .fetch_all(self.pool.read())
            .await?
            .iter()
            .map(|row| DownloadQueueEntry {
                source_id: row.get(0),
                source_name: row.get(1),
                manga_id: row.get(2),
                manga_title: row.get(3),
                chapter_id: row.get(4),
                chapter_title: row.get(5),
                downloaded: row.get(6),
                total: row.get(7),
                priority: row.get(8),
                date_added: row.get(9),
            })
            .collect();

        Ok(data)
    }

    async fn delete_single_chapter_download_queue(
        &self,
        chapter_id: i64,
    ) -> Result<(), DownloadRepositoryError> {
        let mutation = self.updates.mutation().await;
        let result = sqlx::query(r#"DELETE FROM download_queue WHERE chapter_id = ?"#)
            .bind(chapter_id)
            .execute(self.pool.write())
            .await?;
        if result.rows_affected() > 0 {
            mutation.complete([chapter_id]);
        } else {
            mutation.unchanged();
        }

        Ok(())
    }

    async fn delete_download_queue_by_chapter_id(
        &self,
        id: i64,
    ) -> Result<(), DownloadRepositoryError> {
        // Priorities are ordering keys; gaps do not change the remaining order.
        self.delete_single_chapter_download_queue(id).await
    }

    async fn move_chapter_in_queue(
        &self,
        chapter_id: i64,
        up: bool,
    ) -> Result<(), DownloadRepositoryError> {
        let mutation = self.updates.mutation().await;
        let mut changed = vec![];
        let mut tx = self.pool.write().begin().await?;

        let current_priority: Option<i64> =
            sqlx::query_scalar("SELECT priority FROM download_queue WHERE chapter_id = ? LIMIT 1")
                .bind(chapter_id)
                .fetch_optional(&mut *tx)
                .await?;

        if let Some(current_priority) = current_priority {
            let query = if up {
                "SELECT chapter_id, priority FROM download_queue \
                 WHERE priority < ? \
                 ORDER BY priority DESC, date_added DESC, chapter_id DESC LIMIT 1"
            } else {
                "SELECT chapter_id, priority FROM download_queue \
                 WHERE priority > ? \
                 ORDER BY priority ASC, date_added ASC, chapter_id ASC LIMIT 1"
            };
            let neighbour: Option<(i64, i64)> = sqlx::query_as(query)
                .bind(current_priority)
                .fetch_optional(&mut *tx)
                .await?;

            // Resolve the neighbour and swap both chapters using the same
            // transaction, so moves follow the current queue across gaps.
            if let Some((neighbour_id, neighbour_priority)) = neighbour {
                sqlx::query(
                    "UPDATE download_queue \
                     SET priority = CASE WHEN chapter_id = ? THEN ? ELSE ? END \
                     WHERE chapter_id IN (?, ?)",
                )
                .bind(chapter_id)
                .bind(neighbour_priority)
                .bind(current_priority)
                .bind(chapter_id)
                .bind(neighbour_id)
                .execute(&mut *tx)
                .await?;
                changed.extend([chapter_id, neighbour_id]);
            }
        }

        tx.commit().await?;
        if changed.is_empty() {
            mutation.unchanged();
        } else {
            mutation.complete(changed);
        }

        Ok(())
    }
}
