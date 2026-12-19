// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Logging telemetry through public APIs.

#![cfg(test)]

testing::init_tracing!();

mod telemetry_attributes {
    use cachet::telemetry::attributes::*;
    use cachet::{Cache, CacheEntry};
    use cachet_tier::MockCache;
    use testing::tracing_logs::Capture;
    use tick::Clock;

    #[test]
    fn public_operations_emit_contractual_event_and_field_names() {
        futures::executor::block_on(async {
            let cache = Cache::builder::<String, i32>(Clock::new_frozen())
                .name("behavioral-telemetry")
                .storage(MockCache::new())
                .enable_logs()
                .build();

            let miss = Capture::new();
            let guard = tracing::subscriber::set_default(miss.subscriber());
            assert!(cache.get("key").await.unwrap().is_none());
            drop(guard);
            assert_event_and_operation(&miss, EVENT_MISS, "cache.get");

            let inserted = Capture::new();
            let guard = tracing::subscriber::set_default(inserted.subscriber());
            cache.insert("key".into(), CacheEntry::new(42)).await.unwrap();
            drop(guard);
            assert_event_and_operation(&inserted, EVENT_INSERTED, "cache.insert");

            let hit = Capture::new();
            let guard = tracing::subscriber::set_default(hit.subscriber());
            assert!(cache.get("key").await.unwrap().is_some());
            drop(guard);
            assert_event_and_operation(&hit, EVENT_HIT, "cache.get");
        });
    }

    fn assert_event_and_operation(capture: &Capture, event: &str, operation: &str) {
        let output = capture.output();
        let lines = output.lines().collect::<Vec<_>>();
        let tier = lines
            .iter()
            .copied()
            .find(|line| line.contains(&format!("{FIELD_EVENT}=\"{event}\"")))
            .unwrap_or_else(|| panic!("missing tier event {event} in:\n{output}"));
        assert!(tier.contains(FIELD_NAME));
        assert!(tier.contains(FIELD_DURATION_NS));
        assert!(!tier.contains(FIELD_OPERATION));

        let completion = lines
            .iter()
            .copied()
            .find(|line| line.contains(&format!("{FIELD_OPERATION}=\"{operation}\"")))
            .unwrap_or_else(|| panic!("missing operation {operation} in:\n{output}"));
        assert!(completion.contains(FIELD_NAME));
        assert!(completion.contains(FIELD_DURATION_NS));
        assert!(completion.contains(FIELD_COALESCED));
        assert!(!completion.contains(FIELD_EVENT));
    }
}

mod events {
    use std::time::Duration;

    use cachet::{Cache, CacheEntry};
    use cachet_tier::MockCache;
    use testing::tracing_logs::Capture;
    use tick::Clock;

    #[test]
    fn logs_emit_at_correct_severity_levels() {
        use cachet::CacheTier;
        futures::executor::block_on(async {
            let storage = MockCache::<String, i32>::new();
            let cache = Cache::builder(Clock::new_frozen())
                .storage(storage.clone())
                .name("cache")
                .enable_logs()
                .ttl(Duration::ZERO)
                .build();
            storage.fail_when(|_| true);
            {
                let capture = Capture::new();
                let _guard = tracing::subscriber::set_default(capture.subscriber());
                cache.get("key").await.unwrap_err();
                capture.assert_contains("ERROR");
            }
            storage.clear_failures();
            storage.insert("key".into(), CacheEntry::new(42)).await.unwrap();
            {
                let capture = Capture::new();
                let _guard = tracing::subscriber::set_default(capture.subscriber());
                assert!(cache.get("key").await.unwrap().is_none());
                capture.assert_contains("INFO");
            }
            cache.insert("key".into(), CacheEntry::new(42)).await.unwrap();
            let capture = Capture::new();
            let _guard = tracing::subscriber::set_default(capture.subscriber());
            assert!(cache.get("key").await.unwrap().is_some());
            let output = capture.output();
            let hit = output.lines().find(|line| line.contains("cache.hit")).unwrap();
            assert_eq!(hit.split_whitespace().next(), Some("DEBUG"), "{output}");
        });
    }
}
