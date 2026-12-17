//! A sign in ends when it expires, the password changes or the account goes.

use std::{fs, path::PathBuf, time::Duration};

use axum::{
    Router,
    extract::Extension,
    routing::{get, post},
};
use futures::{SinkExt, StreamExt};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation};
use serde_json::{Value, json};
use tanoshi::{
    domain::services::user::UserService,
    infrastructure::{
        config::Config,
        database::{Pool, establish_connection},
        domain::repositories::user::UserRepositoryImpl,
    },
    presentation::graphql::{graphql_handler, graphql_ws_handler, schema::SchemaBuilder},
};
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

const SECRET: &str = "sessions-test-key";
const SESSION_ENDED: u16 = 4401;

struct Server {
    dir: PathBuf,
    pool: Pool,
    address: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    /// Has the admin `admin` and the user `reader`.
    async fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-sessions-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        let users = UserService::new(UserRepositoryImpl::new(pool.clone()));
        for (name, is_admin) in [("admin", true), ("reader", false)] {
            users
                .create_user(name, "password", is_admin, true)
                .await
                .unwrap();
        }
        let mut config = Config::default();
        config.secret = SECRET.into();
        let schema = SchemaBuilder::new()
            .data(config.clone())
            .data(users.clone())
            .build();
        let router = Router::new()
            .route("/graphql", post(graphql_handler))
            .route("/ws", get(graphql_ws_handler))
            .layer(Extension(config))
            .layer(Extension(users))
            .layer(Extension(schema));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { dir, pool, address }
    }

    async fn call(&self, token: &str, query: &str) -> Result<Value, String> {
        let body = reqwest::Client::new()
            .post(format!("http://{}/graphql", self.address))
            .bearer_auth(token)
            .json(&json!({ "query": query }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        match body["errors"][0]["message"].as_str() {
            Some(error) => Err(error.to_string()),
            None => Ok(body["data"].clone()),
        }
    }

    async fn login(&self, name: &str, password: &str) -> Result<String, String> {
        let query =
            format!(r#"{{ login(login: {{ username: "{name}", password: "{password}" }}) }}"#);
        let data = self.call("", &query).await?;
        Ok(data["login"].as_str().unwrap().to_string())
    }

    /// `(signed in, is admin)`
    async fn status(&self, token: &str) -> (bool, bool) {
        let data = self
            .call(token, "{ serverStatus { loggedin isAdmin } }")
            .await
            .unwrap();
        let status = &data["serverStatus"];
        (
            status["loggedin"].as_bool().unwrap(),
            status["isAdmin"].as_bool().unwrap(),
        )
    }

    async fn connect(&self, token: &str) -> Connection {
        let mut request = format!("ws://{}/ws", self.address)
            .into_client_request()
            .unwrap();
        let protocol = "graphql-transport-ws".parse().unwrap();
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", protocol);
        let mut connection = Connection(connect_async(request).await.unwrap().0);
        connection
            .send(json!({ "type": "connection_init", "payload": { "token": token } }))
            .await;
        assert_eq!(connection.receive().await["type"], "connection_ack");
        connection
    }
}

struct Connection(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Connection {
    async fn send(&mut self, message: Value) {
        self.0
            .send(Message::text(message.to_string()))
            .await
            .unwrap();
    }

    async fn next(&mut self) -> Message {
        timeout(Duration::from_secs(5), self.0.next())
            .await
            .expect("no message")
            .unwrap()
            .unwrap()
    }

    async fn receive(&mut self) -> Value {
        serde_json::from_str(self.next().await.to_text().unwrap()).unwrap()
    }

    /// The account that the connection acts as, or the error.
    async fn me(&mut self) -> Value {
        self.send(json!({
            "id": "1", "type": "subscribe", "payload": { "query": "{ me { username } }" }
        }))
        .await;
        let response = self.receive().await;
        assert_eq!(self.receive().await["type"], "complete");
        let payload = &response["payload"];
        match payload["errors"][0]["message"].as_str() {
            Some(error) => error.into(),
            None => payload["data"]["me"]["username"].clone(),
        }
    }

    async fn assert_ended(&mut self) {
        match self.next().await {
            Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), SESSION_ENDED),
            other => panic!("still open: {other:?}"),
        }
    }
}

fn account_id(token: &str) -> i64 {
    let key = DecodingKey::from_secret(SECRET.as_bytes());
    jsonwebtoken::decode::<Value>(token, &key, &Validation::default())
        .unwrap()
        .claims["account_id"]
        .as_i64()
        .unwrap()
}

const ME: &str = "{ me { username } }";
const SIGNED_OUT: &str = "token not exists, please login";

#[tokio::test]
async fn changing_the_password_ends_other_sessions() {
    let server = Server::new().await;
    let here = server.login("reader", "password").await.unwrap();
    let elsewhere = server.login("reader", "password").await.unwrap();
    let admin = server.login("admin", "password").await.unwrap();
    let mut connection = server.connect(&elsewhere).await;
    let mut admin_connection = server.connect(&admin).await;
    assert_eq!(connection.me().await, "reader");

    let change = |old: &str| {
        format!(
            r#"mutation {{
                changePassword(input: {{ oldPassword: "{old}", newPassword: "new password" }})
            }}"#
        )
    };
    server.call(&here, &change("wrong")).await.unwrap_err();
    assert_eq!(server.status(&elsewhere).await, (true, false));

    let data = server.call(&here, &change("password")).await.unwrap();
    connection.assert_ended().await;
    for token in [&here, &elsewhere] {
        assert_eq!(server.status(token).await, (false, false));
        assert_eq!(server.call(token, ME).await, Err(SIGNED_OUT.into()));
        assert_eq!(server.connect(token).await.me().await, SIGNED_OUT);
    }

    // The caller gets a new session, and other users keep theirs.
    let here = data["changePassword"].as_str().unwrap();
    assert_eq!(account_id(here), account_id(&elsewhere));
    assert_eq!(server.status(here).await, (true, false));
    assert_eq!(server.connect(here).await.me().await, "reader");
    assert_eq!(admin_connection.me().await, "admin");
    assert_eq!(server.status(&admin).await, (true, true));
    server.login("reader", "password").await.unwrap_err();
    let again = server.login("reader", "new password").await.unwrap();
    assert_eq!(server.status(&again).await, (true, false));
    server.pool.close().await;
}

/// Like a double click on the button.
#[tokio::test(flavor = "multi_thread")]
async fn only_one_of_two_password_changes_at_once_succeeds() {
    let server = Server::new().await;
    let token = server.login("reader", "password").await.unwrap();
    let change = r#"mutation {
        changePassword(input: { oldPassword: "password", newPassword: "new password" })
    }"#;
    let data = match tokio::join!(server.call(&token, change), server.call(&token, change)) {
        (Ok(data), Err(_)) | (Err(_), Ok(data)) => data,
        other => panic!("{other:?}"),
    };
    let token = data["changePassword"].as_str().unwrap();
    assert_eq!(server.status(token).await, (true, false));
    server.pool.close().await;
}

#[tokio::test]
async fn sessions_end_even_if_the_client_stops_waiting() {
    let server = Server::new().await;
    let admin = server.login("admin", "password").await.unwrap();
    let change = r#"mutation {
        changePassword(input: { oldPassword: "password", newPassword: "new password" })
    }"#;
    // Hashing the passwords takes a while on a busy machine.
    for (password, query, seconds) in [
        ("password", change, 5),
        ("new password", "mutation { deleteUser(userId: 2) }", 1),
    ] {
        let reader = server.login("reader", password).await.unwrap();
        let mut connection = server.connect(&reader).await;
        assert_eq!(connection.me().await, "reader");
        let caller = if query == change { &reader } else { &admin };

        // Holds up the write until the client has gone.
        let writer = server.pool.write().acquire().await.unwrap();
        let call = server.call(caller, query);
        let call = timeout(Duration::from_secs(seconds), call);
        call.await.unwrap_err();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(writer);
        connection.assert_ended().await;
        assert_eq!(server.status(&reader).await, (false, false));
    }
    server.pool.close().await;
}

#[tokio::test]
async fn a_deleted_account_cannot_be_used_even_if_its_id_is() {
    let server = Server::new().await;
    let admin = server.login("admin", "password").await.unwrap();
    let reader = server.login("reader", "password").await.unwrap();
    let mut connection = server.connect(&reader).await;

    let id = server.call(&reader, "{ me { id } }").await.unwrap()["me"]["id"].clone();
    let delete = format!("mutation {{ deleteUser(userId: {id}) }}");
    server.call(&admin, &delete).await.unwrap();
    connection.assert_ended().await;
    assert_eq!(server.status(&reader).await, (false, false));

    let register = r#"mutation {
        register(login: { username: "reader", password: "password" }, isAdmin: true)
    }"#;
    let data = server.call(&admin, register).await.unwrap();
    assert_eq!(data["register"], id, "the ID is used again");
    assert_eq!(server.status(&reader).await, (false, false));
    assert_eq!(server.call(&reader, ME).await, Err(SIGNED_OUT.into()));
    let replacement = server.login("reader", "password").await.unwrap();
    assert_ne!(account_id(&reader), account_id(&replacement));
    assert_eq!(server.status(&replacement).await, (true, true));
    server.pool.close().await;
}

#[tokio::test]
async fn the_role_comes_from_the_account() {
    let server = Server::new().await;
    let admin = server.login("admin", "password").await.unwrap();
    let users = "{ users { username } }";
    server.call(&admin, users).await.unwrap();

    sqlx::query("UPDATE user SET is_admin = false")
        .execute(server.pool.write())
        .await
        .unwrap();
    assert_eq!(server.status(&admin).await, (true, false));
    assert_eq!(server.call(&admin, users).await, Err("Forbidden".into()));
    server.pool.close().await;
}

#[tokio::test]
async fn sessions_expire() {
    let server = Server::new().await;
    let token = server.login("reader", "password").await.unwrap();
    let key = DecodingKey::from_secret(SECRET.as_bytes());
    let mut session = jsonwebtoken::decode::<Value>(&token, &key, &Validation::default())
        .unwrap()
        .claims;
    let now = chrono::Utc::now().timestamp();
    let days = (session["exp"].as_i64().unwrap() - now) / (24 * 60 * 60);
    assert!((30..=31).contains(&days));

    session["exp"] = (now + 3).into();
    let key = EncodingKey::from_secret(SECRET.as_bytes());
    let token = jsonwebtoken::encode(&Header::default(), &session, &key).unwrap();
    let mut connection = server.connect(&token).await;
    assert_eq!(connection.me().await, "reader");
    connection.assert_ended().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(server.status(&token).await, (false, false));
    server.pool.close().await;
}

#[tokio::test]
async fn a_failed_check_is_not_a_sign_out() {
    let server = Server::new().await;
    let token = server.login("reader", "password").await.unwrap();
    server.pool.close().await;
    let error = server
        .call(&token, "{ serverStatus { loggedin } }")
        .await
        .unwrap_err();
    assert_eq!(error, "cannot check the session");
}

#[test]
fn passwords_do_not_hold_up_other_requests() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let server = Server::new().await;
        let users = UserService::new(UserRepositoryImpl::new(server.pool.clone()));
        // While this is busy, only work that holds up the others can be done.
        let (release, busy) = std::sync::mpsc::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || busy.recv());

        let wait = Duration::from_millis(300);
        let sign_in = timeout(wait, users.verify_password("reader", "password")).await;
        assert!(sign_in.is_err());
        let change = timeout(wait, users.change_password(2, "password", "new password")).await;
        assert!(change.is_err());
        let create = timeout(wait, users.create_user("other", "password", false, true)).await;
        assert!(create.is_err());

        release.send(()).unwrap();
        busy.await.unwrap().unwrap();
        users.verify_password("reader", "password").await.unwrap();
        server.pool.close().await;
    });
}
