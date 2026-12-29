// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Borrowed HTTP storage preserves field-value metadata.

use http_headers::FieldValue;

#[test]
fn borrowed_http_storage_preserves_both_sensitivity_states() {
    for length in [1, 64, 65, 128] {
        for sensitive in [false, true] {
            let mut http = http::HeaderValue::from_bytes(&vec![b'a'; length]).unwrap();
            http.set_sensitive(sensitive);
            let value = FieldValue::from(&http);
            assert_eq!(value.is_sensitive(), sensitive);
            assert_eq!(value.as_bytes(), http.as_bytes());
            assert_eq!(http::HeaderValue::try_from(value).unwrap().is_sensitive(), sensitive);
        }
    }
}
