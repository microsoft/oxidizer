// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Per-request memory bounds for the generated dispatch and HTTP paths.

// Windows Miri fails in System's aligned deallocation during test harness teardown
// with alloc_tracker installed. Native Windows and Linux Miri retain these allocation checks.
#![cfg(not(all(windows, miri)))]

use std::convert::Infallible;

use alloc_tracker::{Allocator, Session};
use bytes::Bytes;
use futures::executor::block_on;
use futures::{StreamExt as _, stream};
use http::{HeaderMap, Request, StatusCode};
use http_body::Frame;
use http_body_util::{Full, StreamBody};
use rest_over_grpc::codegen_helpers::encode_frames;
use rest_over_grpc::serving::{DEFAULT_MAX_BODY_BYTES, serve_http, serve_http_fn};
use rest_over_grpc::transcoding::{HttpResponse, StreamEncoding, Transcode};
use rest_over_grpc_tests::custom::{InMemoryLibrary, Transcoder};
use rest_over_grpc_tests::tonic_bridge::greeter::__rest_over_grpc_bridge_Greeter::GreeterRestBridge;
use rest_over_grpc_tests::tonic_bridge::{self, GreeterService};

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
    let large = "x".repeat(128 * 1024);
    for encoding in [StreamEncoding::JsonArray, StreamEncoding::NdJson, StreamEncoding::Sse] {
        let peak = |count| {
            let items = (0..count).map(|i| Ok(if i == 0 { large.as_str() } else { "small" }));
            let mut reserved = None;
            let (_, peak) = measure(|| {
                block_on(async {
                    let mut frames = std::pin::pin!(encode_frames(stream::iter(items), encoding));
                    for i in 0..count {
                        let frame = frames.next().await.unwrap().unwrap();
                        if i == 1 {
                            reserved = Some(frame.capacity());
                        }
                    }
                    if encoding == StreamEncoding::JsonArray {
                        assert_eq!(frames.next().await.unwrap().unwrap(), b"]");
                    }
                    assert!(frames.next().await.is_none());
                });
            });
            if count > 1 {
                assert!(reserved.unwrap() <= 65_536);
            }
            eprintln!("{encoding:?} count={count} peak={peak} next={reserved:?}");
            peak
        };
        assert!(peak(1) >= 131_072.0);
        let short = peak(128);
        assert!(peak(2048) <= short + 65_536.0);
    }
}

#[test]
fn constructing_dispatch_futures_does_not_allocate() {
    fn check(service: &impl Transcode) {
        let headers = HeaderMap::new();
        let request = Request::new(Full::new(Bytes::new()));
        let (allocated, _) = measure(|| {
            drop(std::hint::black_box(service.transcode("GET", "/", headers, b"")));
            drop(std::hint::black_box(serve_http(request, service)));
        });
        assert_eq!(allocated, 0);
    }
    check(&tonic_bridge::Transcoder::new(GreeterRestBridge::externally_authenticated(
        GreeterService,
    )));
    check(&Transcoder::new(InMemoryLibrary));
}

#[test]
#[ignore = "future layout depends on the compiler and target; run manually on a consistent toolchain"]
fn dispatch_future_layout() {
    fn check(service: &impl Transcode) {
        let direct = size_of_val(&service.transcode("GET", "/", HeaderMap::new(), b""));
        let adapted = size_of_val(&serve_http(Request::new(Full::new(Bytes::new())), service));
        assert!(direct <= 2048 && adapted <= 4096, "direct={direct}, adapted={adapted}");
    }
    check(&tonic_bridge::Transcoder::new(GreeterRestBridge::externally_authenticated(
        GreeterService,
    )));
    check(&Transcoder::new(InMemoryLibrary));
}
