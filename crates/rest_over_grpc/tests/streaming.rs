// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the server-streaming response encoders.

#![cfg(not(miri))] // the tokio runtime is unsupported under Miri.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use futures_util::{Stream, StreamExt as _, stream};
use rest_over_grpc::codegen_helpers::{StreamEncoding, encode_frames, map_stream_status};
use rest_over_grpc::handling::{Code, ResponseStream, Status};
use rest_over_grpc::transcoding::{HttpResponse, StreamingResponse, TranscodeResponse};
use serde::Serialize;

#[derive(Debug, Serialize)]
struct Msg {
    n: u32,
}

/// A type whose `Serialize` impl always fails, exercising the mid-stream
/// serialization-error path.
struct BadMsg;

impl Serialize for BadMsg {
    fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("intentional serialize failure"))
    }
}

fn ok_stream(ns: &[u32]) -> impl Stream<Item = Result<Msg, Status>> {
    let items: Vec<Result<Msg, Status>> = ns.iter().map(|&n| Ok(Msg { n })).collect();
    stream::iter(items)
}

async fn collect(ns: &[u32], encoding: StreamEncoding) -> String {
    let frames: Vec<Vec<u8>> = encode_frames(ok_stream(ns), encoding).map(|f| f.expect("frame")).collect().await;
    String::from_utf8(frames.concat()).expect("utf8")
}

#[tokio::test]
async fn json_array_encodes_all_messages() {
    assert_eq!(collect(&[1, 2, 3], StreamEncoding::JsonArray).await, r#"[{"n":1},{"n":2},{"n":3}]"#);
}

#[tokio::test]
async fn json_array_empty_stream_is_empty_array() {
    assert_eq!(collect(&[], StreamEncoding::JsonArray).await, "[]");
}

#[tokio::test]
async fn ndjson_encodes_one_object_per_line() {
    assert_eq!(collect(&[1, 2], StreamEncoding::NdJson).await, "{\"n\":1}\n{\"n\":2}\n");
}

#[tokio::test]
async fn ndjson_empty_stream_is_empty() {
    assert_eq!(collect(&[], StreamEncoding::NdJson).await, "");
}

#[tokio::test]
async fn sse_wraps_each_message_in_a_data_frame() {
    assert_eq!(collect(&[7], StreamEncoding::Sse).await, "data: {\"n\":7}\n\n");
}

#[tokio::test]
async fn frames_concatenate_to_the_collected_body() {
    let frames: Vec<Vec<u8>> = encode_frames(ok_stream(&[1, 2]), StreamEncoding::JsonArray)
        .map(|f| f.expect("frame"))
        .collect()
        .await;
    let joined: Vec<u8> = frames.concat();
    assert_eq!(String::from_utf8(joined).expect("utf8"), r#"[{"n":1},{"n":2}]"#);
}

#[tokio::test]
async fn error_in_stream_is_propagated() {
    let items = stream::iter(vec![Ok(Msg { n: 1 }), Err(Status::internal("boom"))]);
    let results: Vec<Result<Vec<u8>, Status>> = encode_frames(items, StreamEncoding::JsonArray).collect().await;
    let err = results.into_iter().find_map(Result::err).expect("propagates");
    assert_eq!(err.message(), "boom");
}

#[test]
fn content_types_match_encodings() {
    assert_eq!(StreamEncoding::default(), StreamEncoding::JsonArray);
    assert_eq!(StreamEncoding::JsonArray.content_type(), "application/json");
    assert_eq!(StreamEncoding::NdJson.content_type(), "application/x-ndjson");
    assert_eq!(StreamEncoding::Sse.content_type(), "text/event-stream");
}

#[test]
fn from_accept_negotiates_the_encoding() {
    assert_eq!(StreamEncoding::from_accept("text/event-stream"), StreamEncoding::Sse);
    assert_eq!(StreamEncoding::from_accept("application/x-ndjson"), StreamEncoding::NdJson);
    assert_eq!(StreamEncoding::from_accept("application/jsonl"), StreamEncoding::NdJson);
    assert_eq!(StreamEncoding::from_accept("application/json"), StreamEncoding::JsonArray);
    assert_eq!(StreamEncoding::from_accept("*/*"), StreamEncoding::JsonArray);
    assert_eq!(StreamEncoding::from_accept(""), StreamEncoding::JsonArray);
    assert_eq!(
        StreamEncoding::from_accept("application/json, text/event-stream;q=0.9"),
        StreamEncoding::JsonArray
    );
    assert_eq!(
        StreamEncoding::from_accept("text/event-stream ; charset=utf-8"),
        StreamEncoding::Sse
    );
}

#[test]
fn from_accept_values_considers_all_header_lines() {
    let mut headers = http::HeaderMap::new();
    headers.append(http::header::ACCEPT, "application/json;q=0.1".parse().unwrap());
    headers.append(http::header::ACCEPT, "text/event-stream;q=1".parse().unwrap());
    let encoding = StreamEncoding::from_accept_values(headers.get_all(http::header::ACCEPT).iter().filter_map(|value| value.to_str().ok()));
    assert_eq!(encoding, StreamEncoding::Sse);
}

#[tokio::test]
async fn frame_reservation_adapts_to_steady_and_spiky_messages() {
    let payloads = [
        "a".repeat(8192),
        "b".repeat(8192),
        "c".repeat(256 * 1024),
        "d".repeat(8192),
        "e".repeat(8192),
    ];
    let frames: Vec<Vec<u8>> = encode_frames(stream::iter(payloads.iter().map(Ok::<_, Status>)), StreamEncoding::NdJson)
        .map(|frame| frame.unwrap())
        .collect()
        .await;

    assert!(
        frames[1].capacity() >= frames[0].len(),
        "second steady frame reuses the measured size"
    );
    assert!(frames[3].capacity() < 128 * 1024, "spike does not retain its full reservation");
    assert!(frames[4].capacity() >= frames[3].len(), "steady size is recovered after a spike");
    for (frame, payload) in frames.iter().zip(&payloads) {
        assert_eq!(serde_json::from_slice::<String>(frame.trim_ascii_end()).unwrap(), *payload);
    }
}

#[tokio::test]
async fn serialization_failure_is_reported_as_internal() {
    let items = stream::iter(vec![Ok(BadMsg)]);
    let results: Vec<Result<Vec<u8>, Status>> = encode_frames(items, StreamEncoding::JsonArray).collect().await;
    let err = results.into_iter().find_map(Result::err).expect("serialize fails");
    assert_eq!(err.code(), Code::Internal);
}

struct FakeStatus(String);

fn convert_fake(status: FakeStatus) -> Status {
    Status::new(Code::Internal, status.0)
}

struct FakeResponse<T>(T);

impl<T> FakeResponse<T> {
    fn into_inner(self) -> T {
        self.0
    }
}

struct FakeService {
    ok: bool,
}

impl FakeService {
    async fn stream_things(
        &self,
        start: u32,
    ) -> Result<FakeResponse<impl Stream<Item = Result<u32, FakeStatus>> + Send + 'static>, FakeStatus> {
        core::future::ready(()).await;
        if self.ok {
            Ok(FakeResponse(stream::iter(vec![Ok(start), Err(FakeStatus("mid".to_owned()))])))
        } else {
            Err(FakeStatus("init".to_owned()))
        }
    }
}

async fn bridge_call(service: &FakeService, start: u32) -> Result<ResponseStream<u32>, Status> {
    let stream = service
        .stream_things(start)
        .await
        .map(FakeResponse::into_inner)
        .map_err(convert_fake)?;
    Ok(Box::pin(map_stream_status(stream, convert_fake)))
}

#[tokio::test]
async fn bridge_streams_success_and_converts_item_errors() {
    let service = FakeService { ok: true };
    let stream = bridge_call(&service, 5).await.expect("initiation succeeds");
    let out: Vec<Result<u32, Status>> = stream.collect().await;
    assert_eq!(out.len(), 2);
    assert_eq!(*out[0].as_ref().expect("first item"), 5);
    let err = out[1].as_ref().expect_err("second item is an error");
    assert_eq!(err.code(), Code::Internal);
    assert_eq!(err.message(), "mid");
}

#[tokio::test]
async fn bridge_surfaces_initiation_error_as_status() {
    let service = FakeService { ok: false };
    let Err(err) = bridge_call(&service, 0).await else {
        panic!("initiation should fail");
    };
    assert_eq!(err.message(), "init");
}

#[test]
fn bridge_future_is_send() {
    fn assert_send<T: Send>(_: &T) {}
    let service = FakeService { ok: true };
    assert_send(&bridge_call(&service, 1));
}

#[tokio::test]
async fn custom_frames_stop_polling_after_the_first_error() {
    for use_parts in [false, true] {
        let error = Status::internal("disconnected").with_detail(serde_json::json!({"frame": 2}));
        let mut source = [Ok(b"a\n".to_vec()), Err(error.clone()), Ok(b"b\n".to_vec())].into_iter();
        let polls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&polls);
        let frames = stream::poll_fn(move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
            Poll::Ready(source.next())
        });
        let response = StreamingResponse::new(http::HeaderValue::from_static("application/x-ndjson"), frames);
        let mut frames = if use_parts {
            response.into_parts().2
        } else {
            response.into_frames()
        };

        assert_eq!(frames.next().await, Some(Ok(b"a\n".to_vec())));
        assert_eq!(frames.next().await, Some(Err(error)));
        assert!(frames.next().await.is_none());
        assert_eq!(polls.load(Ordering::Relaxed), 2);
    }
}

#[tokio::test]
async fn custom_frames_pass_through_unchanged_until_eof() {
    let frames = [Ok(b"a\n".to_vec()), Ok(b"b\n".to_vec())];
    let response = StreamingResponse::new(http::HeaderValue::from_static("application/x-ndjson"), stream::iter(frames.clone()));
    assert_eq!(response.into_frames().collect::<Vec<_>>().await, frames);
}

#[tokio::test]
async fn streaming_response_encodes_ndjson_frames_lazily() {
    let items = stream::iter(vec![Ok::<_, Status>(Msg { n: 1 }), Ok(Msg { n: 2 })]);
    let response = StreamingResponse::encode(items, StreamEncoding::NdJson);
    assert_eq!(response.content_type(), "application/x-ndjson");
    let frames: Vec<Vec<u8>> = response.into_frames().map(|frame| frame.expect("frame")).collect().await;
    assert_eq!(String::from_utf8(frames.concat()).expect("utf8"), "{\"n\":1}\n{\"n\":2}\n");
}

#[tokio::test]
async fn streaming_response_applies_response_body_mapping() {
    let items = stream::iter(vec![Ok::<_, Status>(Msg { n: 7 })]);
    let response = StreamingResponse::encode_response(
        items,
        StreamEncoding::JsonArray,
        rest_over_grpc::codegen_helpers::ResponseBodyKind::Field { name: "n", default: "0" },
    );
    let frames: Vec<Vec<u8>> = response.into_frames().map(|frame| frame.expect("frame")).collect().await;
    assert_eq!(frames.concat(), b"[7]");
}

#[test]
fn streaming_response_merges_response_headers() {
    let mut response = StreamingResponse::new(
        http::HeaderValue::from_static("application/json"),
        stream::empty::<Result<Vec<u8>, Status>>(),
    );
    let mut headers = http::HeaderMap::new();
    _ = headers.insert("x-trace", "abc".parse().expect("valid header value"));
    response.merge_headers(headers);
    assert_eq!(response.headers().get("x-trace").expect("header present"), "abc");
}

#[test]
fn transcode_response_from_conversions_pick_the_variant() {
    let unary: TranscodeResponse = HttpResponse::ok_json(b"{}".to_vec()).into();
    assert!(matches!(unary, TranscodeResponse::Unary(_)));

    let empty = stream::iter(Vec::<Result<Msg, Status>>::new());
    let streaming: TranscodeResponse = StreamingResponse::encode(empty, StreamEncoding::JsonArray).into();
    assert!(matches!(streaming, TranscodeResponse::Streaming(_)));
}

#[cfg(any(feature = "serving", feature = "axum"))]
mod backpressure {
    use std::pin::Pin;
    use std::task::{Context, Waker};

    use bytes::Bytes;
    use http_body::Body;

    use super::*;

    fn check_first_frame<B: Body<Data = Bytes> + Unpin>(adapt: impl FnOnce(StreamingResponse) -> B) {
        let polls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&polls);
        let producer = stream::poll_fn(move |_| {
            if counter.fetch_add(1, Ordering::Relaxed) == 0 {
                Poll::Ready(Some(Ok(Msg { n: 1 })))
            } else {
                Poll::Pending
            }
        });
        let mut body = adapt(StreamingResponse::encode(producer, StreamEncoding::NdJson));
        assert_eq!(polls.load(Ordering::Relaxed), 0, "no demand before the first body poll");

        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            matches!(
                Pin::new(&mut body).poll_frame(&mut cx),
                Poll::Ready(Some(Ok(frame))) if frame.data_ref().is_some_and(|data| data.as_ref() == b"{\"n\":1}\n")
            ),
            "the first frame must not wait for a second message"
        );
        assert_eq!(polls.load(Ordering::Relaxed), 1, "the adapter must not prefetch");
        assert_eq!(Arc::strong_count(&polls), 2, "the producer is still live");
        drop(body);
        assert_eq!(Arc::strong_count(&polls), 1, "dropping the body cancels the producer");
    }

    #[cfg(feature = "serving")]
    #[test]
    fn http_delivers_one_frame_and_cancels_on_drop() {
        use futures_util::FutureExt as _;
        use http_body_util::Empty;
        use rest_over_grpc::serving::serve_http_fn;

        check_first_frame(|response| {
            let request = http::Request::new(Empty::<Bytes>::new());
            serve_http_fn(request, |_, _, _, _| std::future::ready(response))
                .now_or_never()
                .unwrap()
                .into_body()
        });
    }

    #[cfg(feature = "axum")]
    #[test]
    fn axum_delivers_one_frame_and_cancels_on_drop() {
        use axum_core::response::IntoResponse as _;

        check_first_frame(|response| response.into_response().into_body());
    }
}
