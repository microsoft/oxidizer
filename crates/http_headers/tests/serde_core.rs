// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Serde coverage for core types that need no header families.

use http_headers::sink::EncodedValues;
use http_headers::{FieldName, FieldSensitivity, FieldValue};

#[test]
fn core_types_round_trip_through_serde_without_http() {
    let name = FieldName::from_static("x-serde-standalone");
    let decoded_name: FieldName = serde_json::from_str(&serde_json::to_string(&name).expect("serialize name")).expect("deserialize name");
    assert_eq!(decoded_name, name);

    let mut value = FieldValue::from_static("secret-token");
    value.set_sensitivity(FieldSensitivity::Sensitive);
    let decoded_value: FieldValue =
        serde_json::from_str(&serde_json::to_string(&value).expect("serialize value")).expect("deserialize value");
    assert_eq!(decoded_value, value);
    assert!(decoded_value.is_sensitive());
}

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
fn core_types_preserve_names_bytes_sensitivity_and_line_boundaries() {
    let name = FieldName::try_from_bytes("X-Example").unwrap();
    let decoded_name: FieldName = serde_json::from_str(&serde_json::to_string(&name).unwrap()).unwrap();
    assert_eq!(decoded_name.as_str(), "x-example");

    let binary = FieldValue::from_bytes(b"text\x80")
        .unwrap()
        .with_sensitivity(FieldSensitivity::Sensitive);
    let decoded_binary: FieldValue = serde_json::from_str(&serde_json::to_string(&binary).unwrap()).unwrap();
    assert_eq!(decoded_binary.as_bytes(), b"text\x80");
    assert!(decoded_binary.is_sensitive());

    let values = EncodedValues::from_vec(vec![
        FieldValue::from_static("first"),
        FieldValue::from_static("second").with_sensitivity(FieldSensitivity::Sensitive),
    ]);
    let decoded_values: EncodedValues = serde_json::from_str(&serde_json::to_string(&values).unwrap()).unwrap();
    let decoded_values = decoded_values.into_iter().collect::<Vec<_>>();
    assert_eq!(decoded_values.len(), 2);
    assert_eq!(decoded_values[0].as_bytes(), b"first");
    assert_eq!(decoded_values[1].as_bytes(), b"second");
    assert!(decoded_values[1].is_sensitive());
}

#[test]
fn core_types_pin_the_successful_serde_representation() {
    const NAME: &str = r#""x-example""#;
    const SENSITIVE_BINARY: &str = r#"{"bytes":[116,101,120,116,128],"sensitivity":"Sensitive"}"#;
    const ENCODED_VALUES: &str =
        r#"[{"bytes":[102,105,114,115,116],"sensitivity":"NonSensitive"},{"bytes":[115,101,99,111,110,100],"sensitivity":"Sensitive"}]"#;

    let name: FieldName = serde_json::from_str(NAME).unwrap();
    assert_eq!(name.as_str(), "x-example");
    assert_eq!(serde_json::to_string(&name).unwrap(), NAME);

    let binary: FieldValue = serde_json::from_str(SENSITIVE_BINARY).unwrap();
    assert_eq!(binary.as_bytes(), b"text\x80");
    assert!(binary.is_sensitive());
    assert_eq!(serde_json::to_string(&binary).unwrap(), SENSITIVE_BINARY);

    let values: EncodedValues = serde_json::from_str(ENCODED_VALUES).unwrap();
    let lines = values.iter().collect::<Vec<_>>();
    assert_eq!(lines[0].as_bytes(), b"first");
    assert_eq!(lines[1].as_bytes(), b"second");
    assert!(!lines[0].is_sensitive());
    assert!(lines[1].is_sensitive());
    assert_eq!(serde_json::to_string(&values).unwrap(), ENCODED_VALUES);
}
