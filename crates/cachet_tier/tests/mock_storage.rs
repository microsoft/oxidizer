// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Mock storage through public APIs.

#![cfg(test)]

#[cfg(feature = "test-util")]
mod testing {
    use cachet_tier::{CacheEntry, CacheOp, CacheTier, MockCache};

    #[test]
    fn insert_failure() {
        futures::executor::block_on(async {
            let cache = MockCache::<String, i32>::new();
            cache.fail_when(|op| matches!(op, CacheOp::Insert { .. }));
            let result = cache.insert("key".to_string(), CacheEntry::new(42)).await;
            result.unwrap_err();
        });
    }

    #[test]
    fn invalidate_failure() {
        futures::executor::block_on(async {
            let cache = MockCache::<String, i32>::new();
            cache.fail_when(|op| matches!(op, CacheOp::Invalidate(_)));
            let result = cache.invalidate(&"key".to_string()).await;
            result.unwrap_err();
        });
    }

    #[test]
    fn clear_failure() {
        futures::executor::block_on(async {
            let cache = MockCache::<String, i32>::new();
            cache.fail_when(|op| matches!(op, CacheOp::Clear));
            let result = cache.clear().await;
            result.unwrap_err();
        });
    }
}
