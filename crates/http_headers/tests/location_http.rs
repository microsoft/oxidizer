// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Location forwarding preserves the original HTTP wire data.

use http_headers::headers::Location;
use http_headers::{DecodeMode, Field};

#[test]
fn http_forwarding_retains_original_sensitive_wire() {
    let mut headers = http::HeaderMap::new();
    headers.insert("location", http::HeaderValue::from_static(r"https:\\private\path?secret#fragment"));
    let view = Location::view_with(&headers, DecodeMode::Relaxed).unwrap().unwrap();
    let owned = Location::owned_with(&headers, DecodeMode::Relaxed).unwrap().unwrap();
    assert_eq!(view.uri_reference(), owned.uri_reference());
    let mut borrowed_sink = http::HeaderMap::new();
    view.insert_into(&mut borrowed_sink).unwrap();
    assert_eq!(borrowed_sink["location"].as_bytes(), headers["location"].as_bytes());
    assert!(borrowed_sink["location"].is_sensitive());
    let mut owned_sink = http::HeaderMap::new();
    Location::insert(&mut owned_sink, owned).unwrap();
    assert_eq!(owned_sink["location"], borrowed_sink["location"]);
    assert!(owned_sink["location"].is_sensitive());
}
