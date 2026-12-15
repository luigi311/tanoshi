use async_trait::async_trait;
use reqwest::redirect::Policy;
use serde_json::{Value, json};

use crate::Notifier;

#[derive(Clone)]
pub struct Gotify {
    client: reqwest::Client,
    base_url: String,
}

impl Gotify {
    pub fn new(base_url: String) -> Self {
        // reqwest would send the token's header on to any other server. A
        // redirect on the same host is usually one from http to https.
        let redirects = Policy::custom(|attempt| {
            if attempt.url().host_str() == attempt.previous()[0].host_str() {
                Policy::default().redirect(attempt)
            } else {
                attempt.error("redirected to another server")
            }
        });
        let client = reqwest::Client::builder()
            .redirect(redirects)
            .build()
            .expect("the HTTP client has no unusual settings");
        Self { client, base_url }
    }

    /// The token goes in a header, as errors show the address.
    async fn send(&self, token: &str, message: &Value) -> Result<(), anyhow::Error> {
        self.client
            .post(format!("{}/message", self.base_url))
            .header("X-Gotify-Key", token)
            .json(message)
            .send()
            .await?;

        Ok(())
    }
}

#[async_trait]
impl Notifier for Gotify {
    async fn send_notification(&self, token: &str, message: &str) -> Result<(), anyhow::Error> {
        self.send(token, &json!({ "message": message })).await
    }

    async fn send_notification_with_title(
        &self,
        token: &str,
        title: &str,
        message: &str,
    ) -> Result<(), anyhow::Error> {
        self.send(token, &json!({ "message": message, "title": title }))
            .await
    }

    async fn send_notification_with_title_and_url(
        &self,
        token: &str,
        title: &str,
        message: &str,
        url: &str,
        _: &str,
    ) -> Result<(), anyhow::Error> {
        self.send(
            token,
            &json!({
                "message": message,
                "title": title,
                "extras": {
                    "client::notification": {
                        "click": { "url": url }
                    }
                }
            }),
        )
        .await
    }
}
