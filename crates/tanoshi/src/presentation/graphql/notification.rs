use super::guard::UserGuard;
use crate::infrastructure::{
    domain::repositories::user::UserRepositoryImpl,
    notification::{Channel, Notification},
};
use async_graphql::{Context, Object, Result};
use tanoshi_notifier::Message;

async fn send_test(ctx: &Context<'_>, channel: Channel, key: &str) -> Result<bool> {
    let message = Message {
        body: "Test Notification",
        ..Default::default()
    };
    ctx.data::<Notification<UserRepositoryImpl>>()?
        .send(channel, key, &message)
        .await?;

    Ok(true)
}

#[derive(Default)]
pub struct NotificationRoot;

#[Object(guard = "UserGuard")]
impl NotificationRoot {
    async fn test_telegram(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "telegram chat id")] chat_id: i64,
    ) -> Result<bool> {
        send_test(ctx, Channel::Telegram, &chat_id.to_string()).await
    }

    async fn test_pushover(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "pushover user key", secret)] user_key: String,
    ) -> Result<bool> {
        send_test(ctx, Channel::Pushover, &user_key).await
    }

    async fn test_gotify(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "gotify app token", secret)] token: String,
    ) -> Result<bool> {
        send_test(ctx, Channel::Gotify, &token).await
    }
}
