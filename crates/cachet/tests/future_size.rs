// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Exceptional performance and stack-safety regression guards for cache future sizes.
//!
//! These checks intentionally depend on implementation details of the generated
//! future layouts. Their bounds include architecture headroom while guarding
//! against accidental future growth.

#![cfg(feature = "memory")]

use cachet::{Cache, CacheEntry};
use tick::Clock;

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs check cache future-size bounds"
)]
#[test]
fn single_level_future_size_bounded() {
    let clock = Clock::new_frozen();
    let key = "key".to_string();

    let cache = Cache::builder::<String, i32>(clock).memory().build();

    let get_size = size_of_val(&cache.get(&key));
    let insert_size = size_of_val(&cache.insert(key.clone(), CacheEntry::new(42)));
    let invalidate_size = size_of_val(&cache.invalidate(&key));

    // This intentionally checks internal future layout as an exceptional performance
    // and stack-safety guard. Bounds include architecture-specific headroom.
    assert!(get_size < 1000, "Get future size is too large: {get_size}");
    assert!(insert_size < 1600, "Insert future size is too large: {insert_size}");
    assert!(invalidate_size < 1500, "Invalidate future size is too large: {invalidate_size}");
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs check cache future-size bounds"
)]
#[test]
fn future_size_bounded_with_nesting() {
    let clock = Clock::new_frozen();
    let key = "key".to_string();

    let l3_cache = Cache::builder::<String, i32>(clock.clone()).memory();
    let l2_cache = Cache::builder::<String, i32>(clock.clone()).memory().fallback(l3_cache);
    let cache = Cache::builder::<String, i32>(clock).memory().fallback(l2_cache).build();

    let get_size = size_of_val(&cache.get(&key));
    let insert_size = size_of_val(&cache.insert(key.clone(), CacheEntry::new(42)));
    let invalidate_size = size_of_val(&cache.invalidate(&key));

    // This intentionally checks the type-erased fallback implementation as an
    // exceptional performance and stack-safety guard. The bounds include
    // architecture headroom and protect the constant-size nesting behavior.
    assert!(get_size < 1700, "Get future size is too large: {get_size}");
    assert!(insert_size < 1700, "Insert future size is too large: {insert_size}");
    assert!(invalidate_size < 1700, "Invalidate future size is too large: {invalidate_size}");
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs check cache future-size bounds"
)]
#[test]
fn loading_methods_future_size() {
    let clock = Clock::new_frozen();
    let key = "key".to_string();

    let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

    let get_or_insert_size = size_of_val(&cache.get_or_insert(&key, || async { 42 }));
    let try_get_or_insert_size = size_of_val(&cache.try_get_or_insert(&key, || async { Ok::<_, std::io::Error>(42) }));
    let optionally_get_or_insert_size = size_of_val(&cache.optionally_get_or_insert(&key, || async { Some(42) }));

    // This intentionally checks internal future layout as an exceptional performance
    // and stack-safety guard. Bounds include architecture-specific headroom.
    assert!(
        get_or_insert_size < 1700,
        "get_or_insert future size is too large: {get_or_insert_size}"
    );
    assert!(
        try_get_or_insert_size < 1700,
        "try_get_or_insert future size is too large: {try_get_or_insert_size}"
    );
    assert!(
        optionally_get_or_insert_size < 1700,
        "optionally_get_or_insert future size is too large: {optionally_get_or_insert_size}"
    );
}

testing::init_tracing!();
