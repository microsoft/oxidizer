// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Logging telemetry through public APIs.

#![cfg(test)]

testing::init_tracing!();

mod telemetry_attributes {
    use cachet::telemetry::attributes::{
        EVENT_HIT, EVENT_INSERTED, EVENT_MISS, FIELD_COALESCED, FIELD_DURATION_NS, FIELD_EVENT, FIELD_NAME, FIELD_OPERATION,
    };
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
        let event_field = format!("{FIELD_EVENT}=\"{event}\"");
        let tier = lines
            .iter()
            .copied()
            .find(|line| line.split_whitespace().any(|field| field == event_field))
            .unwrap_or_else(|| panic!("missing tier event {event} in:\n{output}"));
        let tier_fields = tier.split_whitespace().collect::<Vec<_>>();
        let name_field = format!("{FIELD_NAME}=\"behavioral-telemetry\"");
        // The frozen clock and omitted stampede protection make duration zero and coalescing false.
        let duration_field = format!("{FIELD_DURATION_NS}=0");
        assert!(tier_fields.contains(&name_field.as_str()), "{tier}");
        assert!(tier_fields.contains(&duration_field.as_str()), "{tier}");
        let operation_prefix = format!("{FIELD_OPERATION}=");
        assert!(!tier_fields.iter().any(|field| field.starts_with(&operation_prefix)), "{tier}");

        let operation_field = format!("{FIELD_OPERATION}=\"{operation}\"");
        let completion = lines
            .iter()
            .copied()
            .find(|line| line.split_whitespace().any(|field| field == operation_field))
            .unwrap_or_else(|| panic!("missing operation {operation} in:\n{output}"));
        let completion_fields = completion.split_whitespace().collect::<Vec<_>>();
        assert!(completion_fields.contains(&name_field.as_str()), "{completion}");
        assert!(completion_fields.contains(&duration_field.as_str()), "{completion}");
        let coalesced_field = format!("{FIELD_COALESCED}=false");
        assert!(completion_fields.contains(&coalesced_field.as_str()), "{completion}");
        let event_prefix = format!("{FIELD_EVENT}=");
        assert!(
            !completion_fields.iter().any(|field| field.starts_with(&event_prefix)),
            "{completion}"
        );
    }
}

mod events {
    use std::time::Duration;

    use cachet::telemetry::attributes::{EVENT_EXPIRED, EVENT_GET_ERROR, EVENT_HIT, FIELD_EVENT};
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
                let output = capture.output();
                let expected = format!("{FIELD_EVENT}=\"{EVENT_GET_ERROR}\"");
                let error = output
                    .lines()
                    .find(|line| line.split_whitespace().any(|field| field == expected))
                    .unwrap();
                assert_eq!(error.split_whitespace().next(), Some("ERROR"), "{output}");
            }
            storage.clear_failures();
            storage.insert("key".into(), CacheEntry::new(42)).await.unwrap();
            {
                let capture = Capture::new();
                let _guard = tracing::subscriber::set_default(capture.subscriber());
                assert!(cache.get("key").await.unwrap().is_none());
                let output = capture.output();
                let expected = format!("{FIELD_EVENT}=\"{EVENT_EXPIRED}\"");
                let expired = output
                    .lines()
                    .find(|line| line.split_whitespace().any(|field| field == expected))
                    .unwrap();
                assert_eq!(expired.split_whitespace().next(), Some("INFO"), "{output}");
            }
            cache.insert("key".into(), CacheEntry::new(42)).await.unwrap();
            let capture = Capture::new();
            let _guard = tracing::subscriber::set_default(capture.subscriber());
            assert!(cache.get("key").await.unwrap().is_some());
            let output = capture.output();
            let expected = format!("{FIELD_EVENT}=\"{EVENT_HIT}\"");
            let hit = output
                .lines()
                .find(|line| line.split_whitespace().any(|field| field == expected))
                .unwrap();
            assert_eq!(hit.split_whitespace().next(), Some("DEBUG"), "{output}");
        });
    }
}
