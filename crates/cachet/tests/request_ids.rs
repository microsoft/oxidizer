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
    let (first_operations, first_tiers) = {
        let mut operations = requests
            .operations
            .lock()
            .expect("test callbacks must not panic while holding the operation log");
        let mut tiers = requests
            .tiers
            .lock()
            .expect("test callbacks must not panic while holding the tier log");
        (std::mem::take(&mut *operations), std::mem::take(&mut *tiers))
    };
    assert_eq!(first_operations.len(), 1);
    assert_eq!(first_tiers.len(), 1);
    let first_operation = first_operations[0];
    assert_eq!(first_tiers[0], first_operation);

    assert!(cache.get(&11).await.unwrap().is_none());
    let (second_operations, second_tiers) = {
        let mut operations = requests
            .operations
            .lock()
            .expect("test callbacks must not panic while holding the operation log");
        let mut tiers = requests
            .tiers
            .lock()
            .expect("test callbacks must not panic while holding the tier log");
        (std::mem::take(&mut *operations), std::mem::take(&mut *tiers))
    };
    assert_eq!(second_operations.len(), 1);
    assert_eq!(second_tiers.len(), 1);
    let second_operation = second_operations[0];
    assert_eq!(second_tiers[0], second_operation);
    assert_ne!(first_operation, second_operation);
}
