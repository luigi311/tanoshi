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
        let dir =
            std::env::temp_dir().join(format!("tanoshi-accounts-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::raw_sql(SEED).execute(pool.write()).await.unwrap();
        let schema = SchemaBuilder::new()
            .data(LibraryService::new(LibraryRepositoryImpl::new(
                pool.clone(),
            )))
            .data(UserService::new(UserRepositoryImpl::new(pool.clone())))
            .build();
        Self { dir, pool, schema }
    }

    /// Calls an operation as user 1.
    async fn call(&self, query: &str) -> Result<Value, String> {
        let request = Request::new(query).data(Claims {
            sub: 1,
            username: "reader".into(),
            is_admin: true,
            exp: usize::MAX,
        });
        match self.schema.execute(request).await.into_result() {
            Ok(response) => Ok(response.data.into_json().unwrap()),
            Err(errors) => Err(errors[0].message.clone()),
        }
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
        let mut request = Request::new("{ serverStatus { loggedin isAdmin } }");
        if let Some(is_admin) = is_admin {
            request = request.data(Claims {
                sub: 1,
                username: "reader".into(),
                is_admin,
                exp: usize::MAX,
            });
        }
        let response = fixture.schema.execute(request).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json().unwrap();
        assert_eq!(data["serverStatus"], expected);
    }
    fixture.pool.close().await;
}
