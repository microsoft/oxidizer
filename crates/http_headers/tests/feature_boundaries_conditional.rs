// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API coverage for the conditional header family.

use http_headers::Field;

fn assert_field<T: Field>() {}

#[test]
fn conditional_family_includes_etag_headers() {
    use http_headers::headers::{ETag, IfMatch, IfModifiedSince, IfNoneMatch, IfRange, IfUnmodifiedSince, LastModified};

    assert_field::<ETag>();
    assert_field::<IfMatch>();
    assert_field::<IfModifiedSince>();
    assert_field::<IfNoneMatch>();
    assert_field::<IfRange>();
    assert_field::<IfUnmodifiedSince>();
    assert_field::<LastModified>();
}
