#[macro_use]
extern crate log;

pub mod gotify;
pub mod pushover;
pub mod telegram;

use async_trait::async_trait;

#[derive(Debug, Default)]
pub struct Message<'a> {
    pub title: Option<&'a str>,
    pub body: &'a str,
    /// An address and its name.
    pub link: Option<(&'a str, &'a str)>,
}

#[async_trait]
pub trait Notifier: Send + Sync {
    /// An error if the message wasn't accepted.
    async fn send(&self, user_key: &str, message: &Message<'_>) -> Result<(), anyhow::Error>;
}
