use std::{
    future::Future,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::domain::{
    entities::user::User,
    repositories::user::UserRepository,
    services::user::{UserError, UserService},
};

const SESSION_LENGTH: Duration = Duration::from_secs(31 * 24 * 60 * 60);

/// Who makes a request.
#[derive(Debug, Clone)]
pub struct Claims {
    pub sub: i64,
    pub account_id: i64,
    pub username: String,
    pub is_admin: bool,
    pub exp: usize,
}

/// What a sign in token holds. The name and role are left out, as they come
/// from the account on every request.
#[derive(Serialize, Deserialize)]
struct Session {
    sub: i64,
    account_id: Option<i64>,
    /// Ties the token to the account and its current password.
    key: String,
    exp: usize,
}

/// Password hashes have a random salt, so each password change and each
/// account gets its own key, even if the account reuses an ID or password.
fn session_key(user: &User) -> String {
    Sha256::digest(&user.password)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// A token that signs `user` in until it expires, the password changes or the
/// account is deleted.
pub fn issue_token(secret: &str, user: &User) -> Result<String> {
    let session = Session {
        sub: user.id,
        account_id: Some(user.account_id),
        key: session_key(user),
        exp: (now() + SESSION_LENGTH).as_secs() as usize,
    };
    Ok(jsonwebtoken::encode(
        &Header::default(),
        &session,
        &EncodingKey::from_secret(secret.as_bytes()),
    )?)
}

/// Who `token` signs in, or `None` if it is no longer valid.
pub async fn authenticate<R: UserRepository>(
    secret: &str,
    users: &UserService<R>,
    token: &str,
) -> Result<Option<Claims>, UserError> {
    let mut validation = Validation::default();
    // The same clock sets and checks the expiry.
    validation.leeway = 0;
    let key = DecodingKey::from_secret(secret.as_bytes());
    let Ok(session) = jsonwebtoken::decode::<Session>(token, &key, &validation) else {
        return Ok(None);
    };
    let session = session.claims;

    let user = match users.fetch_user_by_id(session.sub).await {
        Ok(user) => user,
        Err(UserError::UserNotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let valid = session.key == session_key(&user)
        && session.account_id.is_none_or(|id| id == user.account_id);
    Ok(valid.then_some(Claims {
        sub: user.id,
        account_id: user.account_id,
        username: user.username,
        is_admin: user.is_admin,
        exp: session.exp,
    }))
}

/// Like [`authenticate`], and also returns a future that finishes when the
/// session ends, for connections that stay open.
pub async fn authenticate_connection<R: UserRepository>(
    secret: String,
    users: UserService<R>,
    token: String,
) -> Result<Option<(Claims, impl Future<Output = ()>)>, UserError> {
    // Subscribed before the check, so that no change is missed in between.
    let mut changes = users.subscribe_changes();
    let Some(claims) = authenticate(&secret, &users, &token).await? else {
        return Ok(None);
    };
    let expiry = Duration::from_secs(claims.exp as u64).saturating_sub(now());

    let ended = async move {
        let changed = async {
            while changes.changed().await.is_ok() {
                // Closing after a failed check is safe, as clients reconnect.
                if !matches!(authenticate(&secret, &users, &token).await, Ok(Some(_))) {
                    return;
                }
            }
        };
        tokio::select! {
            () = changed => {}
            () = tokio::time::sleep(expiry) => {}
        }
    };
    Ok(Some((claims, ended)))
}
