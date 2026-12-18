//! Who may call an operation. Root objects set a guard for all of their fields;
//! a field can set its own instead. `tests/access.rs` checks the result.

use async_graphql::{Context, Guard, Result};
use async_trait::async_trait;

use crate::infrastructure::auth::Claims;

/// Anyone, without signing in.
pub struct PublicGuard;

#[async_trait]
impl Guard for PublicGuard {
    async fn check(&self, _: &Context<'_>) -> Result<()> {
        Ok(())
    }
}

/// Any signed in user.
pub struct UserGuard;

#[async_trait]
impl Guard for UserGuard {
    async fn check(&self, ctx: &Context<'_>) -> Result<()> {
        claims(ctx).map(|_| ())
    }
}

/// Admins, who manage what all users share: accounts, sources and downloads.
pub struct AdminGuard;

#[async_trait]
impl Guard for AdminGuard {
    async fn check(&self, ctx: &Context<'_>) -> Result<()> {
        if claims(ctx)?.is_admin {
            return Ok(());
        }

        Err("Forbidden".into())
    }
}

fn claims<'a>(ctx: &Context<'a>) -> Result<&'a Claims> {
    ctx.data::<Claims>()
        .map_err(|_| "token not exists, please login".into())
}
