use async_trait::async_trait;
use thiserror::Error;

use crate::domain::entities::user::User;

#[derive(Debug, Error)]
pub enum UserRepositoryError {
    #[error("query return nothing")]
    NotFound,
    #[error("only an admin can add users")]
    AdminRequired,
    #[error("the last admin can't be deleted")]
    LastAdmin,
    #[error("database return error: {0}")]
    DbError(#[from] sqlx::Error),
    #[error("other error: {0}")]
    Other(#[from] anyhow::Error),
}

#[async_trait]
pub trait UserRepository: Send + Sync {
    /// Anyone may add the first user, who always becomes an admin. Later ones
    /// have to be added `by_admin`.
    async fn insert_user(&self, user: User, by_admin: bool) -> Result<i64, UserRepositoryError>;

    /// Does nothing if the password is no longer `old`. Both are hashes.
    async fn update_password(
        &self,
        id: i64,
        old: &str,
        new: &str,
    ) -> Result<u64, UserRepositoryError>;

    async fn get_users(&self) -> Result<Vec<User>, UserRepositoryError>;

    async fn get_users_count(&self) -> Result<i64, UserRepositoryError>;

    async fn get_admins(&self) -> Result<Vec<User>, UserRepositoryError>;

    async fn get_user_by_id(&self, id: i64) -> Result<User, UserRepositoryError>;

    async fn get_user_by_username(&self, username: String) -> Result<User, UserRepositoryError>;

    async fn update_user_setting(&self, user: &User) -> Result<u64, UserRepositoryError>;

    /// Refuses to delete the last admin.
    async fn delete_user(&self, id: i64) -> Result<(), UserRepositoryError>;
}
