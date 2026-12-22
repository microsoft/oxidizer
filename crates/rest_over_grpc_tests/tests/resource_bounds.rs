// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Per-request memory bounds for HTTP bodies and streaming responses.

// Windows Miri fails in System's aligned deallocation during test harness teardown
// with alloc_tracker installed. Native Windows and Linux Miri retain these allocation checks.
#![cfg(not(all(windows, miri)))]

use std::convert::Infallible;

use alloc_tracker::{Allocator, Session};
use bytes::Bytes;
use futures::executor::block_on;
use futures::{StreamExt as _, stream};
use http::{Request, StatusCode};
use http_body::Frame;
use http_body_util::{Full, StreamBody};
use rest_over_grpc::codegen_helpers::encode_frames;
use rest_over_grpc::serving::{DEFAULT_MAX_BODY_BYTES, serve_http_fn};
use rest_over_grpc::transcoding::{HttpResponse, StreamEncoding};

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

#[expect(clippy::unwrap_used, reason = "a single thread-local span must produce one result with a peak")]
fn measure(run: impl FnOnce()) -> (u64, f64) {
    let session = Session::new().no_stdout().no_file();
    let operation = session.operation("request");
    {
        let _span = operation.measure_thread().iterations(1);
        run();
    }
    let report = session.to_report();
    let (_, result) = report.operations().next().unwrap();
    (result.total_bytes_allocated(), result.peak_outstanding_bytes().unwrap())
}

#[test]
fn single_frame_does_not_allocate_a_second_payload() {
    let allocated = |len| {
        let request = Request::new(Full::new(Bytes::from(vec![b'x'; len])));
        measure(|| {
            let response = block_on(serve_http_fn(request, |_, _, _, body| {
                assert_eq!(body.len(), len);
                std::future::ready(HttpResponse::ok_json(Vec::new()))
            }));
            assert_eq!(response.status(), StatusCode::OK);
        })
        .0
    };
    let empty = allocated(0);
    for len in [1024, DEFAULT_MAX_BODY_BYTES] {
        assert!(allocated(len) < empty + len as u64);
    }
    let frames = [Bytes::from(vec![0; DEFAULT_MAX_BODY_BYTES]), Bytes::from_static(b"x")];
    let body = StreamBody::new(stream::iter(frames.map(|data| Ok::<_, Infallible>(Frame::data(data)))));
    let mut called = false;
    let response = block_on(serve_http_fn(Request::new(body), |_, _, _, _| {
        called = true;
        std::future::ready(HttpResponse::ok_json(Vec::new()))
    }));
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!called);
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
            let (_, peak) = measure(|| {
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
            });
            peak
        };
        let short = peak(short_count);
        let long = peak(long_count);
        assert!(
            short >= f64::from(large_bytes),
            "{encoding:?}: peak did not include the large frame: {short}"
        );
        assert!(
            long <= short + f64::from(large_bytes) / 2.0,
            "{encoding:?}: peak grew from {short} to {long} bytes"
        );
    }
}
