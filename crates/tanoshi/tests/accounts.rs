//! Users only see and change what is theirs.

use std::{fs, path::PathBuf};

use async_graphql::Request;
use serde_json::{Value, json};
use tanoshi::{
    domain::services::{library::LibraryService, user::UserService},
    infrastructure::{
        auth::Claims,
        database::{Pool, establish_connection},
        domain::repositories::{library::LibraryRepositoryImpl, user::UserRepositoryImpl},
    },
    presentation::graphql::schema::{SchemaBuilder, TanoshiSchema},
};

const SEED: &str = "
INSERT INTO user (id, username, password, is_admin, gotify_token) VALUES
    (1, 'reader', 'unused', true, 'mine'), (2, 'other', 'unused', false, 'theirs');
INSERT INTO manga (id, source_id, title, path, cover_url, date_added) VALUES
    (1, 1, 'Manga', '/manga', '', CURRENT_TIMESTAMP);
INSERT INTO user_category (id, user_id, name) VALUES (1, 1, 'Action'), (2, 2, 'Theirs');
";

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

impl Fixture {
    async fn new() -> Self {
        Self::with(SEED).await
    }

    async fn with(seed: &'static str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-accounts-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::raw_sql(seed).execute(pool.write()).await.unwrap();
        let schema = SchemaBuilder::new()
            .data(LibraryService::new(LibraryRepositoryImpl::new(
                pool.clone(),
            )))
            .data(UserService::new(UserRepositoryImpl::new(pool.clone())))
            .build();
        Self { dir, pool, schema }
    }

    /// Calls an operation as user 1, who is an admin.
    async fn call(&self, query: &str) -> Result<Value, String> {
        self.call_as(Some(true), query).await
    }

    /// Calls an operation as an admin, another user or without signing in.
    async fn call_as(&self, is_admin: Option<bool>, query: &str) -> Result<Value, String> {
        let mut request = Request::new(query);
        if let Some(is_admin) = is_admin {
            request = request.data(Claims {
                sub: 1,
                account_id: 1,
                username: "reader".into(),
                is_admin,
                exp: usize::MAX,
            });
        }
        match self.schema.execute(request).await.into_result() {
            Ok(response) => Ok(response.data.into_json().unwrap()),
            Err(errors) => Err(errors[0].message.clone()),
        }
    }

    /// `(name, is admin)` for every user.
    async fn users(&self) -> Vec<(String, bool)> {
        sqlx::query_as("SELECT username, is_admin FROM user ORDER BY id")
            .fetch_all(self.pool.read())
            .await
            .unwrap()
    }

    /// `(user, category)` for every category, and `(manga, category)` for
    /// every library entry.
    async fn state(&self) -> (Vec<(i64, String)>, Vec<(i64, Option<i64>)>) {
        let categories = sqlx::query_as("SELECT user_id, name FROM user_category ORDER BY id")
            .fetch_all(self.pool.read())
            .await
            .unwrap();
        let library = sqlx::query_as(
            "SELECT manga_id, category_id FROM user_library
             LEFT JOIN library_category ON library_id = id",
        )
        .fetch_all(self.pool.read())
        .await
        .unwrap();
        (categories, library)
    }
}

#[tokio::test]
async fn another_users_category_cannot_be_used() {
    let fixture = Fixture::new().await;
    let before = fixture.state().await;
    for query in [
        "{ getCategory(id: 2) { name } }",
        r#"mutation { updateCategory(id: 2, name: "Mine") { name } }"#,
        "mutation { deleteCategory(id: 2) }",
        // Nothing is added if any category is wrong.
        "mutation { addToLibrary(mangaId: 1, categoryIds: [1, 2]) }",
    ] {
        let error = fixture.call(query).await.unwrap_err();
        assert_eq!(error, "category not found", "{query}");
        assert_eq!(fixture.state().await, before, "{query}");
    }

    for query in [
        "{ getCategory(id: 1) { name } }",
        "mutation { addToLibrary(mangaId: 1, categoryIds: [1]) }",
        r#"mutation { updateCategory(id: 1, name: "Mine") { name } }"#,
    ] {
        fixture.call(query).await.unwrap();
    }
    let (categories, library) = fixture.state().await;
    assert_eq!(categories, [(1, "Mine".into()), (2, "Theirs".into())]);
    assert_eq!(library, [(1, Some(1))]);
    fixture
        .call("mutation { deleteCategory(id: 1) }")
        .await
        .unwrap();
    assert_eq!(fixture.state().await.1, [(1, None)]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn users_can_have_categories_with_the_same_name() {
    let fixture = Fixture::new().await;
    let create = r#"mutation { createCategory(name: "Theirs") { name } }"#;
    fixture.call(create).await.unwrap();
    fixture.call(create).await.unwrap_err();
    fixture.pool.close().await;
}

#[tokio::test]
async fn notification_keys_are_only_shown_to_their_owner() {
    let fixture = Fixture::new().await;
    let users = fixture.call("{ users { id gotifyToken } }").await.unwrap();
    assert_eq!(
        users["users"],
        json!([{"id": 1, "gotifyToken": null}, {"id": 2, "gotifyToken": null}])
    );
    let me = fixture.call("{ me { gotifyToken } }").await.unwrap();
    assert_eq!(me["me"]["gotifyToken"], "mine");
    fixture.pool.close().await;
}

#[tokio::test]
async fn server_status_tells_admins_from_other_users() {
    let fixture = Fixture::new().await;
    for (is_admin, expected) in [
        (None, json!({ "loggedin": false, "isAdmin": false })),
        (Some(false), json!({ "loggedin": true, "isAdmin": false })),
        (Some(true), json!({ "loggedin": true, "isAdmin": true })),
    ] {
        let query = "{ serverStatus { loggedin isAdmin } }";
        let data = fixture.call_as(is_admin, query).await.unwrap();
        assert_eq!(data["serverStatus"], expected);
    }
    fixture.pool.close().await;
}

fn register(name: &str, is_admin: bool) -> String {
    format!(
        r#"mutation {{
            register(login: {{ username: "{name}", password: "password" }}, isAdmin: {is_admin})
        }}"#
    )
}

#[tokio::test]
async fn only_one_first_account_is_created_and_it_is_an_admin() {
    let fixture = Fixture::with("").await;
    let (one, two) = (register("one", false), register("two", false));
    let results = tokio::join!(fixture.call_as(None, &one), fixture.call_as(None, &two));
    let (winner, error) = match results {
        (Ok(_), Err(error)) => ("one", error),
        (Err(error), Ok(_)) => ("two", error),
        other => panic!("{other:?}"),
    };
    assert_eq!(error, "Forbidden");
    assert_eq!(fixture.users().await, [(winner.to_string(), true)]);

    for is_admin in [None, Some(false)] {
        let error = fixture.call_as(is_admin, &register("three", true)).await;
        assert_eq!(error, Err("Forbidden".into()));
    }
    // Later accounts get the role that the admin chose.
    fixture.call(&register("three", false)).await.unwrap();
    fixture.call(&register("four", true)).await.unwrap();
    let users = fixture.users().await;
    assert_eq!(users[1..], [("three".into(), false), ("four".into(), true)]);
    fixture.pool.close().await;
}

#[tokio::test]
async fn the_last_admin_cannot_be_deleted() {
    let fixture = Fixture::with(
        "INSERT INTO user (id, username, password, is_admin) VALUES
            (1, 'one', 'unused', true), (2, 'two', 'unused', true), (3, 'user', 'unused', false)",
    )
    .await;
    let last_admin = "the last admin can't be deleted";
    let (id, name) = match tokio::join!(
        fixture.call("mutation { deleteUser(userId: 1) }"),
        fixture.call("mutation { deleteUser(userId: 2) }"),
    ) {
        (Ok(_), Err(error)) if error == last_admin => (2, "two"),
        (Err(error), Ok(_)) if error == last_admin => (1, "one"),
        other => panic!("{other:?}"),
    };
    let expected = [(name.to_string(), true), ("user".into(), false)];
    assert_eq!(fixture.users().await, expected);

    // Other users don't count.
    let delete_admin = format!("mutation {{ deleteUser(userId: {id}) }}");
    let delete_user = "mutation { deleteUser(userId: 3) }";
    assert_eq!(fixture.call(&delete_admin).await, Err(last_admin.into()));
    fixture.call(delete_user).await.unwrap();
    assert_eq!(
        fixture.call(delete_user).await,
        Err("user not found".into())
    );
    assert_eq!(fixture.call(&delete_admin).await, Err(last_admin.into()));
    assert_eq!(fixture.users().await, expected[..1]);
    fixture.pool.close().await;
}
