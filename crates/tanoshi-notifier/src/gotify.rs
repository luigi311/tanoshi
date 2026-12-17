use anyhow::ensure;
use async_trait::async_trait;
use reqwest::redirect::Policy;
use serde_json::{Value, json};

use crate::{Message, Notifier};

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
}

#[async_trait]
impl Notifier for Gotify {
    async fn send(&self, token: &str, message: &Message<'_>) -> Result<(), anyhow::Error> {
        let mut body = json!({ "message": message.body });
        if let Some(title) = message.title {
            body["title"] = json!(title);
        }
        if let Some((url, _)) = message.link {
            body["extras"] = json!({ "client::notification": { "click": { "url": url } } });
        }

        // The token goes in a header, as errors show the address.
        let response = self
            .client
            .post(format!("{}/message", self.base_url))
            .header("X-Gotify-Key", token)
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        ensure!(status.is_success(), "Gotify refused the message: {status}");
        // Another server can answer with any page.
        let saved = response.json::<Value>().await.unwrap_or_default();
        ensure!(saved["id"].is_number(), "this isn't a Gotify server");

        Ok(())
    }
}
