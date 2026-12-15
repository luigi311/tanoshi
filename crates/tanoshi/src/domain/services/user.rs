use rand::Rng;
use thiserror::Error;
use tokio::sync::watch;

use crate::domain::{
    entities::user::User,
    repositories::user::{UserRepository, UserRepositoryError},
};

#[derive(Debug, Error)]
pub enum UserError {
    #[error("user not found")]
    UserNotFound,
    #[error("incorrect password")]
    WrongPassword,
    #[error("Forbidden")]
    Forbidden,
    #[error("the last admin can't be deleted")]
    LastAdmin,
    #[error("insufficient password length")]
    InsufficientPasswordLength,
    #[error("repository error: {0}")]
    RepositoryError(UserRepositoryError),
    #[error("other: {0}")]
    Other(String),
}

impl From<UserRepositoryError> for UserError {
    fn from(error: UserRepositoryError) -> Self {
        match error {
            UserRepositoryError::NotFound => Self::UserNotFound,
            UserRepositoryError::AdminRequired => Self::Forbidden,
            UserRepositoryError::LastAdmin => Self::LastAdmin,
            error => Self::RepositoryError(error),
        }
    }
}

#[derive(Clone)]
pub struct UserService<R>
where
    R: UserRepository,
{
    repo: R,
    /// Notified when an account is deleted or gets a new password.
    changes: watch::Sender<()>,
}

impl<R> UserService<R>
where
    R: UserRepository,
{
    pub fn new(repo: R) -> Self {
        Self {
            repo,
            changes: watch::Sender::new(()),
        }
    }

    /// Notified when an account is deleted or gets a new password, either of
    /// which ends its sessions.
    pub fn subscribe_changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// Anyone may create the first user, who always becomes an admin. Later
    /// ones have to be created `by_admin`.
    pub async fn create_user(
        &self,
        username: &str,
        password: &str,
        is_admin: bool,
        by_admin: bool,
    ) -> Result<i64, UserError> {
        // Adding the user checks this again. Here it spares hashing the
        // password for anyone who asks.
        if !by_admin && self.repo.get_users_count().await? > 0 {
            return Err(UserError::Forbidden);
        }

        if password.len() < 8 {
            return Err(UserError::InsufficientPasswordLength);
        }

        let mut salt: [u8; 32] = [0; 32];
        rand::rng().fill_bytes(&mut salt);

        let hash = {
            let config = argon2::Config::default();
            argon2::hash_encoded(password.as_bytes(), &salt, &config)
                .map_err(|e| UserError::Other(format!("{e}")))?
        };

        let user = User {
            username: username.to_string(),
            password: hash,
            is_admin,
            ..Default::default()
        };

        Ok(self.repo.insert_user(user, by_admin).await?)
    }

    pub async fn delete_user(&self, user_id: i64) -> Result<(), UserError>
    where
        R: Clone + 'static,
    {
        let repo = self.repo.clone();
        self.end_sessions_after(async move { repo.delete_user(user_id).await })
            .await
    }

    /// Finishes even if the caller stops waiting, as a request does when its
    /// client disconnects. Otherwise open connections could miss the change.
    async fn end_sessions_after<T: Send + 'static>(
        &self,
        write: impl Future<Output = Result<T, UserRepositoryError>> + Send + 'static,
    ) -> Result<T, UserError> {
        let changes = self.changes.clone();
        let task = tokio::spawn(async move {
            let written = write.await?;
            changes.send_replace(());
            Ok::<_, UserRepositoryError>(written)
        });

        Ok(task.await.map_err(|e| UserError::Other(e.to_string()))??)
    }

    /// Returns the user whose password was checked.
    pub async fn verify_password(&self, username: &str, password: &str) -> Result<User, UserError> {
        let user = self.repo.get_user_by_username(username.to_owned()).await?;

        if !argon2::verify_encoded(&user.password, password.as_bytes())
            .map_err(|e| UserError::Other(format!("{e}")))?
        {
            return Err(UserError::WrongPassword);
        }

        Ok(user)
    }

    /// Returns the user with the new password.
    pub async fn change_password(
        &self,
        user_id: i64,
        old_password: &str,
        new_password: &str,
    ) -> Result<User, UserError>
    where
        R: Clone + 'static,
    {
        let mut user = self.repo.get_user_by_id(user_id).await?;

        if !argon2::verify_encoded(&user.password, old_password.as_bytes())
            .map_err(|e| UserError::Other(format!("{e}")))?
        {
            return Err(UserError::Other("Wrong old password".to_string()));
        }

        if new_password.len() < 8 {
            return Err(UserError::InsufficientPasswordLength);
        }

        let mut salt: [u8; 32] = [0; 32];
        rand::rng().fill_bytes(&mut salt);

        let hash = {
            let config = argon2::Config::default();
            argon2::hash_encoded(new_password.as_bytes(), &salt, &config)
                .map_err(|e| UserError::Other(format!("{e}")))?
        };

        // Another change that finished first made the old password wrong.
        // Replacing it again would end the session that change returned.
        let repo = self.repo.clone();
        let old_hash = std::mem::replace(&mut user.password, hash.clone());
        let updated = self
            .end_sessions_after(
                async move { repo.update_password(user_id, &old_hash, &hash).await },
            )
            .await?;
        if updated == 0 {
            return Err(UserError::Other("Wrong old password".to_string()));
        }

        Ok(user)
    }

    pub async fn update_profile(
        &self,
        user_id: i64,
        telegram_chat_id: Option<i64>,
        pushover_user_key: Option<String>,
        gotify_token: Option<String>,
    ) -> Result<(), UserError> {
        debug!("update_profile");

        let mut user = self.repo.get_user_by_id(user_id).await?;

        user.telegram_chat_id = telegram_chat_id;
        user.pushover_user_key = pushover_user_key;
        user.gotify_token = gotify_token;

        self.repo.update_user_setting(&user).await?;

        Ok(())
    }

    pub async fn fetch_all_users(&self) -> Result<Vec<User>, UserError> {
        Ok(self.repo.get_users().await?)
    }

    pub async fn fetch_user_by_id(&self, user_id: i64) -> Result<User, UserError> {
        Ok(self.repo.get_user_by_id(user_id).await?)
    }
}
