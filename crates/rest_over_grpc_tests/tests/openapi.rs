// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies the OpenAPI 3.1 document emitted by `rest_over_grpc::build` at build
//! time (step 4 of `build.rs`) describes the example service's REST surface.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde_json::{Value, json};

/// The spec generated into `OUT_DIR` alongside `library.rest.rs`.
const SPEC: &str = include_str!(concat!(env!("OUT_DIR"), "/custom/library.openapi.json"));

fn spec() -> &'static Value {
    static DOC: OnceLock<Value> = OnceLock::new();
    DOC.get_or_init(|| serde_json::from_str(SPEC).expect("generated OpenAPI is valid JSON"))
}

#[test]
fn document_is_openapi_31_with_info() {
    let doc = spec();
    assert_eq!(doc["openapi"], "3.1.0");
    assert_eq!(doc["info"]["title"], "Library");
    assert_eq!(doc["info"]["version"], "v1");
}

#[test]
fn every_representable_library_binding_has_a_unique_operation() {
    let expected = BTreeMap::from([
        (("get", "/v1/shelves/{shelf}"), "GetShelf"),
        (("post", "/v1/shelves"), "CreateShelf"),
        (("get", "/v1/shelves"), "ListShelves"),
        (("get", "/v1/shelves/genre/{genre}"), "ListShelvesByGenre"),
        (("get", "/v1/shelves:stream"), "StreamShelves"),
        (("get", "/v1/shelves:search"), "SearchShelves"),
        (("post", "/v1/shelves:search"), "SearchShelves.2"),
        (("patch", "/v1/shelves/{shelf}"), "UpdateShelf.2"),
        (("post", "/v1/shelves/{id}:replace"), "UpdateShelf"),
        (("get", "/v1/shelfThemes:stream"), "StreamShelfThemes"),
    ]);
    let mut actual = BTreeMap::new();
    for (path, item) in spec()["paths"].as_object().unwrap() {
        for (method, operation) in item.as_object().unwrap() {
            actual.insert((method.as_str(), path.as_str()), operation["operationId"].as_str().unwrap());
        }
    }
    assert_eq!(actual.values().collect::<BTreeSet<_>>().len(), actual.len());
    assert_eq!(actual, expected);
}

#[test]
fn reserved_multi_segment_capture_is_reported_without_a_misleading_path() {
    let doc = spec();
    let paths = doc["paths"].as_object().expect("paths object");
    assert!(
        !paths.contains_key("/v1/tree/{path}"),
        "multi-segment capture is not a single path parameter"
    );
    assert_eq!(paths["/v1/shelves/{shelf}"]["get"]["operationId"], "GetShelf");
    let omitted = doc["x-rest-over-grpc-omitted-operations"]
        .as_array()
        .expect("explicit omitted operations");
    assert_eq!(omitted.len(), 1);
    let tree = omitted
        .iter()
        .find(|operation| operation["operationId"] == "GetTree")
        .expect("GetTree omission");
    assert_eq!(tree["method"], "get");
    assert_eq!(tree["path"], "/v1/tree/{path=**}");
    assert!(tree["reason"].as_str().unwrap().contains("multiple segments"));
}

#[test]
fn fixed_prefix_capture_resolves_to_the_runtime_route() {
    use rest_over_grpc_tests::coverage::Route;

    assert_eq!(
        Route::resolve("GET", "/v1/lookup/items/42"),
        Some(Route::GetFixedPrefix { name: "items/42" })
    );
    assert!(Route::resolve("GET", "/v1/lookup/other/42").is_none());
}

#[test]
fn path_parameter_and_query_parameter_are_described() {
    let doc = spec();

    let get_shelf = &doc["paths"]["/v1/shelves/{shelf}"]["get"]["parameters"][0];
    assert_eq!(get_shelf["name"], "shelf");
    assert_eq!(get_shelf["in"], "path");
    assert_eq!(get_shelf["required"], true);

    let list = doc["paths"]["/v1/shelves"]["get"]["parameters"].as_array().expect("query params");
    let filter = list.iter().find(|p| p["name"] == "filter").expect("filter query param");
    assert_eq!(filter["in"], "query");
    assert_eq!(filter["schema"]["type"], "string");
}

#[test]
fn create_shelf_binds_the_shelf_body_field() {
    let doc = spec();
    let schema = &doc["paths"]["/v1/shelves"]["post"]["requestBody"]["content"]["application/json"]["schema"];
    assert_eq!(schema["$ref"], "#/components/schemas/library.Shelf");
}

#[test]
fn update_and_replace_use_their_own_request_and_response_projections() {
    let paths = &spec()["paths"];
    let patch = &paths["/v1/shelves/{shelf}"]["patch"];
    let replace = &paths["/v1/shelves/{id}:replace"]["post"];
    let shelf = json!({"$ref":"#/components/schemas/library.Shelf"});
    assert_eq!(patch["parameters"][0]["name"], "shelf");
    assert_eq!(patch["requestBody"]["content"]["application/json"]["schema"], shelf);
    assert_eq!(
        patch["responses"]["200"]["content"]["application/json"]["schema"],
        json!({"anyOf":[shelf,{"type":"null"}]})
    );
    assert_eq!(replace["parameters"][0]["name"], "id");
    assert_eq!(
        replace["requestBody"]["content"]["application/json"]["schema"],
        json!({"$ref":"#/components/schemas/library.UpdateShelfRequest"})
    );
    assert_eq!(
        replace["responses"]["200"]["content"]["application/json"]["schema"],
        json!({"type":"integer","format":"int32"})
    );
}

#[test]
fn streaming_rpc_returns_an_array_of_shelves() {
    let doc = spec();
    let schema = &doc["paths"]["/v1/shelves:stream"]["get"]["responses"]["200"]["content"]["application/json"]["schema"];
    assert_eq!(schema["type"], "array");
    assert_eq!(schema["items"]["$ref"], "#/components/schemas/library.Shelf");
    let themes = &doc["paths"]["/v1/shelfThemes:stream"]["get"]["responses"]["200"]["content"]["application/json"]["schema"];
    assert_eq!(themes, &json!({"type":"array","items":{"type":"string"}}));
}

#[test]
fn message_schemas_are_components() {
    let doc = spec();
    let shelf = &doc["components"]["schemas"]["library.Shelf"];
    assert_eq!(shelf["type"], "object");
    assert_eq!(shelf["properties"]["name"]["type"], "string");
    assert_eq!(shelf["properties"]["theme"]["type"], "string");
    assert_eq!(doc["components"]["schemas"]["google.rpc.Status"]["type"], "object");
}
