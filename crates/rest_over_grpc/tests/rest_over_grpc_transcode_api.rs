// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for default and shared transcoders.

use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use futures::executor::block_on;
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use rest_over_grpc::handling::Status;
use rest_over_grpc::transcoding::{HttpResponse, StreamEncoding, StreamingResponse, Transcode, TranscodeResponse};

struct Routes;

impl Transcode for Routes {
    fn try_transcode(
        &self,
        _method: &str,
        target: &str,
        _headers: HeaderMap,
        _body: &[u8],
    ) -> impl Future<Output = Option<TranscodeResponse>> + Send {
        ready((target == "/stream").then(|| StreamingResponse::encode(stream::iter([Ok(1_u32)]), StreamEncoding::JsonArray).into()))
    }
}

#[test]
fn arc_forwards_try_transcode() {
    let transcoder = Arc::new(Routes);
    assert!(block_on(transcoder.try_transcode("GET", "/missing", HeaderMap::new(), b"")).is_none());
    assert!(matches!(
        block_on(transcoder.try_transcode("GET", "/stream", HeaderMap::new(), b"")),
        Some(TranscodeResponse::Streaming(_))
    ));
}

#[test]
fn transcode_answers_unmatched_route_with_a_404() {
    let response = block_on(Routes.transcode("GET", "/missing", HeaderMap::new(), b""));
    let TranscodeResponse::Unary(response) = response else {
        panic!("a route miss must return a buffered response");
    };
    assert_eq!(response, HttpResponse::not_found());
    assert_eq!(response.status(), http::StatusCode::NOT_FOUND);
}

#[test]
fn transcode_forwards_a_matched_streaming_response() {
    let response = block_on(Routes.transcode("GET", "/stream", HeaderMap::new(), b""));
    let TranscodeResponse::Streaming(response) = response else {
        panic!("a matched stream must stay streaming");
    };
    let bytes = block_on(response.into_frames().try_concat()).unwrap();
    assert_eq!(bytes, b"[1]");
}

#[test]
fn custom_frames_drop_the_producer_at_eof() {
    // Polls are serial; the counter records calls without publishing other state.
    let polls = Arc::new(AtomicUsize::new(0));
    let producer = Arc::clone(&polls);
    let frames = stream::poll_fn(move |_| {
        assert_eq!(producer.fetch_add(1, Ordering::Relaxed), 0, "polled after EOF");
        Poll::Ready(None)
    });
    let mut frames = StreamingResponse::new(HeaderValue::from_static("application/x-ndjson"), frames).into_frames();
    assert!(block_on(frames.next()).is_none());
    assert_eq!(
        Arc::strong_count(&polls),
        1,
        "EOF must release the producer before the adapter is dropped"
    );
    assert!(block_on(frames.next()).is_none());
    assert_eq!(polls.load(Ordering::Relaxed), 1);
}

#[test]
fn custom_frames_stop_polling_after_the_first_error() {
    for use_parts in [false, true] {
        let error = Status::internal("disconnected").with_detail(serde_json::json!({"frame": 2}));
        let mut source = [Ok(b"a\n".to_vec()), Err(error.clone()), Ok(b"b\n".to_vec())].into_iter();
        // The executor polls and reads this tally serially; it does not synchronize other state.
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

        assert_eq!(block_on(frames.next()), Some(Ok(b"a\n".to_vec())));
        assert_eq!(block_on(frames.next()), Some(Err(error)));
        assert_eq!(Arc::strong_count(&polls), 1, "the failed producer must be dropped immediately");
        assert!(block_on(frames.next()).is_none());
        assert_eq!(polls.load(Ordering::Relaxed), 2);
    }
}

struct CustomFallback;

impl Transcode for CustomFallback {
    fn try_transcode(
        &self,
        method: &str,
        target: &str,
        headers: HeaderMap,
        body: &[u8],
    ) -> impl Future<Output = Option<TranscodeResponse>> + Send {
        Routes.try_transcode(method, target, headers, body)
    }

    async fn transcode(&self, method: &str, target: &str, headers: HeaderMap, body: &[u8]) -> TranscodeResponse {
        self.try_transcode(method, target, headers, body).await.unwrap_or_else(|| {
            HttpResponse::json(StatusCode::NOT_FOUND, br#"{"error":"custom miss"}"#.to_vec())
                .with_header(HeaderName::from_static("x-fallback"), HeaderValue::from_static("custom"))
                .into()
        })
    }
}

#[test]
fn arc_preserves_custom_transcode_fallback() {
    let shared = Arc::new(CustomFallback);
    let TranscodeResponse::Unary(response) = block_on(shared.transcode("GET", "/missing", HeaderMap::new(), b"")) else {
        panic!("the custom fallback is a unary response");
    };
    assert_eq!(response.headers()["x-fallback"], "custom");
}

#[cfg(feature = "serving")]
#[test]
fn arc_preserves_custom_transcode_fallback_when_serving() {
    use http::Request;
    use http_body_util::{BodyExt as _, Empty};
    use rest_over_grpc::serving::serve_http;

    fn check_miss(transcoder: &impl Transcode) {
        assert!(block_on(transcoder.try_transcode("GET", "/missing", HeaderMap::new(), b"")).is_none());
        let request = Request::get("/missing").body(Empty::<bytes::Bytes>::new()).unwrap();
        let response = block_on(serve_http(request, transcoder));
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.headers()["x-fallback"], "custom");
        assert_eq!(
            block_on(response.into_body().collect()).unwrap().to_bytes().as_ref(),
            br#"{"error":"custom miss"}"#
        );
    }

    let shared = Arc::new(CustomFallback);
    check_miss(shared.as_ref());
    check_miss(&shared);
}
