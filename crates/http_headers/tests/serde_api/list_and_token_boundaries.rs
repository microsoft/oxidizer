// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde rejects malformed values at list and token boundaries.

use http_headers::headers::SetCookieOwned;
use http_headers::{FieldName, FieldValue};

#[test]
fn serde_malformed_keys_sequences_and_field_name_are_errors_not_panics() {
    for json in [
        r#"{"bytes":[],"sensitivity":"NonSensitive", 1:0}"#,
        r#"{"bytes":[],"sensitivity":"NonSensitive","#,
        r"[[97], tru]",
    ] {
        assert!(serde_json::from_str::<FieldValue>(json).err().is_some(), "{json}");
    }
    assert!(serde_json::from_str::<FieldName>("true").err().is_some());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "deserializes a 65536-element JSON array at the serde budget; malformed serde inputs run under Miri in serde_malformed_keys_sequences_and_field_name_are_errors_not_panics"
)]
fn serde_budget_end_still_propagates_malformed_trailing_elements() {
    let field = r#"{"bytes":[97],"sensitivity":"NonSensitive"}"#;
    let line_overflow = format!("[{},tru]", vec![field; 128].join(","));
    assert!(serde_json::from_str::<SetCookieOwned>(&line_overflow).err().is_some());
    let byte_overflow = format!(
        r#"[{{"bytes":[{},tru],"sensitivity":"NonSensitive"}}]"#,
        vec!["97"; 65_536].join(","),
    );
    assert!(serde_json::from_str::<SetCookieOwned>(&byte_overflow).err().is_some());
    assert!(
        serde_json::from_str::<SetCookieOwned>(r#"[{"bytes":[],"sensitivity":"NonSensitive"}]"#)
            .err()
            .is_some()
    );
}
