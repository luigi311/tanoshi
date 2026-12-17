use anyhow::ensure;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use crate::{Message, Notifier};

const PUSHOVER_ENDPOINT: &str = "https://api.pushover.net/1/messages.json";

#[derive(Deserialize)]
struct Response {
    status: i32,
    #[serde(default)]
    errors: Vec<String>,
}

#[derive(Clone)]
pub struct Pushover {
    client: reqwest::Client,
    token: String,
}

impl Pushover {
    pub fn new(token: String) -> Pushover {
        let client = reqwest::Client::new();
        Pushover { client, token }
    }
}

#[async_trait]
impl Notifier for Pushover {
    async fn send(&self, user_key: &str, message: &Message<'_>) -> Result<(), anyhow::Error> {
        let (url, url_title) = message.link.unwrap_or_default();
        let body = json!({
            "token": self.token,
            "user": user_key,
            "title": message.title.unwrap_or_default(),
            "message": message.body,
            "url": url,
            "url_title": url_title,
        });
        // It gives the status and the reason of a refusal in the body.
        let response: Response = self
            .client
            .post(PUSHOVER_ENDPOINT)
            .json(&body)
            .send()
            .await?
            .json()
            .await?;
        ensure!(
            response.status == 1,
            "Pushover refused the message: {}",
            response.errors.join(", ")
        );

        Ok(())
    }
}
