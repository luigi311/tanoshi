use anyhow::Result;
use async_trait::async_trait;
use teloxide::{
    ApiError, RequestError, adaptors::DefaultParseMode, backoff::exponential_backoff_strategy,
    error_handlers::LoggingErrorHandler, prelude::*, update_listeners::polling_default,
    utils::command::BotCommands,
};

use crate::Notifier;

#[derive(Clone)]
pub struct Telegram(DefaultParseMode<Bot>);

impl Telegram {
    pub fn new(token: String) -> Self {
        let bot = teloxide::Bot::new(token).parse_mode(teloxide::types::ParseMode::Html);
        Self(bot)
    }

    pub async fn send_message(&self, chat_id: i64, text: &str) -> Result<()> {
        self.0.send_message(ChatId(chat_id), text).await?;

        Ok(())
    }
}

#[async_trait]
impl Notifier for Telegram {
    async fn send_notification(&self, user_key: &str, message: &str) -> Result<(), anyhow::Error> {
        let chat_id = user_key.parse()?;

        self.send_message(chat_id, message).await?;

        Ok(())
    }

    async fn send_notification_with_title(
        &self,
        user_key: &str,
        title: &str,
        message: &str,
    ) -> Result<(), anyhow::Error> {
        let message = format!("<b>{title}</b>\n{message}");

        let chat_id = user_key.parse()?;

        self.send_message(chat_id, &message).await?;

        Ok(())
    }

    async fn send_notification_with_title_and_url(
        &self,
        user_key: &str,
        title: &str,
        message: &str,
        url: &str,
        url_title: &str,
    ) -> Result<(), anyhow::Error> {
        let message = format!("<b>{title}</b>\n{message}\n<a href=\"{url}\">{url_title}</a>");

        let chat_id = user_key.parse()?;

        self.send_message(chat_id, &message).await?;

        Ok(())
    }
}

#[derive(BotCommands, Clone)]
#[command(
    rename_rule = "lowercase",
    description = "These commands are supported:"
)]
enum TelegramCommand {
    #[command(description = "display this text.")]
    Help,
    #[command(description = "notify me when there is an update")]
    NotifyMe,
}

async fn answer(
    bot: DefaultParseMode<Bot>,
    message: Message,
    command: TelegramCommand,
) -> ResponseResult<()> {
    match command {
        TelegramCommand::Help => {
            bot.send_message(message.chat.id, TelegramCommand::descriptions().to_string())
                .await?
        }
        TelegramCommand::NotifyMe => {
            bot.send_message(
                message.chat.id,
                format!(
                    "Put the following chat id on tanoshi profile settings: {}",
                    message.chat.id
                ),
            )
            .await?
        }
    };

    Ok(())
}

/// Answers commands. Keeps trying to reach Telegram, and only returns if it
/// refuses the token.
pub async fn run(bot: Telegram) {
    info!("start telegram bot");
    let mut failures = 0;
    while let Err(error) = answer_commands(&bot.0).await {
        if matches!(error, RequestError::Api(ApiError::InvalidToken)) {
            error!("telegram bot stopped, check its token: {error}");
            return;
        }
        let delay = exponential_backoff_strategy(failures);
        failures += 1;
        warn!(
            "can't start the telegram bot, trying again in {}s: {error}",
            delay.as_secs()
        );
        tokio::time::sleep(delay).await;
    }
}

/// `TelegramCommand::repl` would panic if Telegram can't be reached.
async fn answer_commands(bot: &DefaultParseMode<Bot>) -> Result<(), RequestError> {
    let commands = Update::filter_message()
        .filter_command::<TelegramCommand>()
        .endpoint(answer);
    Dispatcher::builder(bot.clone(), commands)
        .default_handler(|_| async {})
        .build()
        .try_dispatch_with_listener(
            polling_default(bot.clone()).await,
            LoggingErrorHandler::with_custom_text("An error from the update listener"),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::State, http::Uri};
    use serde_json::{Value, json};
    use std::{
        sync::Arc,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    use teloxide::types::ParseMode;
    use tokio::{net::TcpListener, sync::mpsc, time::timeout};

    const TIMEOUT: Duration = Duration::from_secs(20);

    /// Runs a bot against a Telegram that answers with `respond`, which gets the
    /// method and the request.
    async fn start<F>(respond: F) -> tokio::task::JoinHandle<()>
    where
        F: Fn(&str, Value) -> Value + Send + Sync + 'static,
    {
        type Respond = Arc<dyn Fn(&str, Value) -> Value + Send + Sync>;
        let handler = |State(respond): State<Respond>, uri: Uri, body: String| async move {
            let method = uri.path().rsplit('/').next().unwrap().to_lowercase();
            Json(respond(
                &method,
                serde_json::from_str(&body).unwrap_or_default(),
            ))
        };
        let router = Router::new()
            .fallback(handler)
            .with_state(Arc::new(respond) as Respond);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let bot = Bot::new("1:token").set_api_url(url.parse().unwrap());
        tokio::spawn(run(Telegram(bot.parse_mode(ParseMode::Html))))
    }

    #[tokio::test]
    async fn the_bot_starts_once_telegram_can_be_reached() {
        let (sender, mut answers) = mpsc::unbounded_channel();
        let attempts = AtomicUsize::new(0);
        let bot = start(move |method, request| match method {
            // Not an answer Telegram would give, like that of a hotel's network.
            "getme" if attempts.fetch_add(1, Ordering::Relaxed) == 0 => json!("Sign in"),
            "getme" => json!({ "ok": true, "result": {
                "id": 1, "is_bot": true, "first_name": "Bot", "username": "bot",
                "can_join_groups": true, "can_read_all_group_messages": false,
                "supports_inline_queries": false, "can_connect_to_business": false,
                "has_main_web_app": false,
            } }),
            "getupdates" if request["offset"] == 0 => json!({ "ok": true, "result": [{
                "update_id": 7,
                "message": {
                    "message_id": 1, "date": 0, "text": "/notifyme",
                    "chat": { "id": 42, "type": "private", "first_name": "Reader" },
                    "from": { "id": 42, "is_bot": false, "first_name": "Reader" },
                    "entities": [{ "type": "bot_command", "offset": 0, "length": 9 }],
                },
            }] }),
            "getupdates" => {
                std::thread::sleep(Duration::from_millis(50));
                json!({ "ok": true, "result": [] })
            }
            "sendmessage" => {
                sender.send(request).unwrap();
                json!({ "ok": false, "error_code": 400, "description": "Not needed" })
            }
            _ => json!({ "ok": false, "error_code": 400, "description": "Not needed" }),
        })
        .await;

        let answer = timeout(TIMEOUT, answers.recv()).await.unwrap().unwrap();
        assert_eq!(answer["chat_id"], 42);
        assert!(answer["text"].as_str().unwrap().ends_with("settings: 42"));
        assert!(!bot.is_finished());
    }

    #[tokio::test]
    async fn the_bot_stops_if_its_token_is_refused() {
        let bot =
            start(|_, _| json!({ "ok": false, "error_code": 401, "description": "Unauthorized" }));
        timeout(TIMEOUT, bot.await).await.unwrap().unwrap();
    }
}
