//! Who may call each operation. A new one must require signing in, or be added
//! to one of the lists below.

use std::collections::BTreeSet;

use async_graphql::Request;
use futures::StreamExt;
use serde_json::Value;
use tanoshi::{
    domain::services::source::SourceService,
    infrastructure::{
        auth::Claims, domain::repositories::source::SourceRepositoryImpl, local::Local,
    },
    presentation::graphql::schema::{SchemaBuilder, TanoshiSchema},
};
use tanoshi_vm::prelude::{ExtensionManager, Source};

const PUBLIC: &[&str] = &["login", "register", "serverStatus"];

const ADMIN: &[&str] = &[
    "clearDownloadQueueRepro",
    "deleteUser",
    "downloadQueue",
    "downloadQueueUpdates",
    "downloadStatus",
    "getDownloadedChapters",
    "installSource",
    "moveChapterInQueue",
    "pauseDownload",
    "removeChaptersFromQueue",
    "removeDownloadedChapters",
    "resumeDownload",
    "seedDownloadQueueRepro",
    "setPreferences",
    "uninstallSource",
    "updateSource",
    "users",
];

const INTROSPECTION: &str = "{ __schema {
    types {
        kind name
        inputFields { ...input }
        fields { name args { ...input } type { ...type } }
    }
} }
fragment input on __InputValue { name defaultValue type { ...type } }
fragment type on __Type { kind name ofType { kind name ofType { kind name ofType { kind name } } } }";

/// A value for a required argument.
fn value(types: &[Value], of: &Value) -> String {
    match (of["kind"].as_str().unwrap(), of["name"].as_str()) {
        ("NON_NULL", _) => value(types, &of["ofType"]),
        ("LIST", _) | (_, Some("InputList")) => "[]".into(),
        (_, Some("Int")) => "1".into(),
        (_, Some("Boolean")) => "true".into(),
        (_, Some("String")) => "\"text\"".into(),
        ("INPUT_OBJECT", Some(name)) => {
            let input = types.iter().find(|ty| ty["name"] == name).unwrap();
            format!("{{ {} }}", required(types, &input["inputFields"]))
        }
        other => panic!("add a value for {other:?}"),
    }
}

fn required(types: &[Value], inputs: &Value) -> String {
    inputs
        .as_array()
        .unwrap()
        .iter()
        .filter(|input| input["type"]["kind"] == "NON_NULL" && input["defaultValue"].is_null())
        .map(|input| {
            format!(
                "{}: {}",
                input["name"].as_str().unwrap(),
                value(types, &input["type"])
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A request for every operation, by name.
async fn operations(schema: &TanoshiSchema) -> Vec<(String, String)> {
    let response = schema.execute(INTROSPECTION).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    let types = data["__schema"]["types"].as_array().unwrap();
    let mut operations = vec![];
    for (root, kind) in [
        ("QueryRoot", "query"),
        ("MutationRoot", "mutation"),
        ("SubscriptionRoot", "subscription"),
    ] {
        let root = types.iter().find(|ty| ty["name"] == root).unwrap();
        for field in root["fields"].as_array().unwrap() {
            let name = field["name"].as_str().unwrap();
            let mut args = required(types, &field["args"]);
            if !args.is_empty() {
                args = format!("({args})");
            }
            let mut returned = &field["type"];
            while !returned["ofType"].is_null() {
                returned = &returned["ofType"];
            }
            let selection = if returned["kind"] == "OBJECT" {
                "{ __typename }"
            } else {
                ""
            };
            let request = format!("{kind} {{ {name}{args} {selection} }}");
            operations.push((name.to_string(), request));
        }
    }
    operations
}

fn request(query: &str, is_admin: Option<bool>) -> Request {
    match is_admin {
        Some(is_admin) => Request::new(query).data(Claims {
            sub: 1,
            account_id: 1,
            username: "user".into(),
            is_admin,
            exp: 0,
        }),
        None => Request::new(query),
    }
}

#[tokio::test]
async fn operations_require_the_right_account() {
    // Operations that need a service fail after passing the guard.
    // A reader activation can succeed without any services.
    let schema = SchemaBuilder::new().build();
    let mut public = BTreeSet::new();
    let mut admin = BTreeSet::new();
    for (name, query) in operations(&schema).await {
        let mut refused = vec![];
        for is_admin in [None, Some(false), Some(true)] {
            let response = schema
                .execute_stream(request(&query, is_admin))
                .next()
                .await
                .unwrap();
            if name == "readerSession" && is_admin.is_some() {
                assert!(response.errors.is_empty(), "{query}: {:?}", response.errors);
                refused.push(false);
                continue;
            }
            let error = &response.errors.first().expect(&query).message;
            let is_refused = error == "Forbidden" || error.contains("please login");
            assert!(
                is_refused || error.contains("does not exist"),
                "{query}: {error}"
            );
            refused.push(is_refused);
        }
        match refused[..] {
            [false, false, false] => drop(public.insert(name)),
            [true, false, false] => {}
            [true, true, false] => drop(admin.insert(name)),
            _ => panic!("{name} refuses {refused:?}"),
        }
    }
    assert_eq!(public.iter().collect::<Vec<_>>(), PUBLIC);
    assert_eq!(admin.iter().collect::<Vec<_>>(), ADMIN);
}

#[tokio::test]
async fn only_admins_see_source_preferences() {
    let dir = std::env::temp_dir().join(format!("tanoshi-access-{:016x}", rand::random::<u64>()));
    let manager = ExtensionManager::new(&dir);
    let local = Local::new(1, "Local".to_string(), &dir);
    manager.insert(Source::from(Box::new(local))).await.unwrap();
    let schema = SchemaBuilder::new()
        .data(SourceService::new(SourceRepositoryImpl::new(
            manager.clone(),
        )))
        .data(manager)
        .build();

    for (field, is_admin, allowed) in [
        ("filters", false, true),
        ("preferences", false, false),
        ("preferences", true, true),
    ] {
        let query = format!("{{ source(sourceId: 1) {{ {field} }} }}");
        let errors = schema.execute(request(&query, Some(is_admin))).await.errors;
        assert_eq!(errors.is_empty(), allowed, "{field} {is_admin}: {errors:?}");
    }
}
