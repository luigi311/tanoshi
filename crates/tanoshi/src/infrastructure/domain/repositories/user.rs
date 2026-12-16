use crate::{
    domain::{
        entities::user::User,
        repositories::user::{UserRepository, UserRepositoryError},
    },
    infrastructure::database::Pool,
};
use async_trait::async_trait;
use sqlx::Row;
use tokio_stream::StreamExt;

#[derive(Clone)]
pub struct UserRepositoryImpl {
    pool: Pool,
}

impl UserRepositoryImpl {
    pub fn new<P: Into<Pool>>(pool: P) -> Self {
        Self { pool: pool.into() }
    }
}

#[async_trait]
impl UserRepository for UserRepositoryImpl {
    async fn insert_user(&self, user: User, by_admin: bool) -> Result<i64, UserRepositoryError> {
        // One statement, so that two requests can't both add the first user.
        let result = sqlx::query(
            r#"INSERT INTO user(username, password, is_admin)
            SELECT ?, ?, ? OR NOT EXISTS (SELECT 1 FROM user)
            WHERE ? OR NOT EXISTS (SELECT 1 FROM user)"#,
        )
        .bind(&user.username)
        .bind(&user.password)
        .bind(user.is_admin)
        .bind(by_admin)
        .execute(self.pool.write())
        .await?;

        if result.rows_affected() == 0 {
            return Err(UserRepositoryError::AdminRequired);
        }
        Ok(result.last_insert_rowid())
    }

    async fn update_password(
        &self,
        id: i64,
        old: &str,
        new: &str,
    ) -> Result<u64, UserRepositoryError> {
        let row_id = sqlx::query(r#"UPDATE user SET password = ? WHERE id = ? AND password = ?"#)
            .bind(new)
            .bind(id)
            .bind(old)
            .execute(self.pool.write())
            .await?
            .rows_affected();

        Ok(row_id)
    }

    async fn get_users(&self) -> Result<Vec<User>, UserRepositoryError> {
        let users = sqlx::query(r#"SELECT * FROM user"#)
            .fetch_all(self.pool.read())
            .await?
            .into_iter()
            .map(|row| User {
                id: row.get(0),
                account_id: row.get("account_id"),
                username: row.get(1),
                password: row.get(2),
                is_admin: row.get(3),
                created_at: row.get(4),
                updated_at: row.get(5),
                telegram_chat_id: row.get(6),
                pushover_user_key: row.get(7),
                gotify_token: row.get(8),
            })
            .collect();

        Ok(users)
    }

    async fn get_users_count(&self) -> Result<i64, UserRepositoryError> {
        let row = sqlx::query(r#"SELECT COUNT(1) FROM user"#)
            .fetch_one(self.pool.read())
            .await?;

        Ok(row.get(0))
    }

    async fn get_admins(&self) -> Result<Vec<User>, UserRepositoryError> {
        let mut stream =
            sqlx::query(r#"SELECT * FROM user WHERE is_admin = true"#).fetch(self.pool.read());

        let mut users = vec![];
        while let Some(row) = stream.try_next().await? {
            users.push(User {
                id: row.get(0),
                account_id: row.get("account_id"),
                username: row.get(1),
                password: row.get(2),
                is_admin: row.get(3),
                created_at: row.get(4),
                updated_at: row.get(5),
                telegram_chat_id: row.get(6),
                pushover_user_key: row.get(7),
                gotify_token: row.get(8),
            });
        }
        Ok(users)
    }

    async fn get_user_by_id(&self, id: i64) -> Result<User, UserRepositoryError> {
        let row = sqlx::query(r#"SELECT * FROM user WHERE id = ?"#)
            .bind(id)
            .fetch_optional(self.pool.read())
            .await?
            .ok_or(UserRepositoryError::NotFound)?;

        Ok(User {
            id: row.get(0),
            account_id: row.get("account_id"),
            username: row.get(1),
            password: row.get(2),
            is_admin: row.get(3),
            created_at: row.get(4),
            updated_at: row.get(5),
            telegram_chat_id: row.get(6),
            pushover_user_key: row.get(7),
            gotify_token: row.get(8),
        })
    }

    async fn get_user_by_username(&self, username: String) -> Result<User, UserRepositoryError> {
        let row = sqlx::query(r#"SELECT * FROM user WHERE username = ?"#)
            .bind(&username)
            .fetch_one(self.pool.read())
            .await?;

        Ok(User {
            id: row.get(0),
            account_id: row.get("account_id"),
            username: row.get(1),
            password: row.get(2),
            is_admin: row.get(3),
            created_at: row.get(4),
            updated_at: row.get(5),
            telegram_chat_id: row.get(6),
            pushover_user_key: row.get(7),
            gotify_token: row.get(8),
        })
    }

    async fn update_user_setting(&self, user: &User) -> Result<u64, UserRepositoryError> {
        let rows_affected = sqlx::query(
            r#"UPDATE user
            SET telegram_chat_id = ?,
                pushover_user_key = ?,
                gotify_token = ?
            WHERE id = ?"#,
        )
        .bind(user.telegram_chat_id)
        .bind(&user.pushover_user_key)
        .bind(&user.gotify_token)
        .bind(user.id)
        .execute(self.pool.write())
        .await?
        .rows_affected();

        Ok(rows_affected)
    }

    async fn delete_user(&self, id: i64) -> Result<(), UserRepositoryError> {
        // One statement, so that two requests can't delete the last two admins.
        let deleted = sqlx::query(
            r#"DELETE FROM user
            WHERE id = ?1
            AND (NOT is_admin OR EXISTS (SELECT 1 FROM user WHERE is_admin AND id <> ?1))"#,
        )
        .bind(id)
        .execute(self.pool.write())
        .await?
        .rows_affected();
        if deleted > 0 {
            return Ok(());
        }

        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM user WHERE id = ?)")
            .bind(id)
            .fetch_one(self.pool.write())
            .await?;
        Err(if exists {
            UserRepositoryError::LastAdmin
        } else {
            UserRepositoryError::NotFound
        })
    }
}
