use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use sqlx::{AssertSqlSafe, Row};
use tanoshi_tracker::{
    AniList, MyAnimeList, Session, Tracker, TrackerManga, anilist, myanimelist,
    oauth2::PkceCodeVerifier,
};

use crate::{
    domain::{
        entities::tracker::{PendingProgress, Token, TrackedManga, TrackerStatusUpdate},
        repositories::tracker::{TrackerRepository, TrackerRepositoryError},
    },
    infrastructure::database::Pool,
};

#[derive(Clone)]
pub struct TrackerRepositoryImpl {
    pool: Pool,
    clients: Arc<HashMap<&'static str, Box<dyn Tracker>>>,
}

impl TrackerRepositoryImpl {
    pub fn new<P: Into<Pool>>(pool: P, mal: Option<MyAnimeList>, anilist: Option<AniList>) -> Self {
        let mut clients = HashMap::new();
        if let Some(mal) = mal {
            clients.insert(myanimelist::NAME, Box::new(mal) as Box<dyn Tracker>);
        }
        if let Some(anilist) = anilist {
            clients.insert(anilist::NAME, Box::new(anilist) as Box<dyn Tracker>);
        }

        Self {
            pool: pool.into(),
            clients: Arc::new(clients),
        }
    }
}

#[async_trait]
impl TrackerRepository for TrackerRepositoryImpl {
    fn trackers(&self) -> Vec<&'static str> {
        self.clients.keys().copied().collect()
    }

    fn get_authorize_url(&self, tracker: &str) -> Result<Session, TrackerRepositoryError> {
        let session = self
            .clients
            .get(tracker)
            .ok_or(TrackerRepositoryError::NoTracker)?
            .get_authorize_url()
            .map_err(|e| TrackerRepositoryError::Other(anyhow::anyhow!("{e}")))?;

        Ok(session)
    }

    async fn exchange_code(
        &self,
        tracker: &str,
        code: String,
        pkce_code_verifier: Option<PkceCodeVerifier>,
    ) -> Result<Token, TrackerRepositoryError> {
        let token = self
            .clients
            .get(tracker)
            .ok_or(TrackerRepositoryError::NoTracker)?
            .exchange_code(code, pkce_code_verifier)
            .await
            .map_err(|e| TrackerRepositoryError::Other(anyhow::anyhow!("{e}")))?;

        Ok(Token {
            token_type: token.token_type,
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_in: token.expires_in,
        })
    }

    async fn refresh_token(
        &self,
        tracker: &str,
        refresh_token: &str,
    ) -> Result<Token, TrackerRepositoryError> {
        match self
            .clients
            .get(tracker)
            .ok_or(TrackerRepositoryError::NoTracker)?
            .refresh_token(refresh_token.to_string())
            .await
        {
            Ok(token) => Ok(Token {
                token_type: token.token_type,
                access_token: token.access_token,
                refresh_token: token.refresh_token,
                expires_in: token.expires_in,
            }),
            Err(tanoshi_tracker::Error::Unauthorized) => Err(TrackerRepositoryError::Unauthorized),
            Err(e) => Err(TrackerRepositoryError::Other(anyhow::anyhow!("{e}"))),
        }
    }

    async fn insert_tracker_credential(
        &self,
        account_id: i64,
        tracker: &str,
        token: Token,
    ) -> Result<(), TrackerRepositoryError> {
        // A user may have been deleted while the tracker exchanged the code.
        let result = sqlx::query(
            r#"INSERT INTO tracker_credential(
                user_id,
                tracker,
                token_type,
                expires_in,
                access_token,
                refresh_token
            ) SELECT id, ?, ?, ?, ?, ? FROM user WHERE account_id = ?
            ON CONFLICT(user_id, tracker) DO UPDATE SET
            token_type = excluded.token_type,
            expires_in = excluded.expires_in,
            access_token = excluded.access_token,
            refresh_token = excluded.refresh_token"#,
        )
        .bind(tracker)
        .bind(token.token_type)
        .bind(token.expires_in)
        .bind(token.access_token)
        .bind(token.refresh_token)
        .bind(account_id)
        .execute(self.pool.write())
        .await?;
        if result.rows_affected() == 0 {
            return Err(TrackerRepositoryError::Unauthorized);
        }

        Ok(())
    }

    async fn get_user_tracker_token(
        &self,
        tracker: &str,
        user_id: i64,
    ) -> Result<(i64, Token), TrackerRepositoryError> {
        let row = sqlx::query(
            r#"SELECT token_type, access_token, refresh_token, expires_in, account_id
               FROM tracker_credential JOIN user ON user.id = user_id
               WHERE user_id = ? AND tracker = ?"#,
        )
        .bind(user_id)
        .bind(tracker)
        .fetch_one(self.pool.read())
        .await?;

        Ok((
            row.get(4),
            Token {
                token_type: row.get(0),
                access_token: row.get(1),
                refresh_token: row.get(2),
                expires_in: row.get(3),
            },
        ))
    }

    async fn delete_user_tracker_login(
        &self,
        tracker: &str,
        user_id: i64,
    ) -> Result<u64, TrackerRepositoryError> {
        Ok(
            sqlx::query("DELETE FROM tracker_credential WHERE user_id = ? AND tracker = ?")
                .bind(user_id)
                .bind(tracker)
                .execute(self.pool.write())
                .await?
                .rows_affected(),
        )
    }

    async fn search_manga(
        &self,
        token: &Token,
        tracker: &str,
        title: &str,
    ) -> Result<Vec<TrackerManga>, TrackerRepositoryError> {
        match self
            .clients
            .get(tracker)
            .ok_or(TrackerRepositoryError::NoTracker)?
            .search_manga(token.access_token.clone(), title.to_string())
            .await
        {
            Ok(manga) => Ok(manga),
            Err(tanoshi_tracker::Error::Unauthorized) => Err(TrackerRepositoryError::Unauthorized),
            Err(e) => Err(TrackerRepositoryError::Other(anyhow::anyhow!("{e}"))),
        }
    }

    async fn get_tracked_manga_id(
        &self,
        user_id: i64,
        manga_id: i64,
    ) -> Result<Vec<TrackedManga>, TrackerRepositoryError> {
        let query = sqlx::query(
            r#"
        SELECT m.id as manga_id, tc.tracker, tm.tracker_manga_id FROM tracker_credential tc
        LEFT JOIN manga m ON m.id = ?
        LEFT JOIN tracker_manga tm ON tc.tracker = tm.tracker AND tm.manga_id = m.id
            AND tm.user_id = tc.user_id
        WHERE tc.user_id = ?;
        "#,
        );

        let rows = query
            .bind(manga_id)
            .bind(user_id)
            .fetch_all(self.pool.read())
            .await?
            .iter()
            .map(|row| TrackedManga {
                manga_id: row.get(0),
                tracker: row.get(1),
                tracker_manga_id: row.get(2),
            })
            .collect();

        Ok(rows)
    }

    async fn get_tracked_manga_id_by_manga_ids(
        &self,
        user_id: i64,
        manga_ids: &[i64],
    ) -> Result<Vec<TrackedManga>, TrackerRepositoryError> {
        let query_str = format!(
            r#"SELECT m.id as manga_id, tc.tracker, tm.tracker_manga_id FROM tracker_credential tc
                LEFT JOIN manga m ON m.id IN ({})
                LEFT JOIN tracker_manga tm ON tc.tracker = tm.tracker AND tm.manga_id = m.id
                    AND tm.user_id = tc.user_id
                WHERE tc.user_id = ?"#,
            vec!["?"; manga_ids.len()].join(",")
        );

        let mut query = sqlx::query(AssertSqlSafe(query_str));

        for manga_id in manga_ids {
            query = query.bind(manga_id);
        }

        let rows = query
            .bind(user_id)
            .fetch_all(self.pool.read())
            .await?
            .iter()
            .map(|row| TrackedManga {
                manga_id: row.get(0),
                tracker: row.get(1),
                tracker_manga_id: row.get(2),
            })
            .collect();

        Ok(rows)
    }

    async fn fetch_manga_details(
        &self,
        token: &str,
        tracker: &str,
        tracker_manga_id: i64,
    ) -> Result<TrackerManga, TrackerRepositoryError> {
        match self
            .clients
            .get(tracker)
            .ok_or(TrackerRepositoryError::NoTracker)?
            .get_manga_details(token.to_string(), tracker_manga_id)
            .await
        {
            Ok(manga) => Ok(manga),
            Err(tanoshi_tracker::Error::Unauthorized) => Err(TrackerRepositoryError::Unauthorized),
            Err(e) => Err(TrackerRepositoryError::Other(anyhow::anyhow!("{e}"))),
        }
    }

    async fn update_manga_tracking_status(
        &self,
        token: &str,
        tracker: &str,
        tracker_manga_id: i64,
        update: TrackerStatusUpdate,
    ) -> Result<(), TrackerRepositoryError> {
        match self
            .clients
            .get(tracker)
            .ok_or(TrackerRepositoryError::NoTracker)?
            .update_tracker_status(
                token.to_string(),
                tracker_manga_id,
                update.previous.as_ref(),
                update.status,
                update.score,
                update.progress,
                update.started_at,
                update.completed_at,
            )
            .await
        {
            Ok(manga) => Ok(manga),
            Err(tanoshi_tracker::Error::Unauthorized) => Err(TrackerRepositoryError::Unauthorized),
            Err(e) => Err(TrackerRepositoryError::Other(anyhow::anyhow!("{e}"))),
        }
    }

    async fn get_pending_progress(
        &self,
        tracker: &str,
    ) -> Result<Vec<PendingProgress>, TrackerRepositoryError> {
        let rows = sqlx::query(
            r#"
            SELECT tm.user_id, tm.tracker_manga_id, tm.pending_progress
            FROM tracker_manga tm
                JOIN tracker_credential tc
                    ON tc.user_id = tm.user_id AND tc.tracker = tm.tracker
            WHERE tm.tracker = ? AND tm.pending_progress IS NOT NULL"#,
        )
        .bind(tracker)
        .fetch_all(self.pool.read())
        .await?
        .iter()
        .map(|row| PendingProgress {
            user_id: row.get(0),
            tracker_manga_id: row.get(1),
            progress: row.get(2),
        })
        .collect();

        Ok(rows)
    }

    async fn is_pending(
        &self,
        tracker: &str,
        pending: &PendingProgress,
    ) -> Result<bool, TrackerRepositoryError> {
        Ok(sqlx::query_scalar(
            r#"SELECT EXISTS(SELECT 1 FROM tracker_manga
                WHERE user_id = ? AND tracker = ? AND tracker_manga_id = ?
                    AND pending_progress = ?)"#,
        )
        .bind(pending.user_id)
        .bind(tracker)
        .bind(&pending.tracker_manga_id)
        .bind(pending.progress)
        .fetch_one(self.pool.read())
        .await?)
    }

    async fn begin_correction(
        &self,
        user_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
    ) -> Result<(), TrackerRepositoryError> {
        // Leave pending_progress intact in case the request fails or is
        // cancelled. Zero means no chapters have arrived since it began.
        sqlx::query(
            r#"UPDATE tracker_manga SET progress_during_change = 0
            WHERE user_id = ? AND tracker = ? AND tracker_manga_id = ?"#,
        )
        .bind(user_id)
        .bind(tracker)
        .bind(tracker_manga_id)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    async fn finish_correction(
        &self,
        user_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
    ) -> Result<(), TrackerRepositoryError> {
        sqlx::query(
            r#"UPDATE tracker_manga SET pending_progress = NULLIF(progress_during_change, 0),
                progress_during_change = NULL
            WHERE user_id = ? AND tracker = ? AND tracker_manga_id = ?
                AND progress_during_change IS NOT NULL"#,
        )
        .bind(user_id)
        .bind(tracker)
        .bind(tracker_manga_id)
        .execute(self.pool.write())
        .await?;
        Ok(())
    }

    async fn clear_pending_progress(
        &self,
        tracker: &str,
        pending: &PendingProgress,
    ) -> Result<(), TrackerRepositoryError> {
        sqlx::query(
            r#"
            UPDATE tracker_manga SET pending_progress = NULL, progress_during_change = NULL
            WHERE user_id = ? AND tracker = ? AND tracker_manga_id = ?
                AND pending_progress = ?"#,
        )
        .bind(pending.user_id)
        .bind(tracker)
        .bind(&pending.tracker_manga_id)
        .bind(pending.progress)
        .execute(self.pool.write())
        .await?;

        Ok(())
    }

    async fn update_tracker_manga_id(
        &self,
        user_id: i64,
        manga_id: i64,
        tracker: &str,
        tracker_manga_id: &str,
    ) -> Result<(), TrackerRepositoryError> {
        sqlx::query(
            r#"
            INSERT INTO tracker_manga(
                user_id,
                manga_id,
                tracker,
                tracker_manga_id
            ) VALUES (?, ?, ?, ?)"#,
        )
        .bind(user_id)
        .bind(manga_id)
        .bind(tracker)
        .bind(tracker_manga_id)
        .execute(self.pool.write())
        .await?;

        Ok(())
    }

    async fn delete_tracker_manga_id(
        &self,
        user_id: i64,
        manga_id: i64,
        tracker: &str,
    ) -> Result<(), TrackerRepositoryError> {
        sqlx::query(
            r#"
            DELETE FROM tracker_manga
            WHERE user_id = ? AND manga_id = ? AND tracker = ?
            "#,
        )
        .bind(user_id)
        .bind(manga_id)
        .bind(tracker)
        .execute(self.pool.write())
        .await?;

        Ok(())
    }
}
