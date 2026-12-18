// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Demand and cancellation at the HTTP body boundary.

#![cfg(any(feature = "serving", feature = "axum"))]

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use bytes::Bytes;
use futures_util::stream;
use http_body::Body;
use rest_over_grpc::transcoding::{StreamEncoding, StreamingResponse};

fn check_first_frame<B: Body<Data = Bytes> + Unpin>(adapt: impl FnOnce(StreamingResponse) -> B) {
    let polls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&polls);
    let producer = stream::poll_fn(move |_| {
        if counter.fetch_add(1, Ordering::Relaxed) == 0 {
            Poll::Ready(Some(Ok(serde_json::json!({"n": 1}))))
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
