//! Logs and errors never show a secret, as people share them to get help.

use std::{
    fs::{self, File},
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    http::{HeaderMap, Uri},
    response::Redirect,
    routing::post,
};
use serde_json::{Value, json};
use tanoshi_notifier::{Message, Notifier, gotify::Gotify};
use tokio::{net::TcpStream, sync::mpsc, time::sleep};

const TIMEOUT: Duration = Duration::from_secs(30);

struct Server {
    dir: PathBuf,
    process: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    /// Every secret has "marker" in it. Requests to other servers fail, as they
    /// go to a proxy that doesn't exist.
    fn start(settings: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tanoshi-logs-{:016x}", rand::random::<u64>()));
        for name in ["plugins", "manga", "downloads", "cache"] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // As JSON, which is also YAML, for the backslashes in Windows paths.
        let path = |name: &str| json!(dir.join(name));
        fs::write(
            dir.join("config.yml"),
            format!(
                "port: {port}\n\
                 secret: \"marker-for-the-secret\"\n\
                 database_path: {}\n\
                 plugin_path: {}\n\
                 local_path: {}\n\
                 download_path: {}\n\
                 cache_path: {}\n\
                 {settings}",
                path("tanoshi.db"),
                path("plugins"),
                path("manga"),
                path("downloads"),
                path("cache"),
            ),
        )
        .unwrap();
        let process = Command::new(env!("CARGO_BIN_EXE_tanoshi"))
            .arg("--config")
            .arg(dir.join("config.yml"))
            .env("TANOSHI_HOME", &dir)
            .env("RUST_LOG", "debug")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .stdin(Stdio::null())
            .stdout(File::create(dir.join("stdout")).unwrap())
            .stderr(File::create(dir.join("stderr")).unwrap())
            .spawn()
            .unwrap();
        Self { dir, process, port }
    }

    fn log(&self) -> String {
        ["stdout", "stderr"]
            .map(|name| fs::read_to_string(self.dir.join(name)).unwrap())
            .concat()
    }

    /// Without the queries, which are long and don't have their values.
    fn short_log(&self) -> String {
        let log = self.log();
        let lines = log.lines().filter(|line| !line.contains("sqlx::query"));
        lines.collect::<Vec<_>>().join("\n")
    }

    async fn wait_for_log(&self, text: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while !self.log().contains(text) {
            assert!(
                Instant::now() < deadline,
                "no {text:?} in {}",
                self.short_log()
            );
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// The log says that the server is listening just before it is.
    async fn wait_until_reachable(&self) {
        let deadline = Instant::now() + TIMEOUT;
        while let Err(error) = TcpStream::connect(("127.0.0.1", self.port)).await {
            assert!(Instant::now() < deadline, "{error}: {}", self.short_log());
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// Returns the state of the sign in.
    async fn start_sign_in(&self, token: &str, tracker: &str) -> String {
        let operation = format!("{tracker}LoginStart");
        let query = format!("{{ {operation} {{ authorizeUrl }} }}");
        let response = self.call(token, &query, json!({})).await;
        let url = response["data"][operation]["authorizeUrl"]
            .as_str()
            .unwrap();
        let state = url.split("&state=").nth(1).unwrap();
        state.split('&').next().unwrap().to_string()
    }

    async fn call(&self, token: &str, query: &str, variables: Value) -> Value {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{}/graphql", self.port))
            .bearer_auth(token)
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn secrets_are_not_logged() {
    let server = Server::start(
        "base_url: http://tanoshi.invalid\n\
         pushover:\n  application_key: marker-pushover-app\n\
         gotify:\n  base_url: http://gotify.invalid\n\
         myanimelist:\n  client_id: \"1\"\n  client_secret: marker-mal\n\
         anilist:\n  client_id: \"2\"\n  client_secret: marker-anilist\n",
    );
    server.wait_for_log("server listening").await;
    server.wait_until_reachable().await;

    let register =
        r#"mutation { register(login: { username: "admin", password: "marker-password" }) }"#;
    server.call("", register, json!({})).await;
    let login = server
        .call(
            "",
            "query($password: String!) { login(login: { username: \"admin\", password: $password }) }",
            json!({ "password": "marker-password" }),
        )
        .await;
    let token = login["data"]["login"].as_str().expect("signed in");

    let mal_state = server.start_sign_in(token, "myanimelist").await;
    let anilist_state = server.start_sign_in(token, "anilist").await;

    // The operation, whether it gets an error and its variables.
    let calls = [
        (
            "mutation($input: ProfileInput!) { updateProfile(input: $input) }",
            false,
            json!({ "input": {
                "telegramChatId": 1,
                "pushoverUserKey": "marker-user-key",
                "gotifyToken": "marker-gotify",
            } }),
        ),
        ("{ testGotify(token: \"marker-gotify\") }", true, json!({})),
        (
            "query($key: String!) { testPushover(userKey: $key) }",
            true,
            json!({ "key": "marker-user-key" }),
        ),
        (
            &format!("{{ myanimelistLoginEnd(code: \"marker-code\", state: \"{mal_state}\") }}"),
            true,
            json!({}),
        ),
        (
            &format!("{{ anilistLoginEnd(code: \"marker-code\", state: \"{anilist_state}\") }}"),
            true,
            json!({}),
        ),
        (
            "mutation($preferences: InputList!) { \
             setPreferences(sourceId: 5, preferences: $preferences) }",
            true,
            json!({ "preferences": [
                { "Text": { "name": "Password", "state": "marker-preference" } },
            ] }),
        ),
    ];
    for (query, fails, variables) in calls {
        let response = server.call(token, query, variables).await;
        let errors = response["errors"].to_string();
        assert_eq!(errors != "null", fails, "{query}: {errors}");
        assert!(!errors.contains("marker"), "{errors}");
        // It must have come further than checking the arguments.
        assert!(!errors.contains("Invalid value"), "{errors}");
    }

    let log = server.log();
    for text in [
        "integrations=[\"pushover\", \"gotify\", \"myanimelist\", \"anilist\"]",
        "http://gotify.invalid/message",
        "pushoverUserKey: \"<secret>\"",
        "preferences: \"<secret>\"",
        "myanimelistLoginEnd(code: \"<secret>\", state: \"<secret>\")",
        "anilistLoginEnd(code: \"<secret>\", state: \"<secret>\")",
        "path=myanimelistLoginEnd message=repository error: other error: Request failed",
        "path=anilistLoginEnd message=repository error: other error: Request failed",
        "path=setPreferences message=no such source",
    ] {
        assert!(log.contains(text), "no {text:?} in {}", server.short_log());
    }
    for secret in ["marker", token, &mal_state, &anilist_state] {
        for line in log.lines() {
            assert!(!line.contains(secret), "{line}");
        }
    }
}

#[tokio::test]
async fn the_telegram_token_is_not_logged() {
    let token = format!("123456789:{}", "marker-".repeat(5));
    let server = Server::start(&format!("telegram:\n  name: bot\n  token: \"{token}\"\n"));
    server.wait_for_log("trying again in 1s").await;
    server.wait_until_reachable().await;
    // The server works without Telegram.
    let query = "{ serverStatus { version } }";
    let status = server.call("", query, json!({})).await;
    assert_eq!(status["errors"], Value::Null);

    let log = server.log();
    assert!(log.contains("integrations=[\"telegram\"]"));
    assert!(!log.contains("marker"), "{}", server.short_log());
}

#[tokio::test]
async fn gotify_only_sends_the_token_to_its_own_host() {
    let (sender, mut requests) = mpsc::unbounded_channel();
    let target = Router::new().fallback(move |headers: HeaderMap, body: String| async move {
        let token = headers["X-Gotify-Key"].to_str().unwrap().to_string();
        sender.send((token, body)).unwrap();
        Json(json!({ "id": 1 }))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, target).await.unwrap() });

    for (host, allowed) in [("localhost", false), ("127.0.0.1", true)] {
        let location = format!("http://{host}:{port}/message");
        let redirect = Router::new().fallback(async move || Redirect::permanent(&location));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gotify = Gotify::new(format!("http://{}", listener.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(listener, redirect).await.unwrap() });
        let message = Message {
            body: "Text",
            ..Default::default()
        };
        let sent = gotify.send("token", &message).await;
        assert_eq!(sent.is_ok(), allowed, "{host}: {sent:?}");
    }
    let expected = (
        "token".to_string(),
        json!({ "message": "Text" }).to_string(),
    );
    assert_eq!(requests.try_recv().unwrap(), expected);
    assert!(requests.try_recv().is_err());
}

#[tokio::test]
async fn gotify_gets_the_token_outside_the_address() {
    let (sender, mut requests) = mpsc::unbounded_channel();
    let handler = move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| async move {
        let token = headers["X-Gotify-Key"].to_str().unwrap().to_string();
        sender.send((uri.to_string(), token, body)).unwrap();
        Json(json!({ "id": 1 }))
    };
    let router = Router::new().route("/message", post(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gotify = Gotify::new(format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let (title, link) = (Some("Title"), Some(("http://link", "Read")));
    for (title, link) in [(None, None), (title, None), (title, link)] {
        let body = "Text";
        let message = Message { title, body, link };
        gotify.send("token", &message).await.unwrap();
    }

    let click = json!({ "client::notification": { "click": { "url": "http://link" } } });
    for body in [
        json!({ "message": "Text" }),
        json!({ "message": "Text", "title": "Title" }),
        json!({ "message": "Text", "title": "Title", "extras": click }),
    ] {
        let expected = ("/message".to_string(), "token".to_string(), body);
        assert_eq!(requests.recv().await.unwrap(), expected);
    }
}
