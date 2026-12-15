use async_graphql::{Context, Object, Result, SimpleObject};

use super::guard::PublicGuard;
use crate::{
    domain::services::user::UserService,
    infrastructure::{auth::Claims, domain::repositories::user::UserRepositoryImpl},
};

#[derive(Debug, SimpleObject)]
struct Status {
    activated: bool,
    version: String,
    loggedin: bool,
    /// Whether the signed in user is an admin.
    is_admin: bool,
}

#[derive(Default)]
pub struct StatusRoot;

#[Object(guard = "PublicGuard")]
impl StatusRoot {
    async fn server_status(&self, ctx: &Context<'_>) -> Result<Status> {
        let claims = ctx.data_opt::<Claims>();

        let activated = !ctx
            .data::<UserService<UserRepositoryImpl>>()?
            .fetch_all_users()
            .await?
            .is_empty();
        let version = env!("CARGO_PKG_VERSION").to_string();

        Ok(Status {
            activated,
            version,
            loggedin: claims.is_some(),
            is_admin: claims.is_some_and(|claims| claims.is_admin),
        })
    }
}
