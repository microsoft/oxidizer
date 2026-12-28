// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Field-name serde round trips preserve HTTP conversion behavior.

use http_headers::FieldName;

#[test]
fn http_field_names_round_trip_through_serde() {
    let name = FieldName::from(http::HeaderName::from_lowercase(b"x\"y").unwrap());
    let decoded: FieldName = serde_json::from_str(&serde_json::to_string(&name).unwrap()).unwrap();
    assert_eq!(decoded, name);
}
