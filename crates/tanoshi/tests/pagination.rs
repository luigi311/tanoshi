//! Updates and downloaded chapters can be paged through in both directions
//! without missing a chapter or getting it twice.

use std::{fs, path::PathBuf};

use async_graphql::{EmptyMutation, EmptySubscription, MergedObject, Request, Response, Schema};
use serde_json::Value;
use tanoshi::{
    application::worker::downloads,
    domain::services::{download::DownloadService, library::LibraryService},
    infrastructure::{
        auth::Claims,
        database::{Pool, establish_connection},
        domain::repositories::{download::DownloadRepositoryImpl, library::LibraryRepositoryImpl},
    },
    presentation::graphql::{downloads::DownloadRoot, library::LibraryRoot},
};

#[derive(MergedObject, Default)]
struct Root(LibraryRoot, DownloadRoot);

/// The IDs follow neither the dates nor the numbers. Chapters 1 to 5 are one
/// release, of which 2 and 4 have the same number. Both lists use the dates
/// `uploaded` and `date_added` in a different order. Fractions have the digits
/// that the server writes: none, 3, 6 or 9.
const SEED: &str = r#"
INSERT INTO user (id, username, password) VALUES (1, 'admin', 'unused');
INSERT INTO manga (id, source_id, title, path, cover_url, date_added) VALUES
    (1, 1, 'Manga', '/manga/1', '', CURRENT_TIMESTAMP),
    (2, 1, 'Not in the library', '/manga/2', '', CURRENT_TIMESTAMP);
INSERT INTO user_library(user_id, manga_id) VALUES (1, 1);
INSERT INTO chapter
    (id, source_id, manga_id, title, path, number, uploaded, date_added, downloaded_path)
VALUES
    (1, 1, 1, '', '/1', 3,    '2026-09-02 00:00:00', '2026-10-01 00:00:00.123456789', '/1.cbz'),
    (2, 1, 1, '', '/2', 10.1, '2026-09-02 00:00:00', '2026-10-01 00:00:00.123456788', '/2.cbz'),
    (3, 1, 1, '', '/3', 1,    '2026-09-02 00:00:00', '2026-10-01 00:00:00.123', '/3.cbz'),
    (4, 1, 1, '', '/4', 10.1, '2026-09-02 00:00:00', '2026-10-01 00:00:00.123456789', '/4.cbz'),
    (5, 1, 1, '', '/5', -1,   '2026-09-02 00:00:00', '2026-10-01 00:00:00', '/5.cbz'),
    (6, 1, 1, '', '/6', 1,    '2026-09-03 00:00:00', '2026-09-30 00:00:00', '/6.cbz'),
    (7, 1, 1, '', '/7', 20,   '2026-09-01 00:00:00', '2026-10-02 00:00:00.500', '/7.cbz'),
    (8, 1, 1, '', '/8', 8,    '9999-01-01 00:00:00', '2026-10-03 00:00:00', NULL),
    (9, 1, 2, '', '/9', 9,    '2026-09-02 00:00:00', '2026-10-03 00:00:00', NULL);
"#;

/// Chapter 8 is not out yet and 9 isn't in the library.
const UPDATES: (&str, &str, &[i64]) = ("recentUpdates", "chapterId", &[6, 4, 2, 1, 3, 5, 7]);
const DOWNLOADS: (&str, &str, &[i64]) = ("getDownloadedChapters", "id", &[7, 4, 1, 2, 3, 5, 6]);

struct Fixture {
    dir: PathBuf,
    pool: Pool,
    schema: Schema<Root, EmptyMutation, EmptySubscription>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    async fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-pagination-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
            .await
            .unwrap();
        sqlx::raw_sql(SEED).execute(pool.write()).await.unwrap();
        let schema = Schema::build(Root::default(), EmptyMutation, EmptySubscription)
            .data(LibraryService::new(LibraryRepositoryImpl::new(
                pool.clone(),
            )))
            .data(DownloadService::new(
                DownloadRepositoryImpl::new(pool.clone()),
                downloads::channel().0,
            ))
            .data(Claims {
                sub: 1,
                account_id: 1,
                username: "admin".into(),
                is_admin: true,
                exp: usize::MAX,
            })
            .finish();
        Self { dir, pool, schema }
    }

    async fn execute(&self, list: &str, id: &str, arguments: &str) -> Response {
        let query = format!(
            "{{ {list}{arguments} {{ edges {{ cursor node {{ {id} }} }} \
             pageInfo {{ hasPreviousPage hasNextPage startCursor endCursor }} }} }}"
        );
        self.schema.execute(Request::new(query)).await
    }

    /// The IDs and the page info.
    async fn page(&self, list: &str, id: &str, arguments: &str) -> (Vec<i64>, Value) {
        let response = self.execute(list, id, arguments).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let mut page = response.data.into_json().unwrap()[list].take();
        let edges = page["edges"].as_array().unwrap().iter();
        let ids = edges
            .map(|edge| edge["node"][id].as_i64().unwrap())
            .collect();
        (ids, page["pageInfo"].take())
    }
}

#[tokio::test]
async fn every_chapter_is_on_exactly_one_page() {
    let fixture = Fixture::new().await;
    for (list, id, expected) in [UPDATES, DOWNLOADS] {
        assert_eq!(fixture.page(list, id, "").await.0, expected, "{list}");

        for size in 1..=expected.len() + 1 {
            let pages = expected.len().div_ceil(size);

            let mut found = vec![];
            let mut arguments = format!("(first: {size})");
            for page in 1..=pages {
                let (ids, info) = fixture.page(list, id, &arguments).await;
                found.extend(ids);
                assert_eq!(info["hasPreviousPage"], page > 1, "{list} {arguments}");
                assert_eq!(info["hasNextPage"], page < pages, "{list} {arguments}");
                arguments = format!("(first: {size}, after: {})", info["endCursor"]);
            }
            assert_eq!(found, expected, "{list} by {size}");

            let mut found = vec![];
            let mut arguments = format!("(last: {size})");
            for page in 1..=pages {
                let (ids, info) = fixture.page(list, id, &arguments).await;
                found.splice(0..0, ids);
                assert_eq!(info["hasPreviousPage"], page < pages, "{list} {arguments}");
                assert_eq!(info["hasNextPage"], page > 1, "{list} {arguments}");
                arguments = format!("(last: {size}, before: {})", info["startCursor"]);
            }
            assert_eq!(found, expected, "{list} by {size} from the end");
        }

        let after = &fixture.page(list, id, "(first: 2)").await.1["endCursor"];
        let before = &fixture.page(list, id, "(last: 2)").await.1["startCursor"];
        for (limit, between) in [("", 2..5), (", first: 1", 2..3), (", last: 1", 4..5)] {
            let arguments = format!("(after: {after}, before: {before}{limit})");
            let (ids, _) = fixture.page(list, id, &arguments).await;
            assert_eq!(ids, expected[between], "{list}{limit}");
        }
        let response = fixture.execute(list, id, "(first: 1, last: 1)").await;
        assert_eq!(response.errors.len(), 1, "{list}");
    }
    fixture.pool.close().await;
}

#[tokio::test]
async fn a_cursor_that_cannot_be_used_is_an_error() {
    let fixture = Fixture::new().await;
    for ((list, id, _), (other, other_id, _)) in [(UPDATES, DOWNLOADS), (DOWNLOADS, UPDATES)] {
        let (_, info) = fixture.page(other, other_id, "(first: 1)").await;
        // Nothing, "1" and the cursor of another list.
        for cursor in [&Value::from(""), &Value::from("MQ=="), &info["endCursor"]] {
            for argument in ["first: 1, after", "last: 1, before"] {
                let arguments = format!("({argument}: {cursor})");
                let response = fixture.execute(list, id, &arguments).await;
                assert_eq!(response.errors.len(), 1, "{list} {arguments}");
                assert!(
                    response.errors[0].message.contains("invalid"),
                    "{response:?}"
                );
            }
        }
    }
    fixture.pool.close().await;
}
