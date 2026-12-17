use async_graphql::{Context, InputObject, Object, Result, SimpleObject};
use chrono::NaiveDateTime;

use super::guard::UserGuard;
use crate::domain::entities::tracker::{MangaTracker, TrackerStatusUpdate};
use crate::domain::services::tracker::TrackerService;
use crate::infrastructure::auth::Claims;
use crate::infrastructure::domain::repositories::tracker::TrackerRepositoryImpl;
use tanoshi_tracker::{anilist, myanimelist};

#[derive(SimpleObject)]
pub struct Session {
    pub authorize_url: String,
}

#[derive(Debug, Default, SimpleObject)]
pub struct TrackerStatus {
    pub tracker: String,
    pub tracker_manga_id: Option<String>,
    pub tracker_manga_title: Option<String>,
    pub status: Option<String>,
    pub score: Option<i64>,
    pub num_chapters_read: Option<i64>,
    pub start_date: Option<NaiveDateTime>,
    pub finish_date: Option<NaiveDateTime>,
    /// Why the status is missing.
    pub error: Option<String>,
}

impl From<MangaTracker> for TrackerStatus {
    fn from(
        MangaTracker {
            status: other,
            error,
        }: MangaTracker,
    ) -> Self {
        Self {
            error,
            tracker: other.tracker,
            tracker_manga_id: other.tracker_manga_id,
            tracker_manga_title: other.tracker_manga_title,
            status: other.status,
            score: other.score,
            num_chapters_read: other.num_chapters_read,
            start_date: other.start_date,
            finish_date: other.finish_date,
        }
    }
}

#[derive(Debug, Default, InputObject)]
pub struct TrackerStatusInput {
    pub status: Option<String>,
    pub score: Option<i64>,
    pub num_chapters_read: Option<i64>,
    pub start_date: Option<NaiveDateTime>,
    pub finish_date: Option<NaiveDateTime>,
}

#[derive(Default, SimpleObject)]
pub struct TrackerManga {
    pub tracker: String,
    pub tracker_manga_id: String,
    pub title: String,
    pub synopsis: String,
    pub cover_url: String,
    pub status: String,
}

impl From<tanoshi_tracker::TrackerManga> for TrackerManga {
    fn from(other: tanoshi_tracker::TrackerManga) -> Self {
        Self {
            tracker: other.tracker,
            tracker_manga_id: other.tracker_manga_id,
            title: other.title,
            synopsis: other.synopsis,
            cover_url: other.cover_url,
            status: other.status,
        }
    }
}

fn login_start(ctx: &Context<'_>, tracker: &str) -> Result<Session> {
    let user = ctx
        .data::<Claims>()
        .map_err(|_| "token not exists, please login")?;
    let authorize_url = ctx
        .data::<TrackerService<TrackerRepositoryImpl>>()?
        .login_start(user.account_id, tracker)?;

    Ok(Session { authorize_url })
}

async fn login_end(ctx: &Context<'_>, tracker: &str, code: String, state: &str) -> Result<String> {
    let user = ctx
        .data::<Claims>()
        .map_err(|_| "token not exists, please login")?;
    ctx.data::<TrackerService<TrackerRepositoryImpl>>()?
        .login_end(user.sub, user.account_id, tracker, code, state)
        .await?;

    Ok("Success".to_string())
}

#[derive(Default)]
pub struct TrackingRoot;

#[Object(guard = "UserGuard")]
impl TrackingRoot {
    async fn myanimelist_login_start(&self, ctx: &Context<'_>) -> Result<Session> {
        login_start(ctx, myanimelist::NAME)
    }

    async fn myanimelist_login_end(
        &self,
        ctx: &Context<'_>,
        #[graphql(secret)] code: String,
        #[graphql(secret)] state: String,
    ) -> Result<String> {
        login_end(ctx, myanimelist::NAME, code, &state).await
    }

    async fn anilist_login_start(&self, ctx: &Context<'_>) -> Result<Session> {
        login_start(ctx, anilist::NAME)
    }

    async fn anilist_login_end(
        &self,
        ctx: &Context<'_>,
        #[graphql(secret)] code: String,
        #[graphql(secret)] state: String,
    ) -> Result<String> {
        login_end(ctx, anilist::NAME, code, &state).await
    }

    async fn search_tracker_manga(
        &self,
        ctx: &Context<'_>,
        tracker: String,
        title: String,
    ) -> Result<Vec<TrackerManga>> {
        let claim = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        let manga = ctx
            .data::<TrackerService<TrackerRepositoryImpl>>()?
            .search_manga(claim.sub, &tracker, &title)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();

        Ok(manga)
    }

    async fn manga_tracker_status(
        &self,
        ctx: &Context<'_>,
        manga_id: i64,
    ) -> Result<Vec<TrackerStatus>> {
        let claim = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        let status = ctx
            .data::<TrackerService<TrackerRepositoryImpl>>()?
            .fetch_manga_tracking_status(claim.sub, manga_id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();

        Ok(status)
    }
}

#[derive(Default)]
pub struct TrackingMutationRoot;

#[Object(guard = "UserGuard")]
impl TrackingMutationRoot {
    async fn track_manga(
        &self,
        ctx: &Context<'_>,
        tracker: String,
        manga_id: i64,
        tracker_manga_id: String,
    ) -> Result<i64> {
        let claims = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        ctx.data::<TrackerService<TrackerRepositoryImpl>>()?
            .track_manga(claims.sub, manga_id, &tracker, &tracker_manga_id)
            .await?;

        Ok(1)
    }

    async fn untrack_manga(
        &self,
        ctx: &Context<'_>,
        tracker: String,
        manga_id: i64,
    ) -> Result<u64> {
        let claims = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        ctx.data::<TrackerService<TrackerRepositoryImpl>>()?
            .untrack_manga(claims.sub, manga_id, &tracker)
            .await?;

        Ok(1)
    }

    async fn update_tracker_status(
        &self,
        ctx: &Context<'_>,
        tracker: String,
        tracker_manga_id: String,
        status: TrackerStatusInput,
    ) -> Result<bool> {
        let claims = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        ctx.data::<TrackerService<TrackerRepositoryImpl>>()?
            .update_manga_tracking_status(
                claims.sub,
                &tracker,
                tracker_manga_id,
                TrackerStatusUpdate {
                    previous: None,
                    status: status.status,
                    score: status.score,
                    progress: status.num_chapters_read,
                    started_at: status.start_date,
                    completed_at: status.finish_date,
                },
            )
            .await?;

        Ok(true)
    }

    async fn tracker_logout(&self, ctx: &Context<'_>, tracker: String) -> Result<u64> {
        let claims = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        ctx.data::<TrackerService<TrackerRepositoryImpl>>()?
            .logout_tracker(claims.sub, &tracker)
            .await?;

        Ok(1)
    }
}
