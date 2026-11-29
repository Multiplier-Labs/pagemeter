// SPDX-License-Identifier: MIT OR Apache-2.0

//! OpenAPI drift check (SPEC §11.1, §14): the document is generated from
//! the handlers, and the published copy in `docs/openapi.json` must match
//! it. Regenerate with `PAGEMETER_UPDATE_OPENAPI=1 cargo test --test openapi`.

const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/openapi.json");

#[test]
fn published_document_matches_the_handlers() {
    let doc = pagemeter::api::openapi();
    let generated = serde_json::to_string_pretty(&doc).unwrap() + "\n";
    if std::env::var_os("PAGEMETER_UPDATE_OPENAPI").is_some() {
        std::fs::write(PATH, &generated).unwrap();
        return;
    }
    let published = std::fs::read_to_string(PATH).unwrap_or_default();
    assert!(
        published == generated,
        "docs/openapi.json is out of date; run PAGEMETER_UPDATE_OPENAPI=1 cargo test --test openapi"
    );
}

#[test]
fn document_is_openapi_3_1_with_described_operations() {
    let v: serde_json::Value = serde_json::to_value(pagemeter::api::openapi()).unwrap();
    assert!(v["openapi"].as_str().unwrap().starts_with("3.1"));
    let paths = v["paths"].as_object().unwrap();
    assert!(paths.len() >= 25, "{} paths", paths.len());
    for (path, item) in paths {
        assert!(path.starts_with("/api/v1/"), "{path}");
        for (method, op) in item.as_object().unwrap() {
            let what = format!("{method} {path}");
            assert!(
                op["summary"].as_str().is_some_and(|s| !s.is_empty()),
                "{what} has no summary"
            );
            assert!(
                op["tags"].as_array().is_some_and(|t| !t.is_empty()),
                "{what} has no tag"
            );
            assert!(
                op["responses"].as_object().is_some_and(|r| !r.is_empty()),
                "{what} has no responses"
            );
        }
    }
    for p in [
        "/api/v1/sites",
        "/api/v1/sites/{code}/summary",
        "/api/v1/sites/{code}/timeseries",
        "/api/v1/sites/{code}/breakdown/{dimension}",
        "/api/v1/sites/{code}/trending",
        "/api/v1/sites/{code}/realtime",
        "/api/v1/tokens",
        "/api/v1/events",
    ] {
        assert!(paths.contains_key(p), "{p} is documented (§11.1)");
    }
}
