// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public API coverage for the range header family.

use http_headers::Field;

fn assert_field<T: Field>() {}

#[test]
fn range_family_exposes_range_headers() {
    use http_headers::headers::{AcceptRanges, ContentRange, Range};

    assert_field::<AcceptRanges>();
    assert_field::<ContentRange>();
    assert_field::<Range>();
}
