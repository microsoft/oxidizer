// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! HTTP parser boundaries use trusted source exemptions.

use http_headers::FieldName;
use http_headers::source::FieldSource;

#[test]
#[cfg_attr(
    miri,
    ignore = "checks 1025-item trusted list budget; trusted http source parsing runs under Miri on smaller inputs"
)]
fn trusted_http_source_does_not_apply_custom_list_budget() {
    let wire = std::iter::repeat_n("x", 1_025).collect::<Vec<_>>().join(",");
    let mut map = http::HeaderMap::new();
    map.insert(http::header::VARY, http::HeaderValue::from_str(&wire).unwrap());
    let lines = FieldSource::lines(&map, &FieldName::Vary).unwrap();
    let expected = vec![b"x".as_slice(); 1_025];
    assert_eq!(lines.comma_items().collect::<Result<Vec<_>, _>>().unwrap(), expected);
}
