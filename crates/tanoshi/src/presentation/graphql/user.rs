use super::guard::{AdminGuard, PublicGuard, UserGuard};
use crate::{
    domain::services::{tracker::TrackerService, user::UserService},
    infrastructure::{
        auth::{self, Claims},
        config::Config,
        domain::repositories::{tracker::TrackerRepositoryImpl, user::UserRepositoryImpl},
    },
};
use async_graphql::{Context, InputObject, Object, Result};
use tanoshi_tracker::{anilist, myanimelist};

pub struct User {
    pub id: i64,
    pub username: String,
    pub password: String,
    pub is_admin: bool,
    telegram_chat_id: Option<i64>,
    pushover_user_key: Option<String>,
    gotify_token: Option<String>,
}

impl From<crate::domain::entities::user::User> for User {
    fn from(val: crate::domain::entities::user::User) -> Self {
        Self {
            id: val.id,
            username: val.username,
            password: val.password,
            is_admin: val.is_admin,
            telegram_chat_id: val.telegram_chat_id,
            pushover_user_key: val.pushover_user_key,
            gotify_token: val.gotify_token,
        }
    }
}

impl From<User> for crate::domain::entities::user::User {
    fn from(val: User) -> Self {
        Self {
            id: val.id,
            username: val.username,
            password: val.password,
            is_admin: val.is_admin,
            ..Default::default()
        }
    }
}

#[Object]
impl User {
    async fn id(&self) -> i64 {
        self.id
    }

    async fn username(&self) -> String {
        self.username.clone()
    }

    async fn is_admin(&self) -> bool {
        self.is_admin
    }

    async fn telegram_chat_id(&self) -> Option<i64> {
        self.telegram_chat_id
    }

    async fn pushover_user_key(&self) -> Option<String> {
        self.pushover_user_key.clone()
    }

    async fn gotify_token(&self) -> Option<String> {
        self.gotify_token.clone()
    }

    async fn myanimelist_status(&self, ctx: &Context<'_>) -> Result<bool> {
        let user = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        Ok(ctx
            .data::<TrackerService<TrackerRepositoryImpl>>()?
            .check_tracker_login(myanimelist::NAME, user.sub)
            .await
            .is_ok())
    }

    async fn anilist_status(&self, ctx: &Context<'_>) -> Result<bool> {
        let user = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        Ok(ctx
            .data::<TrackerService<TrackerRepositoryImpl>>()?
            .check_tracker_login(anilist::NAME, user.sub)
            .await
            .is_ok())
    }
}

#[derive(InputObject)]
struct ProfileInput {
    pub telegram_chat_id: Option<i64>,
    #[graphql(secret)]
    pub pushover_user_key: Option<String>,
    #[graphql(secret)]
    pub gotify_token: Option<String>,
}

#[derive(InputObject)]
struct LoginInput {
    username: String,
    #[graphql(secret)]
    password: String,
}

#[derive(InputObject)]
struct ChangePasswordInput {
    #[graphql(secret)]
    old_password: String,
    #[graphql(secret)]
    new_password: String,
}

#[derive(Default)]
pub struct UserRoot;

#[Object(guard = "UserGuard")]
impl UserRoot {
    #[graphql(guard = "PublicGuard")]
    async fn login(&self, ctx: &Context<'_>, login: LoginInput) -> Result<String> {
        let user = ctx
            .data::<UserService<UserRepositoryImpl>>()?
            .verify_password(&login.username, &login.password)
            .await?;

        Ok(auth::issue_token(&ctx.data::<Config>()?.secret, &user)?)
    }

    /// Leaves out notification keys, which only their owner gets from `me`.
    #[graphql(guard = "AdminGuard")]
    async fn users(&self, ctx: &Context<'_>) -> Result<Vec<User>> {
        let users = ctx
            .data::<UserService<UserRepositoryImpl>>()?
            .fetch_all_users()
            .await?;

        Ok(users
            .into_iter()
            .map(|user| User {
                telegram_chat_id: None,
                pushover_user_key: None,
                gotify_token: None,
                ..user.into()
            })
            .collect())
    }

    async fn me(&self, ctx: &Context<'_>) -> Result<User> {
        let claim = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        let user = ctx
            .data::<UserService<UserRepositoryImpl>>()?
            .fetch_user_by_id(claim.sub)
            .await?
            .into();

        Ok(user)
    }
}

#[derive(Default)]
pub struct UserMutationRoot;

#[Object(guard = "UserGuard")]
impl UserMutationRoot {
    /// The first account needs no sign in and is always an admin. Later ones
    /// are created by an admin.
    #[graphql(guard = "PublicGuard")]
    async fn register(
        &self,
        ctx: &Context<'_>,
        login: LoginInput,
        #[graphql(desc = "role", default = false)] is_admin: bool,
    ) -> Result<i64> {
        let by_admin = ctx
            .data_opt::<Claims>()
            .is_some_and(|claims| claims.is_admin);

        Ok(ctx
            .data::<UserService<UserRepositoryImpl>>()?
            .create_user(&login.username, &login.password, is_admin, by_admin)
            .await?)
    }

    #[graphql(guard = "AdminGuard")]
    async fn delete_user(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "user id")] user_id: i64,
    ) -> Result<i64> {
        ctx.data::<UserService<UserRepositoryImpl>>()?
            .delete_user(user_id)
            .await?;

        Ok(1)
    }

    /// Signs out every session of the user, and returns a new token for the
    /// caller.
    async fn change_password(
        &self,
        ctx: &Context<'_>,
        input: ChangePasswordInput,
    ) -> Result<String> {
        let claims = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        let user = ctx
            .data::<UserService<UserRepositoryImpl>>()?
            .change_password(claims.sub, &input.old_password, &input.new_password)
            .await?;

        Ok(auth::issue_token(&ctx.data::<Config>()?.secret, &user)?)
    }

    async fn update_profile(&self, ctx: &Context<'_>, input: ProfileInput) -> Result<u64> {
        let claims = ctx
            .data::<Claims>()
            .map_err(|_| "token not exists, please login")?;

        ctx.data::<UserService<UserRepositoryImpl>>()?
            .update_profile(
                claims.sub,
                input.telegram_chat_id,
                input.pushover_user_key,
                input.gotify_token,
            )
            .await?;

        Ok(1)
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
