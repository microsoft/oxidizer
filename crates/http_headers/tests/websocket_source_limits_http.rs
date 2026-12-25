// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! HTTP WebSocket values are exempt from custom source limits.

use http_headers::headers::SecWebSocketVersion;
use http_headers::{DecodeMode, Field};

#[test]
fn http_websocket_versions_are_not_subject_to_custom_source_limits() {
    let mut map = http::HeaderMap::new();
    for _ in 0..128 {
        map.append(http::header::SEC_WEBSOCKET_VERSION, http::HeaderValue::from_static("13"));
    }
    map.append(http::header::SEC_WEBSOCKET_VERSION, http::HeaderValue::from_static("255"));
    for mode in [DecodeMode::Strict, DecodeMode::Relaxed] {
        let borrowed = SecWebSocketVersion::view_with(&map, mode).unwrap().unwrap();
        let owned = SecWebSocketVersion::owned_with(&map, mode).unwrap().unwrap();
        assert_eq!(borrowed.versions().collect::<Vec<_>>(), [13, 255]);
        assert_eq!(owned.versions().collect::<Vec<_>>(), [13, 255]);
    }
}
