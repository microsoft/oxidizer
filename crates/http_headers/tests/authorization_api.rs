// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public Authorization behavior that does not require the HTTP adapter.

use http_headers::headers::{AuthorizationOwned, Basic};

#[test]
fn basic_constructor_matches_rfc_encoding() {
    let authorization = AuthorizationOwned::<Basic>::basic(b"Aladdin", b"open sesame").expect("valid basic credentials");
    assert_eq!(authorization.as_field_value().as_bytes(), b"Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==");
}
