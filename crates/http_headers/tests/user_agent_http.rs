// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compile coverage for HTTP examples shared across public API docs.

use http_headers::headers::UserAgent;

#[test]
fn http_api_example_compiles() {
    let mut map = http::HeaderMap::new();
    map.insert(http::header::USER_AGENT, http::HeaderValue::from_static("client/1"));
    assert!(UserAgent::view(&map).unwrap().is_some());
}
