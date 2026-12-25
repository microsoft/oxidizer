// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Smoke test for `MockCache` Debug formatting.

#![cfg(feature = "test-util")]

#[test]
fn mock_cache_debug_is_available() {
    let cache = cachet_tier::MockCache::<u32, u32>::new();
    let debug = format!("{cache:?}");
    assert!(!debug.is_empty());
}
