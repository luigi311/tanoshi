//! The GraphQL operations of the web app match the server.

use std::{fs, path::Path};

use apollo_compiler::{ExecutableDocument, Schema};
use tanoshi::presentation::graphql::schema::SchemaBuilder;

const OPERATIONS: &str = "../tanoshi-schema/graphql";

fn read(path: &Path) -> String {
    // Git can check files out with Windows line endings.
    fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

/// The web app's types are generated from this file.
#[test]
fn the_schema_file_is_the_servers() {
    let path = Path::new(OPERATIONS).join("schema.graphql");
    let schema = SchemaBuilder::new().build().sdl();
    if std::env::var_os("UPDATE_SCHEMA").is_some() {
        fs::write(&path, &schema).unwrap();
    }
    assert!(
        read(&path) == schema,
        "the server's schema changed, run this test with UPDATE_SCHEMA=1 to update {}",
        path.display()
    );
}

/// The server accepts some operations that the GraphQL specification doesn't,
/// such as an optional variable for a required argument.
#[test]
fn every_operation_is_valid() {
    let schema = SchemaBuilder::new().build().sdl();
    let schema = Schema::parse_and_validate(schema, "schema.graphql").unwrap();
    let mut errors = vec![];
    let mut valid = 0;
    for entry in fs::read_dir(OPERATIONS).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().unwrap() == "schema.graphql" {
            continue;
        }
        match ExecutableDocument::parse_and_validate(&schema, read(&path), &path) {
            Ok(_) => valid += 1,
            Err(error) => errors.push(error.errors.to_string()),
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    assert!(valid > 0, "no operations found");
}
