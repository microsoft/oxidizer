// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Per-request memory bounds for streaming responses.

// Windows Miri fails in std::alloc::System's aligned deallocation during test harness teardown
// with alloc_tracker installed. Native Windows and Linux Miri retain these allocation checks.
// Remove the guard once this target completes teardown with alloc_tracker under Windows Miri.
#![cfg(not(all(windows, miri)))]

use alloc_tracker::{Allocator, Session};
use futures::executor::block_on;
use futures::{StreamExt as _, stream};
use rest_over_grpc::codegen_helpers::encode_frames;
use rest_over_grpc::transcoding::StreamEncoding;

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

#[expect(clippy::unwrap_used, reason = "a single thread-local span must produce one result with a peak")]
fn measure_peak(run: impl FnOnce()) -> f64 {
    let session = Session::new().no_stdout().no_file();
    let operation = session.operation("request");
    {
        let _span = operation.measure_thread().iterations(1);
        run();
    }
    let report = session.to_report();
    let (_, result) = report.operations().next().unwrap();
    result.peak_outstanding_bytes().unwrap()
}

#[test]
fn encoder_peak_is_bounded_by_message_size_not_count() {
    // Keep the same 16-fold growth under Miri. In both cases, buffering the
    // long stream's smaller messages would exceed the first frame's peak.
    let (large_bytes, short_count, long_count) = if cfg!(miri) { (4096_u32, 4, 64) } else { (128 * 1024, 128, 2048) };
    let large = "x".repeat(large_bytes as usize);
    let small = "y".repeat(256);
    for encoding in [StreamEncoding::JsonArray, StreamEncoding::NdJson, StreamEncoding::Sse] {
        let peak = |count| {
            let items = (0..count).map(|i| Ok(if i == 0 { large.as_str() } else { small.as_str() }));
            measure_peak(|| {
                block_on(async {
                    let mut frames = std::pin::pin!(encode_frames(stream::iter(items), encoding));
                    for _ in 0..count {
                        drop(frames.next().await.unwrap().unwrap());
                    }
                    if encoding == StreamEncoding::JsonArray {
                        assert_eq!(frames.next().await.unwrap().unwrap(), b"]");
                    }
                    assert!(frames.next().await.is_none());
                });
            })
        };
        let short = peak(short_count);
        let long = peak(long_count);
        assert!(
            short >= f64::from(large_bytes),
            "{encoding:?}: peak did not include the large frame: {short}"
        );
        // Half a message allows for allocator and framing variation. Buffering the
        // additional small messages would cost over three large messages in either workload.
        assert!(
            long <= short + f64::from(large_bytes) / 2.0,
            "{encoding:?}: peak grew from {short} to {long} bytes"
        );
    }
}
