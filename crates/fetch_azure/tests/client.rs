// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(missing_docs, reason = "test module")]

//! Integration tests for [`fetch_azure::HttpClient`].
//!
//! The tests use `fetch::fake::FakeHandler` to exercise the complete adapter
//! without network access.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use azure_core::Bytes;
use azure_core::http::headers::HeaderName;
use azure_core::http::request::{Body, Request};
use azure_core::http::{HttpClient as HttpClientTrait, Method, Url};
use azure_core::stream::{BytesStream, SeekableStream};
use fetch::fake::FakeHandler;
use fetch::{HttpClient as FetchClient, HttpResponseBuilder};
use fetch_azure::HttpClient;
use futures::io::AsyncRead;

fn request(method: Method) -> Request {
    Request::new(Url::parse("https://example.com/path").expect("valid url"), method)
}

/// Returns a handler that always uses the specified status and an empty body.
fn status_handler(status: u16) -> FakeHandler {
    FakeHandler::from_fn(move |_request| HttpResponseBuilder::new_fake().status(status).build())
}

#[test]
fn execute_request_maps_status_headers_and_body() {
    futures::executor::block_on(async {
        let handler = FakeHandler::from_fn(|_request| {
            HttpResponseBuilder::new_fake()
                .status(201u16)
                .header("x-test", "hello")
                .text("world")
                .build()
        });
        let client = HttpClient::new(FetchClient::new_fake(handler));

        let response = client.execute_request(&request(Method::Get)).await.unwrap();

        assert_eq!(response.status(), 201u16);
        assert_eq!(response.headers().get_optional_str(&HeaderName::from("x-test")), Some("hello"));

        let body = response.into_body().collect().await.unwrap();
        assert_eq!(&*body, b"world");
    });
}

#[test]
fn execute_request_forwards_method_and_bytes_body() {
    futures::executor::block_on(async {
        // The handler returns the request body only for POST requests.
        let handler = FakeHandler::from_async_fn(|request| async move {
            if request.method().as_str() != "POST" {
                return HttpResponseBuilder::new_fake().status(400u16).build();
            }

            let body = request.into_body().into_bytes().await?;
            HttpResponseBuilder::new_fake().status(200u16).bytes(body).build()
        });
        let client = HttpClient::new(FetchClient::new_fake(handler));

        let mut request = request(Method::Post);
        request.set_body(Bytes::from_static(b"payload"));

        let response = client.execute_request(&request).await.unwrap();

        assert_eq!(response.status(), 200u16);
        let body = response.into_body().collect().await.unwrap();
        assert_eq!(&*body, b"payload");
    });
}

#[test]
fn execute_request_forwards_seekable_stream_body() {
    futures::executor::block_on(async {
        let handler = FakeHandler::from_async_fn(|request| async move {
            let body = request.into_body().into_bytes().await?;
            HttpResponseBuilder::new_fake().status(200u16).bytes(body).build()
        });
        let client = HttpClient::new(FetchClient::new_fake(handler));

        let mut request = request(Method::Put);
        request.set_body(BytesStream::new(Bytes::from_static(b"streamed")));

        let response = client.execute_request(&request).await.unwrap();

        assert_eq!(response.status(), 200u16);
        let body = response.into_body().collect().await.unwrap();
        assert_eq!(&*body, b"streamed");
    });
}

#[test]
fn execute_request_forwards_request_headers() {
    futures::executor::block_on(async {
        let handler = FakeHandler::from_fn(|request| {
            let forwarded = request.headers().get("x-correlation").and_then(|value| value.to_str().ok()) == Some("abc123");
            let status = if forwarded { 200u16 } else { 400u16 };
            HttpResponseBuilder::new_fake().status(status).build()
        });
        let client = HttpClient::new(FetchClient::new_fake(handler));

        let mut request = request(Method::Get);
        request.insert_header("x-correlation", "abc123");

        let response = client.execute_request(&request).await.unwrap();

        assert_eq!(response.status(), 200u16);
    });
}

#[test]
fn execute_request_maps_all_methods() {
    futures::executor::block_on(async {
        for method in [Method::Delete, Method::Get, Method::Head, Method::Patch, Method::Post, Method::Put] {
            let expected = method.as_str();
            let handler = FakeHandler::from_fn(move |request| {
                let status = if request.method().as_str() == expected { 200u16 } else { 400u16 };
                HttpResponseBuilder::new_fake().status(status).build()
            });
            let client = HttpClient::new(FetchClient::new_fake(handler));

            let response = client.execute_request(&request(method)).await.unwrap();

            assert_eq!(response.status(), 200u16, "method {method:?} was not forwarded");
        }
    });
}

#[test]
fn execute_request_maps_transport_error() {
    futures::executor::block_on(async {
        let handler = FakeHandler::from_error_fn(|_request| fetch::HttpError::unavailable("simulated transport failure"));
        let client = HttpClient::new(FetchClient::new_fake(handler));

        let error = client.execute_request(&request(Method::Get)).await.unwrap_err();

        assert!(
            error.to_string().contains("the fetch HTTP client failed to execute the request"),
            "unexpected error: {error}"
        );
    });
}

#[test]
fn azure_http_client_converts_into_dyn_client() {
    futures::executor::block_on(async {
        let client: Arc<dyn HttpClientTrait> = HttpClient::from(FetchClient::new_fake(status_handler(202))).into();

        let response = client.execute_request(&request(Method::Get)).await.unwrap();

        assert_eq!(response.status(), 202u16);
    });
}

#[test]
fn execute_request_maps_request_build_failure() {
    futures::executor::block_on(async {
        let client = HttpClient::new(FetchClient::new_fake(status_handler(200)));

        // The `http` crate rejects this control character when `fetch` builds the
        // request. This exercises the DataConversion path.
        let mut request = request(Method::Get);
        request.insert_header("x-invalid", "bad\nvalue");

        let error = client.execute_request(&request).await.unwrap_err();

        assert!(
            error
                .to_string()
                .contains("failed to convert the Azure request into a fetch request"),
            "unexpected error: {error}"
        );
    });
}

#[test]
fn execute_request_skips_non_utf8_response_headers() {
    futures::executor::block_on(async {
        let handler = FakeHandler::from_fn(|_request| {
            let binary = fetch::HeaderValue::from_bytes(&[0xff, 0xfe]).expect("valid header value bytes");
            HttpResponseBuilder::new_fake()
                .status(200u16)
                .header("x-valid", "ok")
                .header("x-binary", binary)
                .build()
        });
        let client = HttpClient::new(FetchClient::new_fake(handler));

        let response = client.execute_request(&request(Method::Get)).await.unwrap();

        assert_eq!(response.headers().get_optional_str(&HeaderName::from("x-valid")), Some("ok"));
        assert_eq!(response.headers().get_optional_str(&HeaderName::from("x-binary")), None);
    });
}

#[test]
fn execute_request_maps_seekable_stream_read_error() {
    futures::executor::block_on(async {
        let handler = FakeHandler::from_async_fn(|request| async move {
            // Reading the body polls the stream and returns its error.
            request.into_body().into_bytes().await?;
            HttpResponseBuilder::new_fake().status(200u16).build()
        });
        let client = HttpClient::new(FetchClient::new_fake(handler));

        let mut request = request(Method::Post);
        request.set_body(Body::SeekableStream(Box::new(ErroringStream)));

        let error = client.execute_request(&request).await.unwrap_err();

        assert!(
            error_chain(&error).contains("failed to read the Azure request body"),
            "unexpected error: {error}"
        );
    });
}

#[test]
fn execute_request_maps_response_body_read_error() {
    futures::executor::block_on(async {
        let handler = FakeHandler::from_fn(|_request| {
            let body = fetch::HttpBodyBuilder::new_fake().stream(futures::stream::iter([Err(fetch::HttpError::unavailable("boom"))]));
            HttpResponseBuilder::new_fake().status(200u16).body(body).build()
        });
        let client = HttpClient::new(FetchClient::new_fake(handler));

        let response = client.execute_request(&request(Method::Get)).await.unwrap();
        let error = response.into_body().collect().await.unwrap_err();

        assert!(
            error.to_string().contains("failed to read the response body"),
            "unexpected error: {error}"
        );
    });
}

/// A [`SeekableStream`] that returns an error for each read.
#[derive(Debug, Clone)]
struct ErroringStream;

impl AsyncRead for ErroringStream {
    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buf: &mut [u8]) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Err(std::io::Error::other("boom")))
    }
}

#[async_trait]
impl SeekableStream for ErroringStream {
    async fn reset(&mut self) -> azure_core::Result<()> {
        Ok(())
    }

    fn len(&self) -> Option<u64> {
        None
    }
}

/// Joins an error and its `source` chain for assertions.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut chain = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        chain.push_str(" | ");
        chain.push_str(&cause.to_string());
        source = cause.source();
    }
    chain
}
