use std::{sync::Arc, thread::available_parallelism};

use rand::Rng;
use thiserror::Error;
use tokio::{
    sync::{Semaphore, watch},
    task::spawn_blocking,
};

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
    /// How many passwords can be hashed at a time.
    hashing: Arc<Semaphore>,
}

impl<R> UserService<R>
where
    R: UserRepository,
{
    pub fn new(repo: R) -> Self {
        // Leaves processors for the other requests.
        let max_hashing = available_parallelism().map_or(1, |count| (count.get() / 2).max(1));
        Self {
            repo,
            changes: watch::Sender::new(()),
            hashing: Arc::new(Semaphore::new(max_hashing)),
        }
    }

    /// Hashing a password is slow on purpose, so it can't run where it would
    /// hold up other requests. It isn't started if the caller stops waiting.
    async fn hash<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> argon2::Result<T> + Send + 'static,
    ) -> Result<T, UserError> {
        let permit = self.hashing.clone().acquire_owned().await;
        let task = spawn_blocking(move || {
            let _permit = permit;
            work()
        });

        task.await
            .map_err(|e| UserError::Other(e.to_string()))?
            .map_err(|e| UserError::Other(e.to_string()))
    }

    async fn hash_password(&self, password: &str) -> Result<String, UserError> {
        let mut salt: [u8; 32] = [0; 32];
        rand::rng().fill_bytes(&mut salt);
        let password = password.to_string();
        self.hash(move || {
            argon2::hash_encoded(password.as_bytes(), &salt, &argon2::Config::default())
        })
        .await
    }

    async fn is_password(&self, user: &User, password: &str) -> Result<bool, UserError> {
        let (hash, password) = (user.password.clone(), password.to_string());
        self.hash(move || argon2::verify_encoded(&hash, password.as_bytes()))
            .await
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

        let hash = self.hash_password(password).await?;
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

        if !self.is_password(&user, password).await? {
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

        if !self.is_password(&user, old_password).await? {
            return Err(UserError::Other("Wrong old password".to_string()));
        }

        if new_password.len() < 8 {
            return Err(UserError::InsufficientPasswordLength);
        }

        let hash = self.hash_password(new_password).await?;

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

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use super::*;
    use crate::infrastructure::{
        database::establish_connection, domain::repositories::user::UserRepositoryImpl,
    };

    #[tokio::test]
    async fn only_some_passwords_are_hashed_at_once() {
        let dir = std::env::temp_dir().join(format!("tanoshi-user-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        let mut users = UserService::new(UserRepositoryImpl::new(pool.clone()));
        users.hashing = Arc::new(Semaphore::new(2));

        let (started, running, most) =
            <(Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicUsize>)>::default();
        let hash = || {
            let (started, running, most) = (started.clone(), running.clone(), most.clone());
            users.hash(move || {
                started.fetch_add(1, Ordering::SeqCst);
                let count = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(count, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(50));
                running.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            })
        };
        for result in futures::future::join_all((0..6).map(|_| hash())).await {
            result.unwrap();
        }
        assert_eq!(most.load(Ordering::SeqCst), 2);

        // One that nobody waits for any more doesn't start.
        started.store(0, Ordering::SeqCst);
        let others = users.hashing.acquire_many(2).await.unwrap();
        let abandoned = tokio::time::timeout(Duration::from_millis(10), hash()).await;
        assert!(abandoned.is_err());
        drop(others);
        hash().await.unwrap();
        assert_eq!(started.load(Ordering::SeqCst), 1);

        pool.close().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
