// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public support APIs work with the HTTP adapter.

use http_headers::DecodeErrorKind;
use http_headers::headers::{LocationOwned, UserAgent, UserAgentOwned};

#[test]
fn location_and_user_agent_use_public_construction_and_decode() {
    for value in [
        "https://example.com/people",
        "../people/tim?tab=1#profile",
        "#profile",
        "",
        "https://[v1.address]/",
    ] {
        LocationOwned::try_from(value).expect("valid URI-reference");
    }
    for value in ["/bad%2", "/café", "http://[::1", "/a[b]", "1abc:def"] {
        assert_eq!(
            LocationOwned::try_from(value).expect_err("invalid URI-reference must fail").kind(),
            DecodeErrorKind::InvalidSyntax
        );
    }
    let signed = LocationOwned::try_from("/download?signature=secret").expect("valid URI-reference");
    let debug = format!("{signed:?}");
    assert!(!debug.contains("secret"));
    assert!(debug.contains("redacted"));

    let mut map = http::HeaderMap::new();
    UserAgent::insert(&mut map, UserAgentOwned::try_from("example-client/1.0").expect("valid user agent")).expect("map has capacity");
    assert_eq!(
        UserAgent::view(&map).expect("valid header").expect("present").as_str(),
        Ok("example-client/1.0")
    );
    assert_eq!(
        UserAgentOwned::try_from(" \t").expect_err("blank user agent must fail").kind(),
        DecodeErrorKind::InvalidSyntax
    );
}
