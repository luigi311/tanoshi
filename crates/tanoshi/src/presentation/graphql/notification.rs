use super::guard::UserGuard;
use crate::infrastructure::{
    domain::repositories::user::UserRepositoryImpl, notification::Notification,
};
use async_graphql::{Context, Object, Result};

#[derive(Default)]
pub struct NotificationRoot;

#[Object(guard = "UserGuard")]
impl NotificationRoot {
    async fn test_telegram(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "telegram chat id")] chat_id: i64,
    ) -> Result<bool> {
        ctx.data::<Notification<UserRepositoryImpl>>()?
            .send_message_to_telegram(chat_id, "Test Notification")
            .await?;

        Ok(true)
    }

    async fn test_pushover(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "pushover user key", secret)] user_key: String,
    ) -> Result<bool> {
        ctx.data::<Notification<UserRepositoryImpl>>()?
            .send_message_to_pushover(&user_key, None, "Test Notification")
            .await?;

        Ok(true)
    }

    async fn test_gotify(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "gotify app token", secret)] token: String,
    ) -> Result<bool> {
        ctx.data::<Notification<UserRepositoryImpl>>()?
            .send_message_to_gotify(&token, None, "Test Notification")
            .await?;

        Ok(true)
    }
}
