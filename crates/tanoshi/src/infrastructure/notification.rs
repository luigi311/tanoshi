use std::{fmt::Display, sync::Arc, time::Duration};

use anyhow::anyhow;
use futures::{StreamExt, future, stream};
use tanoshi_notifier::{Message, Notifier};

use crate::domain::{entities::user::User, repositories::user::UserRepository};

/// How long a channel can take to accept a message.
const TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(10)
};
/// How many users of a channel are sent the same message at a time.
const MAX_SENDS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Channel {
    Pushover,
    Telegram,
    Gotify,
}

impl Display for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl Channel {
    /// Where the user gets messages, if they use this channel.
    fn key(self, user: &User) -> Option<String> {
        match self {
            Channel::Pushover => user.pushover_user_key.clone(),
            Channel::Telegram => user.telegram_chat_id.map(|id| id.to_string()),
            Channel::Gotify => user.gotify_token.clone(),
        }
    }
}

#[derive(Clone)]
pub struct Notification<R>
where
    R: UserRepository,
{
    user_repo: R,
    base_url: Option<String>,
    channels: Vec<(Channel, Arc<dyn Notifier>)>,
}

impl<R> Notification<R>
where
    R: UserRepository,
{
    /// Messages link to the base URL, if there is one.
    pub fn new(user_repo: R, base_url: Option<String>) -> Self {
        Self {
            user_repo,
            base_url,
            channels: vec![],
        }
    }

    pub fn add_channel(&mut self, channel: Channel, notifier: impl Notifier + 'static) {
        self.channels.push((channel, Arc::new(notifier)));
    }

    /// An error if the channel didn't accept the message in time.
    pub async fn send(
        &self,
        channel: Channel,
        key: &str,
        message: &Message<'_>,
    ) -> Result<(), anyhow::Error> {
        let (_, notifier) = self
            .channels
            .iter()
            .find(|(name, _)| *name == channel)
            .ok_or_else(|| anyhow!("{channel} isn't set up on this server"))?;

        tokio::time::timeout(TIMEOUT, notifier.send(key, message))
            .await
            .map_err(|_| anyhow!("{channel} didn't answer within {TIMEOUT:?}"))?
    }

    /// One channel that fails or is slow doesn't hold up the others.
    async fn send_to_users(&self, users: &[User], message: &Message<'_>) {
        let channels = self.channels.iter().map(|&(channel, _)| {
            let keys = users
                .iter()
                .filter_map(|user| Some((user.id, channel.key(user)?)))
                .collect();
            self.send_to_channel(channel, keys, message)
        });
        future::join_all(channels).await;
    }

    async fn send_to_channel(
        &self,
        channel: Channel,
        keys: Vec<(i64, String)>,
        message: &Message<'_>,
    ) {
        stream::iter(keys)
            .for_each_concurrent(MAX_SENDS, |(user_id, key)| async move {
                if let Err(error) = self.send(channel, &key, message).await {
                    error!("failed to notify user {user_id} with {channel}: {error}");
                }
            })
            .await;
    }

    pub async fn send_to_admins(&self, body: &str) -> Result<(), anyhow::Error> {
        let admins = self.user_repo.get_admins().await?;
        let message = Message {
            body,
            ..Default::default()
        };
        self.send_to_users(&admins, &message).await;

        Ok(())
    }

    pub async fn send_chapter_notification(
        &self,
        users: &[User],
        manga_title: &str,
        chapter_title: &str,
        chapter_id: i64,
    ) {
        let link = self
            .base_url
            .as_ref()
            .map(|base_url| format!("{base_url}/chapter/{chapter_id}"));
        let message = Message {
            title: Some(manga_title),
            body: chapter_title,
            link: link.as_deref().map(|url| (url, "Read")),
        };
        self.send_to_users(users, &message).await;
    }
}
