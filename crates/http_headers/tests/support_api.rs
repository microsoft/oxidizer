// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public support API integration coverage.

use http_headers::sink::{EncodedValues, InsertError, InsertErrorKind};
use http_headers::{DecodeError, DecodeErrorKind, FieldName, FieldValue};

#[test]
fn encoded_values_and_errors_expose_stable_public_behavior() {
    let adopted = EncodedValues::from_vec(vec![FieldValue::from_static("a")]);
    assert_eq!(adopted.len(), 1);
    assert!(!adopted.is_empty());

    let encoded: EncodedValues = [FieldValue::from_static("first"), FieldValue::from_static("second")]
        .into_iter()
        .collect();
    assert_eq!(encoded.len(), 2);
    assert!(!format!("{encoded:?}").contains("first"));
    assert_eq!(
        encoded.into_iter().collect::<Vec<_>>(),
        [FieldValue::from_static("first"), FieldValue::from_static("second"),]
    );

    let cases = [
        (DecodeErrorKind::MissingValue, "missing value"),
        (DecodeErrorKind::UnexpectedMultipleValues, "unexpected multiple values"),
        (DecodeErrorKind::InvalidSyntax, "invalid syntax"),
        (DecodeErrorKind::InvalidUtf8, "invalid UTF-8"),
        (DecodeErrorKind::InvalidToken, "invalid token"),
        (DecodeErrorKind::InvalidNumber, "invalid number"),
        (DecodeErrorKind::UnterminatedQuote, "unterminated quoted string"),
    ];
    for (kind, expected) in cases {
        assert_eq!(kind.to_string(), expected);
    }
    let error = DecodeError::new(&FieldName::ContentType, DecodeErrorKind::InvalidSyntax).at_value(2);
    assert_eq!(error.value_index(), Some(2));
    assert_eq!(error.to_string(), "invalid content-type header: invalid syntax at value 2");
    assert_eq!(InsertError::new(InsertErrorKind::InvalidValue).to_string(), "invalid field value");
}
