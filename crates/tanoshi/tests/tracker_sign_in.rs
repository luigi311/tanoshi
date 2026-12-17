//! Only the user who started a sign in at a tracker can finish it, and once.

use std::{collections::HashMap, fs, path::PathBuf};

use async_graphql::Request;
use axum::{Form, Json, Router, http::StatusCode, routing::post};
use serde_json::{Value, json};
use tanoshi::{
    domain::services::tracker::TrackerService,
    infrastructure::{
        auth::Claims,
        database::{Pool, establish_connection},
        domain::repositories::tracker::TrackerRepositoryImpl,
    },
    presentation::graphql::schema::{SchemaBuilder, TanoshiSchema},
};
use tanoshi_tracker::{AniList, MyAnimeList, oauth2::TokenUrl};

const TRACKERS: [&str; 2] = ["myanimelist", "anilist"];

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    schema: TanoshiSchema,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The trackers give the token "for CODE", and for MyAnimeList also which
/// verifier it got. They refuse the code "wrong".
async fn exchange(Form(request): Form<HashMap<String, String>>) -> Result<Json<Value>, StatusCode> {
    let code = &request["code"];
    if code == "wrong" {
        return Err(StatusCode::BAD_REQUEST);
    }
    let verifier = request.get("code_verifier").map_or("", String::as_str);
    Ok(Json(json!({
        "token_type": "Bearer",
        "expires_in": 3600,
        "access_token": format!("for {code}"),
        "refresh_token": format!("verifier {verifier}"),
    })))
}

impl Fixture {
    async fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-sign-in-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO user (id, username, password, is_admin) VALUES
             (1, 'reader', 'unused', false), (2, 'other', 'unused', false);",
        )
        .execute(pool.write())
        .await
        .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = TokenUrl::new(format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let router = Router::new().route("/", post(exchange));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let base_url = "http://tanoshi.invalid";
        let mut mal = MyAnimeList::new(base_url, "1".into(), "secret".into()).unwrap();
        mal.oauth_client = mal.oauth_client.set_token_uri(url.clone());
        let mut anilist = AniList::new(base_url, "2".into(), "secret".into()).unwrap();
        anilist.oauth_client = anilist.oauth_client.set_token_uri(url);

        let repo = TrackerRepositoryImpl::new(pool.clone(), Some(mal), Some(anilist));
        let schema = SchemaBuilder::new().data(TrackerService::new(repo)).build();
        Self { dir, pool, schema }
    }

    async fn call(&self, user_id: i64, query: String) -> Result<Value, String> {
        let request = Request::new(query).data(Claims {
            sub: user_id,
            account_id: sqlx::query_scalar("SELECT account_id FROM user WHERE id = ?")
                .bind(user_id)
                .fetch_one(self.pool.read())
                .await
                .unwrap(),
            username: "reader".into(),
            is_admin: false,
            exp: usize::MAX,
        });
        match self.schema.execute(request).await.into_result() {
            Ok(response) => Ok(response.data.into_json().unwrap()),
            Err(errors) => Err(errors[0].message.clone()),
        }
    }

    /// Returns what the tracker gets in the address.
    async fn start(&self, user_id: i64, tracker: &str) -> HashMap<String, String> {
        let operation = format!("{tracker}LoginStart");
        let query = format!("{{ {operation} {{ authorizeUrl }} }}");
        let data = self.call(user_id, query).await.unwrap();
        let url = data[operation]["authorizeUrl"].as_str().unwrap();
        // None of the values need decoding, except for the redirect address.
        let query = url.split_once('?').unwrap().1;
        query
            .split('&')
            .map(|pair| pair.split_once('=').unwrap())
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    async fn finish(
        &self,
        user_id: i64,
        tracker: &str,
        code: &str,
        state: &str,
    ) -> Result<Value, String> {
        let query = format!("{{ {tracker}LoginEnd(code: \"{code}\", state: \"{state}\") }}");
        self.call(user_id, query).await
    }

    async fn refuses(&self, user_id: i64, tracker: &str, state: &str) {
        let links = self.links().await;
        let result = self.finish(user_id, tracker, "refused", state).await;
        let error = result.unwrap_err();
        assert!(error.contains("start again"), "{error}");
        assert_eq!(self.links().await, links);
    }

    /// `(user, tracker, access token, refresh token)`
    async fn links(&self) -> Vec<(i64, String, String, String)> {
        sqlx::query_as(
            "SELECT user_id, tracker, access_token, refresh_token FROM tracker_credential
             ORDER BY user_id, tracker DESC",
        )
        .fetch_all(self.pool.read())
        .await
        .unwrap()
    }
}

fn link(user_id: i64, tracker: &str, code: &str, login: &HashMap<String, String>) -> Link {
    // With the "plain" method, the challenge is the verifier.
    let verifier = login.get("code_challenge").map_or("", String::as_str);
    (
        user_id,
        tracker.to_string(),
        format!("for {code}"),
        format!("verifier {verifier}"),
    )
}

type Link = (i64, String, String, String);

#[tokio::test]
async fn each_user_links_their_own_account() {
    let fixture = Fixture::new().await;
    let mut started = vec![];
    for user_id in [1, 2] {
        for tracker in TRACKERS {
            let login = fixture.start(user_id, tracker).await;
            assert_eq!(
                login.contains_key("code_challenge"),
                tracker == "myanimelist"
            );
            started.push((user_id, tracker, login));
        }
    }
    let mut expected = vec![];
    for (user_id, tracker, login) in &started {
        let code = format!("{user_id}-{tracker}");
        fixture
            .finish(*user_id, tracker, &code, &login["state"])
            .await
            .unwrap();
        expected.push(link(*user_id, tracker, &code, login));
        assert_eq!(fixture.links().await, expected);
    }
}

#[tokio::test]
async fn another_sign_in_cannot_be_finished() {
    let fixture = Fixture::new().await;
    for tracker in TRACKERS {
        // Nothing was started.
        fixture.refuses(1, tracker, "").await;

        let other = fixture.start(2, tracker).await;
        fixture.refuses(1, tracker, &other["state"]).await;
        let login = fixture.start(1, tracker).await;
        for state in [&other["state"], "", "guess", &login["state"].to_uppercase()] {
            fixture.refuses(1, tracker, state).await;
        }
        for other_tracker in TRACKERS.into_iter().filter(|name| *name != tracker) {
            fixture.refuses(1, other_tracker, &login["state"]).await;
        }

        // None of that ended the right ones.
        for (user_id, login) in [(1, login), (2, other)] {
            let state = &login["state"];
            fixture
                .finish(user_id, tracker, "code", state)
                .await
                .unwrap();
        }
    }
    assert_eq!(fixture.links().await.len(), 4);
}

#[tokio::test]
async fn a_sign_in_can_be_finished_once() {
    let fixture = Fixture::new().await;
    for tracker in TRACKERS {
        let login = fixture.start(1, tracker).await;
        let state = &login["state"];
        fixture.finish(1, tracker, "first", state).await.unwrap();
        fixture.refuses(1, tracker, state).await;

        // Also if the tracker refuses the code.
        let login = fixture.start(1, tracker).await;
        let links = fixture.links().await;
        fixture
            .finish(1, tracker, "wrong", &login["state"])
            .await
            .unwrap_err();
        assert_eq!(fixture.links().await, links);
        fixture.refuses(1, tracker, &login["state"]).await;
    }
}

#[tokio::test]
async fn the_last_sign_in_counts() {
    let fixture = Fixture::new().await;
    for tracker in TRACKERS {
        let first = fixture.start(1, tracker).await;
        let last = fixture.start(1, tracker).await;
        fixture.refuses(1, tracker, &first["state"]).await;
        fixture
            .finish(1, tracker, "last", &last["state"])
            .await
            .unwrap();
        assert!(
            fixture
                .links()
                .await
                .contains(&link(1, tracker, "last", &last))
        );
    }
}

#[tokio::test]
async fn a_reused_user_id_cannot_finish_the_previous_accounts_sign_in() {
    let fixture = Fixture::new().await;
    let login = fixture.start(2, "anilist").await;
    sqlx::query("DELETE FROM user WHERE id = 2")
        .execute(fixture.pool.write())
        .await
        .unwrap();
    let replacement =
        sqlx::query("INSERT INTO user(username, password) VALUES ('other', 'unused')")
            .execute(fixture.pool.write())
            .await
            .unwrap()
            .last_insert_rowid();
    assert_eq!(replacement, 2);
    fixture
        .refuses(replacement, "anilist", &login["state"])
        .await;
    fixture.pool.close().await;
}
