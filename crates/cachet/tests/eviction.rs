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

use cachet::{Cache, CacheEntry};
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
        .memory_with(|builder| {
            builder
                .max_capacity(2)
                .eviction_policy(cachet_memory::policy::EvictionPolicy::lru())
                .with_eviction_telemetry()
                .on_eviction(move |_key, _value, cause| {
                    if cause == cachet_memory::RemovalCause::Size {
                        let _ = evicted.send(());
                    }
                })
        })
        .build();

    // A fixed churn exceeds Moka's pending-operation flush boundary and deterministically invokes
    // its listener through ordinary cache operations, without relying on elapsed wall-clock time.
    for i in 0..128_i32 {
        cache.insert(format!("k{i}"), CacheEntry::new(i)).await.unwrap();
    }

    // Moka's listener runs on its maintenance worker. The user-facing listener is invoked by
    // the same callback dispatch as cachet's removal observer, so receiving here proves that
    // callback completed without exposing Moka's private maintenance control.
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
