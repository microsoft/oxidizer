// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests streaming compression with pauses, trailers, and source failures.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};

use bytesbuf::BytesView;
use bytesbuf::mem::GlobalPool;
use compressors::Resources;
use compressors::format::Format;
use futures::Stream as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::executor::block_on;
use futures::task::noop_waker;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, StatusCode};
use http_body::{Body, Frame};
use http_compression::{Compression, OriginalBody};
use http_extensions::{FakeHandler, HttpBody, HttpBodyBuilder, HttpError, HttpRequest, HttpResponse, HttpResponseBuilder, Result};
use layered::{Layer, Service};
use ohno::{ErrorLabel, Labeled as _};
use seatbelt::RecoveryInfo;

#[cfg(not(miri))]
const FORMATS: &[Format] = &[Format::Gzip, Format::Brotli, Format::Zstd, Format::Zlib];
#[cfg(miri)]
const FORMATS: &[Format] = &[Format::Brotli];

static RESOURCES: LazyLock<Resources> = LazyLock::new(|| Resources::new(GlobalPool::new()));

struct ChannelBody(UnboundedReceiver<Result<Frame<BytesView>>>);

impl Body for ChannelBody {
    type Data = BytesView;
    type Error = HttpError;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Self::Data>>>> {
        Pin::new(&mut self.get_mut().0).poll_next(cx)
    }
}

async fn streaming_response(format: Format) -> (UnboundedSender<Result<Frame<BytesView>>>, HttpResponse) {
    let builder = HttpBodyBuilder::new_fake();
    let server = Compression::server(RESOURCES.clone())
        .compress_responses(&[format])
        .layer(FakeHandler::from_fn(|request: HttpRequest| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, HeaderValue::from_static("application/x-ndjson"))
                .header(CONTENT_LENGTH, HeaderValue::from(123))
                .body(request.into_body())
                .build()
        }));
    let client = Compression::client(RESOURCES.clone()).decompress_responses(&[format]).layer(server);
    let (sender, receiver) = unbounded();
    let request = http::Request::get("https://example.com/stream")
        .body(builder.body(ChannelBody(receiver)))
        .unwrap();
    let response = client.execute(request).await.unwrap();
    assert!(response.headers().get(CONTENT_LENGTH).is_none());
    assert_eq!(response.extensions().get::<OriginalBody>().unwrap().formats(), [format]);
    assert_eq!(response.extensions().get::<OriginalBody>().unwrap().content_length(), None);
    (sender, response)
}

fn data(bytes: &[u8]) -> Frame<BytesView> {
    Frame::data(BytesView::copied_from_slice(bytes, &HttpBodyBuilder::new_fake()))
}

fn receive_burst(mut body: Pin<&mut HttpBody>, expected: &[u8]) {
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    let mut received = Vec::new();
    // Use a poll limit instead of EOF or a wall-clock timeout. A cooperative
    // compression engine can return `Pending` before the source pauses.
    for _ in 0..if cfg!(miri) { 32 } else { 1024 } {
        match body.as_mut().poll_frame(&mut cx) {
            Poll::Ready(Some(frame)) => received.extend(frame.unwrap().into_data().unwrap().to_vec()),
            Poll::Ready(None) => break,
            Poll::Pending => {}
        }
        if received.len() >= expected.len() {
            break;
        }
    }
    assert_eq!(received, expected, "the entire burst must be readable before the next one is sent");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the Brotli streaming codec exceeds the per-test Miri budget even for small bursts; native and cargo careful retain stream, frame, and trailer coverage"
)]
fn each_burst_is_decompressed_before_eof_and_trailers_survive() {
    block_on(async {
        for &format in FORMATS {
            let (sender, response) = streaming_response(format).await;
            let mut body = Box::pin(response.into_body());

            sender.unbounded_send(Ok(data(b"{\"n\":1}\n"))).unwrap();
            receive_burst(body.as_mut(), b"{\"n\":1}\n");

            sender.unbounded_send(Ok(data(b""))).unwrap();
            sender.unbounded_send(Ok(data(b"{\"n\":"))).unwrap();
            sender.unbounded_send(Ok(data(b"2}\n"))).unwrap();
            receive_burst(body.as_mut(), b"{\"n\":2}\n");

            let mut first_trailers = HeaderMap::new();
            first_trailers.insert("x-first", HeaderValue::from_static("true"));
            sender.unbounded_send(Ok(Frame::trailers(first_trailers))).unwrap();

            let mut final_trailers = HeaderMap::new();
            final_trailers.insert("x-complete", HeaderValue::from_static("true"));
            final_trailers.insert("content-digest", HeaderValue::from_static("sha-256=:Y29udGVudA==:"));
            final_trailers.insert("repr-digest", HeaderValue::from_static("sha-256=:cmVwcg==:"));
            sender.unbounded_send(Ok(Frame::trailers(final_trailers))).unwrap();
            drop(sender);

            assert!(!body.is_end_stream(), "the trailer frame is still pending for {format:?}");

            let mut seen = None;
            while let Some(frame) = std::future::poll_fn(|cx| body.as_mut().poll_frame(cx)).await {
                seen = Some(frame.unwrap().into_trailers().unwrap());
            }
            let seen = seen.unwrap();
            assert_eq!(seen.get("x-first").unwrap(), "true", "{format:?}");
            assert_eq!(seen.get("x-complete").unwrap(), "true", "{format:?}");
            assert!(seen.get("content-digest").is_none(), "{format:?}");
            assert!(seen.get("repr-digest").is_none(), "{format:?}");
            assert!(body.is_end_stream());
        }
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the Brotli streaming codec exceeds the per-test Miri budget even for small bursts; native and cargo careful retain source-error coverage"
)]
fn a_source_error_after_a_flushed_burst_keeps_its_label_and_ends_the_body() {
    block_on(async {
        for &format in FORMATS {
            let (sender, response) = streaming_response(format).await;
            let mut body = Box::pin(response.into_body());
            sender.unbounded_send(Ok(data(b"{\"n\":1}\n"))).unwrap();
            receive_burst(body.as_mut(), b"{\"n\":1}\n");

            sender
                .unbounded_send(Err(HttpError::other(
                    "producer failed",
                    RecoveryInfo::never(),
                    ErrorLabel::from_static("source_failed"),
                )))
                .unwrap();
            sender.unbounded_send(Ok(Frame::trailers(HeaderMap::new()))).unwrap();
            drop(sender);

            let error = std::future::poll_fn(|cx| body.as_mut().poll_frame(cx)).await.unwrap().unwrap_err();
            assert_eq!(error.label(), "source_failed", "{format:?}");
            assert!(std::future::poll_fn(|cx| body.as_mut().poll_frame(cx)).await.is_none());
        }
    });
}
