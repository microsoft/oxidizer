// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Regression coverage for deeply nested runtime routes.

use std::fmt::Write as _;

use http_path_template::{Grammar, PathTemplate};
use routerama::__rt::{RawResolver, Route};

#[test]
#[cfg_attr(miri, ignore = "the fixed regression depth is intentionally large")]
fn deeply_nested_route_builds_resolves_and_drops_without_overflowing() {
    let mut template = String::new();
    // This depth leaves a stack-overflow stress margin that exposes recursive dropping or traversal.
    for index in 0..10_000 {
        let _ = write!(template, "/s{index}");
    }
    let resolver = RawResolver::new([Route::new(
        "Deep",
        "GET",
        PathTemplate::parse(&template, Grammar::default()).expect("valid deep template"),
    )]);

    assert!(resolver.resolve("GET", &template).is_some());
    drop(resolver);
}
