// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public header-family behavior moved out of source modules.

use http_headers::headers::{ETagOwned, ETagView};
use http_headers::{DecodeErrorKind, FieldValueRef};

const _: [(); size_of::<ETagView<'_>>()] = [(); size_of::<FieldValueRef<'_>>()];

#[test]
fn entity_tag_comparison_and_construction() {
    let strong = ETagOwned::strong("revision-42").expect("valid strong tag");
    let same = ETagOwned::strong("revision-42").expect("valid strong tag");
    let weak = ETagOwned::weak("revision-42").expect("valid weak tag");
    assert_eq!(strong.strong_eq(&same), Ok(true));
    assert_eq!(strong.strong_eq(&weak), Ok(false));
    assert_eq!(strong.weak_eq(&weak), Ok(true));
    assert_eq!(weak.opaque_tag(), Ok(b"revision-42".as_slice()));
    let wire = ETagOwned::weak("abc").expect("valid weak tag").into_field_value();
    assert_eq!(wire, "W/\"abc\"");
    assert_eq!(
        ETagOwned::strong("bad\"tag").expect_err("quote must be rejected").kind(),
        DecodeErrorKind::InvalidSyntax
    );
}
