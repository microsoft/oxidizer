// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tier operations through public APIs.

#![cfg(test)]

mod tier {

    use std::time::{Duration, SystemTime};

    use cachet_memory::InMemoryCache;
    use cachet_tier::{CacheEntry, CacheTier};

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn insert_and_get_returns_value() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::new();
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

            let value = cache.get(&"key".to_string()).await.unwrap();
            assert_eq!(*value.unwrap().value(), 42);
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn get_returns_none_after_per_entry_ttl() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::new();
            cache
                .insert(
                    "key".to_string(),
                    CacheEntry::expires_at(42, Duration::ZERO, SystemTime::UNIX_EPOCH),
                )
                .await
                .unwrap();

            let value = cache.get(&"key".to_string()).await.unwrap();
            assert!(value.is_none());
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn update_with_per_entry_ttl_expires_entry() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::new();
            // Insert entry without per-entry TTL (will not expire on its own)
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

            // Re-insert same key with zero TTL (should expire immediately via expire_after_update)
            cache
                .insert(
                    "key".to_string(),
                    CacheEntry::expires_at(99, Duration::ZERO, SystemTime::UNIX_EPOCH),
                )
                .await
                .unwrap();

            let value = cache.get(&"key".to_string()).await.unwrap();
            assert!(value.is_none(), "Entry should expire after update with zero TTL");
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn get_returns_none_after_cache_ttl() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::builder()
                .time_to_live(Duration::ZERO)
                .build()
                .unwrap();
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

            let value = cache.get(&"key".to_string()).await.unwrap();
            assert!(value.is_none());
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn get_returns_none_after_cache_tti() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::builder()
                .time_to_idle(Duration::ZERO)
                .build()
                .unwrap();
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

            let value = cache.get(&"key".to_string()).await.unwrap();
            assert!(value.is_none());
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn invalidate_removes_entry() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::new();
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

            cache.invalidate(&"key".to_string()).await.unwrap();

            let value = cache.get(&"key".to_string()).await.unwrap();
            assert!(value.is_none());
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn clear_removes_all_entries() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::new();
            cache.insert("key1".to_string(), CacheEntry::new(42)).await.unwrap();
            cache.insert("key2".to_string(), CacheEntry::new(43)).await.unwrap();

            cache.clear().await.unwrap();

            let value1 = cache.get(&"key1".to_string()).await.unwrap();
            let value2 = cache.get(&"key2".to_string()).await.unwrap();
            assert!(value1.is_none());
            assert!(value2.is_none());
        });
    }
}
