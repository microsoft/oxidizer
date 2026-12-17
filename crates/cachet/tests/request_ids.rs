// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Distinct request IDs that correlate operation and tier events.

#![cfg(feature = "test-util")]

use std::sync::{Arc, Mutex};

use cachet::{Cache, CacheEventHandler, CacheOperationEvent, CacheTierEvent, MockCache};

testing::init_tracing!();

#[derive(Clone)]
struct Requests {
    tiers: Arc<Mutex<Vec<u64>>>,
    operations: Arc<Mutex<Vec<u64>>>,
}

impl CacheEventHandler for Requests {
    fn on_tier_event(&self, event: &CacheTierEvent<'_>) {
        self.tiers
            .lock()
            .expect("test callbacks must not panic while holding the tier log")
            .push(event.request_id);
    }

    fn on_operation_complete(&self, event: &CacheOperationEvent<'_>) {
        self.operations
            .lock()
            .expect("test callbacks must not panic while holding the request log")
            .push(event.request_id);
    }
}

#[tokio::test]
async fn operations_receive_distinct_ids_that_match_their_tier_events() {
    let requests = Requests {
        tiers: Arc::new(Mutex::new(Vec::new())),
        operations: Arc::new(Mutex::new(Vec::new())),
    };
    let cache = Cache::builder::<i32, i32>(tick::Clock::new_frozen())
        .storage(MockCache::new())
        .event_handler(requests.clone())
        .build();

    assert!(cache.get(&7).await.unwrap().is_none());
    let first_operation = *requests
        .operations
        .lock()
        .expect("test callbacks must not panic while holding the operation log")
        .last()
        .unwrap();
    let first_tier = *requests
        .tiers
        .lock()
        .expect("test callbacks must not panic while holding the tier log")
        .last()
        .unwrap();
    assert_eq!(first_tier, first_operation);

    assert!(cache.get(&11).await.unwrap().is_none());
    let second_operation = *requests
        .operations
        .lock()
        .expect("test callbacks must not panic while holding the operation log")
        .last()
        .unwrap();
    let second_tier = *requests
        .tiers
        .lock()
        .expect("test callbacks must not panic while holding the tier log")
        .last()
        .unwrap();
    assert_eq!(second_tier, second_operation);
    assert_ne!(first_operation, second_operation);
}
