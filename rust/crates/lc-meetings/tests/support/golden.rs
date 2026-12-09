//! Load Python-generated fixtures shared by lc-meetings and lc-service tests.

#![allow(dead_code)] // A consumer may only need the fixture loader.

use serde_json::Value;
use std::fs;
use std::path::Path;

/// Load a fixture from a sibling crate's tests/fixtures/step3 directory.
pub fn load(crate_name: &str, filename: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(crate_name)
        .join("tests/fixtures/step3")
        .join(filename);
    let bytes = fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Select a named case without reserializing any recorded wire strings.
pub fn case<'a>(fixture: &'a Value, id: &str) -> &'a Value {
    fixture["cases"]
        .as_array()
        .expect("fixture cases are an array")
        .iter()
        .find(|case| case["id"] == id)
        .unwrap_or_else(|| panic!("missing golden case {id}"))
}
