// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for eviction telemetry emitted by the in-memory tier's
//! eviction listener.

#![cfg(feature = "memory")]

// The capture bridge asserts the subscriber was installed at process start, so install it
// here. Integration binaries do not run the crate-root `#[cfg(test)]` initialization. See
// docs/tracing-tests.md.
testing::init_tracing!();

use std::sync::mpsc;

use cachet::{Cache, CacheEntry, CacheEventHandler, CacheOperationEvent, CacheTierEvent};
use serial_test::serial;
use testing::tracing_logs::write_to_stdout_and_buffer;
use tick::Clock;

/// Inserting past the configured `max_capacity` of the underlying moka cache
/// must eventually emit a `cache.eviction` event for the size-based removals.
#[cfg_attr(
    all(miri, windows),
    ignore = "Tokio multi-thread runtime initialization opens Windows IOCP; native and cargo careful runs cover Moka eviction callbacks"
)]
#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn memory_size_eviction_wires_telemetry_callback() {
    /// Signals when the cache reports a standalone eviction event.
    struct EvictionSignal(mpsc::Sender<()>);

    impl CacheEventHandler for EvictionSignal {
        fn on_tier_event(&self, event: &CacheTierEvent<'_>) {
            if event.outcome == cachet::telemetry::attributes::EVENT_EVICTION {
                let _ = self.0.send(());
            }
        }

        fn on_operation_complete(&self, _: &CacheOperationEvent<'_>) {}
    }

    // moka runs the eviction listener on its own background task / worker thread,
    // so a thread-local subscriber (`set_default`) won't see those events. The
    // global capture bridge routes every thread's events into one buffer; this
    // test owns its own test binary, so process-global capture is safe here.
    let capture = write_to_stdout_and_buffer();
    let (evicted, eviction) = mpsc::channel();

    let clock = Clock::new_tokio();
    let cache: Cache<String, i32> = Cache::builder::<String, i32>(clock)
        .name("eviction-test")
        .enable_logs()
        .event_handler(EvictionSignal(evicted))
        .memory_with(|builder| {
            builder
                .max_capacity(2)
                .eviction_policy(cachet_memory::policy::EvictionPolicy::lru())
                .with_eviction_telemetry()
        })
        .build();

    // A fixed churn exceeds Moka's pending-operation flush boundary and deterministically invokes
    // its listener through ordinary cache operations, without relying on elapsed wall-clock time.
    for i in 0..128_i32 {
        cache.insert(format!("k{i}"), CacheEntry::new(i)).await.unwrap();
    }

    // `record_eviction` emits the tracing event inline before invoking
    // `CacheEventHandler::on_tier_event`, so receiving the signal guarantees the log snapshot
    // contains the eviction event.
    testing::recv_with_watchdog(&eviction).unwrap();
    assert!(
        capture
            .snapshot()
            .iter()
            .any(|line| line.contains(cachet::telemetry::attributes::EVENT_EVICTION)),
        "the cachet removal observer must emit `{}`; captured output:\n{}",
        cachet::telemetry::attributes::EVENT_EVICTION,
        capture.snapshot().join("\n")
    );
}
