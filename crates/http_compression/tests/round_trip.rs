// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests each HTTP body transformation.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::num::NonZeroU64;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use bytesbuf::BytesView;
use bytesbuf::mem::GlobalPool;
use compressors::format::Format;
use compressors::{CompressionStream, CompressorBuilder, DecompressorLimits, Level, Resources};
use futures::StreamExt as _;
use futures::executor::block_on;
use http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, RANGE, TRANSFER_ENCODING, VARY};
use http::{HeaderValue, StatusCode};
use http_compression::{Client, Compression, CompressionLayer, OriginalBody, Server, UnsupportedCompression};
use http_extensions::{FakeHandler, HttpBodyBuilder, HttpBodyOptions, HttpRequest, HttpResponse, HttpResponseBuilder, Result};
use layered::{Layer, Service};
use ohno::{ErrorExt as _, Labeled as _};

const URL: &str = "https://example.com/resource";

static RESOURCES: LazyLock<Resources> = LazyLock::new(|| Resources::new(GlobalPool::new()));

/// Compresses well so each transformation has a visible effect.
fn portable_formats(formats: &[Format]) -> impl Iterator<Item = Format> + '_ {
    formats.iter().copied().filter(|format| !cfg!(miri) || *format == Format::Brotli)
}

fn payload() -> String {
    "the quick brown fox jumps over the lazy dog. ".repeat(if cfg!(miri) { 1 } else { 64 })
}

fn builder() -> HttpBodyBuilder {
    HttpBodyBuilder::new_fake()
}

fn compress(format: Format, data: &[u8]) -> BytesView {
    compressors::format::compress(format, data, &RESOURCES).unwrap()
}

fn client() -> CompressionLayer<Client> {
    Compression::client(RESOURCES.clone())
}

fn server() -> CompressionLayer<Server> {
    Compression::server(RESOURCES.clone())
}

fn request(body: BytesView, format_token: Option<&'static str>) -> HttpRequest {
    let mut request = http::Request::post(URL).body(builder().bytes(body)).unwrap();

    if let Some(format_token) = format_token {
        request
            .headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static(format_token));
    }

    request
}

fn bytes(text: &str) -> BytesView {
    BytesView::copied_from_slice(text.as_bytes(), &builder())
}

/// Returns the request body as the response body.
fn echo() -> FakeHandler {
    FakeHandler::from_async_fn(|request: HttpRequest| async move {
        let body = request.into_body().into_bytes().await?;

        HttpResponseBuilder::new_fake().status(StatusCode::OK).bytes(body).build()
    })
}

/// Returns a fixed response.
fn responds_with(response: impl Fn() -> Result<HttpResponse> + Send + Sync + 'static) -> FakeHandler {
    FakeHandler::from_fn(move |_| response())
}

// Client: response decompression

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn buffered_decompression_returns_a_streaming_body() {
    block_on(async {
        let expected = payload();
        let compressed = compress(Format::Gzip, expected.as_bytes());
        let handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(move || {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                .bytes(compressed.clone())
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert!(response.body().try_clone().is_none());
        assert_eq!(response.body().content_length(), None);
        let bytes = response.into_body().into_bytes().await.unwrap();
        assert_eq!(bytes.to_vec(), expected.as_bytes());
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
fn buffered_compression_returns_a_buffered_body() {
    block_on(async {
        let expected = payload();
        let handler = server().compress_responses(&[Format::Gzip]).layer(echo());
        let mut input = request(bytes(&expected), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        let length = response.headers().get(CONTENT_LENGTH).unwrap().clone();
        let wire = BytesView::try_from(response.into_body()).unwrap();
        assert_eq!(length, HeaderValue::from(wire.len()));
        assert_eq!(
            compressors::gzip::decompress(wire, &RESOURCES).unwrap().to_vec(),
            expected.as_bytes()
        );
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
fn large_buffered_compression_uses_a_streaming_body() {
    block_on(async {
        let expected = vec![b'x'; 64 * 1024 + 1];
        let body = BytesView::copied_from_slice(&expected, &builder());
        let handler = server().compress_responses(&[Format::Gzip]).layer(echo());
        let mut input = request(body, None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert!(response.headers().get(CONTENT_LENGTH).is_none());
        assert!(response.body().try_clone().is_none());
        let wire = response.into_body().into_bytes().await.unwrap();
        assert_eq!(compressors::gzip::decompress(wire, &RESOURCES).unwrap().to_vec(), expected);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn compression_adds_buffered_length_and_decompression_remains_streamed() {
    block_on(async {
        let expected = payload();
        for decompress in [false, true] {
            let response_bytes = if decompress {
                compress(Format::Gzip, expected.as_bytes())
            } else {
                bytes(&expected)
            };
            let inner = responds_with(move || {
                let mut response = HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .bytes(response_bytes.clone())
                    .build()?;
                response.headers_mut().remove(CONTENT_LENGTH);
                response
                    .headers_mut()
                    .insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
                if decompress {
                    response.headers_mut().insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                }
                Ok(response)
            });
            let mut input = request(BytesView::default(), None);
            input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
            let response = if decompress {
                client()
                    .decompress_responses(&[Format::Gzip])
                    .layer(inner)
                    .execute(input)
                    .await
                    .unwrap()
            } else {
                server()
                    .compress_responses(&[Format::Gzip])
                    .layer(inner)
                    .execute(input)
                    .await
                    .unwrap()
            };

            if decompress {
                assert!(response.headers().get(CONTENT_LENGTH).is_none());
                assert!(response.body().try_clone().is_none());
                assert_eq!(response.into_body().into_text().await.unwrap(), expected);
            } else {
                assert_eq!(
                    response.headers().get(CONTENT_LENGTH).unwrap(),
                    &HeaderValue::from(response.body().content_length().unwrap())
                );
                assert!(response.headers().get(TRANSFER_ENCODING).is_none());
                assert!(response.into_body().try_clone().is_some());
            }
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_client_decompresses_the_response_it_gets_back() {
    block_on(async {
        let expected = payload();
        let compressed = compress(Format::Gzip, expected.as_bytes());
        let len = compressed.len() as u64;

        let handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(move || {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                .bytes(compressed.clone())
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        // These headers do not describe the decompressed body.
        assert!(response.headers().get(CONTENT_ENCODING).is_none());
        assert!(response.headers().get(CONTENT_LENGTH).is_none());

        let wire = response.extensions().get::<OriginalBody>().unwrap().clone();
        assert_eq!(wire.formats(), [Format::Gzip]);
        assert_eq!(wire.content_length(), Some(len));

        assert_eq!(response.into_body().into_text().await.unwrap(), expected);
    });
}

#[test]
fn a_client_says_what_it_can_decompress() {
    block_on(async {
        let seen = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&seen);

        let handler = client()
            .decompress_responses(&[Format::Zstd, Format::Brotli, Format::Gzip])
            .layer(FakeHandler::from_fn(move |request: HttpRequest| {
                *sink.lock().unwrap_or_else(PoisonError::into_inner) = request.headers().get(ACCEPT_ENCODING).cloned();

                HttpResponseBuilder::new_fake().status(StatusCode::OK).build()
            }));

        handler.execute(request(BytesView::default(), None)).await.unwrap();

        let value = seen.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap();
        // Descending quality values state the preference.
        assert_eq!(value, "zstd, br;q=0.9, gzip;q=0.8");
    });
}

#[test]
fn a_client_preserves_a_caller_supplied_accept_encoding() {
    block_on(async {
        let handler = client()
            .decompress_responses(&[Format::Gzip])
            .layer(FakeHandler::from_fn(|request: HttpRequest| {
                assert_eq!(request.headers().get(ACCEPT_ENCODING).unwrap(), "br");
                HttpResponseBuilder::new_fake().status(StatusCode::OK).build()
            }));

        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("br"));

        handler.execute(input).await.unwrap();
    });
}

#[test]
fn a_client_does_not_advertise_decompression_for_a_range_request() {
    block_on(async {
        let handler = client()
            .decompress_responses(&[Format::Gzip])
            .layer(FakeHandler::from_fn(|request: HttpRequest| {
                assert!(request.headers().get(ACCEPT_ENCODING).is_none());
                HttpResponseBuilder::new_fake().status(StatusCode::OK).build()
            }));

        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(RANGE, HeaderValue::from_static("bytes=0-99"));

        handler.execute(input).await.unwrap();
    });
}

#[test]
fn nothing_is_decompressed_or_advertised_until_it_is_configured() {
    block_on(async {
        let encoded = bytes("opaque encoded body");

        let handler = client().layer(responds_with(move || {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                .bytes(encoded.clone())
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert!(response.extensions().get::<OriginalBody>().is_none());
    });
}

#[test]
fn identity_content_encoding_is_left_unchanged() {
    block_on(async {
        let handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("identity"))
                .text("plain body")
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "identity");
        assert!(response.extensions().get::<OriginalBody>().is_none());
        assert_eq!(response.into_body().into_text().await.unwrap(), "plain body");
    });
}

#[test]
fn a_non_text_content_encoding_is_passed_through() {
    block_on(async {
        let encoding = HeaderValue::from_bytes(b"\xff").unwrap();
        let handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(move || {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, encoding.clone())
                .text("opaque body")
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap().as_bytes(), b"\xff");
        assert!(response.extensions().get::<OriginalBody>().is_none());
        assert_eq!(response.into_body().into_text().await.unwrap(), "opaque body");
    });
}

#[test]
fn an_unknown_content_encoding_is_passed_through_under_fail_policy() {
    block_on(async {
        let handler = client()
            .decompress_responses(&[Format::Gzip])
            .on_unsupported(UnsupportedCompression::Fail)
            .layer(responds_with(|| {
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header(CONTENT_ENCODING, HeaderValue::from_static("nonsense"))
                    .text("opaque body")
                    .build()
            }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "nonsense");
        assert_eq!(response.into_body().into_text().await.unwrap(), "opaque body");
    });
}

#[test]
fn unsupported_policy_does_not_apply_when_decompression_is_disabled() {
    block_on(async {
        let encoded = bytes("opaque encoded body");
        let expected = encoded.clone();
        let handler = client()
            .decompress_responses(&[])
            .on_unsupported(UnsupportedCompression::Fail)
            .layer(responds_with(move || {
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                    .bytes(encoded.clone())
                    .build()
            }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert_eq!(response.into_body().into_bytes().await.unwrap(), expected);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_unsupported_response_format_is_passed_through_by_default() {
    block_on(async {
        let compressed = compress(Format::Brotli, payload().as_bytes());
        let expected = compressed.clone();
        let handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(move || {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("br"))
                .bytes(compressed.clone())
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "br");
        assert_eq!(response.into_body().into_bytes().await.unwrap(), expected);
    });
}

#[cfg_attr(
    miri,
    ignore = "the pure-Rust Brotli codec exceeds the per-test Miri budget for small round trips; native and cargo careful retain Brotli coverage; policy-only cases remain interpreted"
)]
#[test]
fn a_client_leaves_outgoing_bodies_compressed_and_never_compresses_responses() {
    block_on(async {
        for format in portable_formats(&[Format::Gzip, Format::Brotli]) {
            let compressed = compress(format, payload().as_bytes());
            let outgoing = compressed.clone();
            let token = format.content_encoding().unwrap();

            let handler = client()
                .decompress_responses(&[Format::Gzip])
                .on_unsupported(UnsupportedCompression::Fail)
                .layer(FakeHandler::from_async_fn(move |request: HttpRequest| {
                    let compressed = compressed.clone();
                    async move {
                        assert_eq!(request.headers().get(CONTENT_ENCODING).unwrap(), token);
                        assert_eq!(request.headers().get(ACCEPT_ENCODING).unwrap(), "gzip");
                        assert!(request.extensions().get::<OriginalBody>().is_none());
                        assert_eq!(request.into_body().into_bytes().await.unwrap(), compressed);

                        HttpResponseBuilder::new_fake()
                            .status(StatusCode::OK)
                            .text("plain response")
                            .build()
                    }
                }));

            let response = handler.execute(request(outgoing, Some(token))).await.unwrap();

            assert!(response.headers().get(CONTENT_ENCODING).is_none());
            assert!(response.headers().get(VARY).is_none());
            assert_eq!(response.into_body().into_text().await.unwrap(), "plain response");
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn building_a_client_captures_its_role_settings() {
    block_on(async {
        let expected = payload();
        let gzip = compress(Format::Gzip, expected.as_bytes());
        let brotli = compress(Format::Brotli, expected.as_bytes());
        let layer = client().decompress_responses(&[Format::Gzip]);

        let original = layer.layer(FakeHandler::from_fn(move |request: HttpRequest| {
            assert_eq!(request.headers().get(ACCEPT_ENCODING).unwrap(), "gzip");
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                .bytes(gzip.clone())
                .build()
        }));

        let changed = layer
            .advertise(false)
            .decompress_responses(&[Format::Brotli])
            .layer(FakeHandler::from_fn(move |request: HttpRequest| {
                assert!(request.headers().get(ACCEPT_ENCODING).is_none());
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header(CONTENT_ENCODING, HeaderValue::from_static("br"))
                    .bytes(brotli.clone())
                    .build()
            }));

        for (handler, format) in [(original, Format::Gzip), (changed, Format::Brotli)] {
            let response = handler.execute(request(BytesView::default(), None)).await.unwrap();
            assert_eq!(response.extensions().get::<OriginalBody>().unwrap().formats(), [format]);
            assert_eq!(response.into_body().into_text().await.unwrap(), expected);
        }
    });
}

// Server: request decompression

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_server_decompresses_the_request_it_receives() {
    block_on(async {
        let expected = payload();
        let compressed = compress(Format::Gzip, expected.as_bytes());
        let len = compressed.len() as u64;

        let handler =
            server()
                .decompress_requests(&[Format::Gzip])
                .layer(FakeHandler::from_async_fn(move |request: HttpRequest| async move {
                    assert!(request.headers().get(CONTENT_ENCODING).is_none());
                    assert!(request.headers().get(CONTENT_LENGTH).is_none());
                    let original = request.extensions().get::<OriginalBody>().unwrap();
                    assert_eq!(original.formats(), [Format::Gzip]);
                    assert_eq!(original.content_length(), Some(len));

                    let body = request.into_body().into_bytes().await?;
                    HttpResponseBuilder::new_fake().status(StatusCode::OK).bytes(body).build()
                }));

        let mut input = request(compressed, Some("gzip"));
        input
            .headers_mut()
            .insert(CONTENT_LENGTH, HeaderValue::from_str(&len.to_string()).unwrap());
        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.into_body().into_text().await.unwrap(), expected);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_empty_request_is_not_decompressed() {
    block_on(async {
        let handler = server()
            .decompress_requests(&[Format::Gzip])
            .layer(FakeHandler::from_fn(|request: HttpRequest| {
                assert_eq!(request.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
                assert!(request.extensions().get::<OriginalBody>().is_none());
                HttpResponseBuilder::new_fake().status(StatusCode::OK).build()
            }));

        handler.execute(request(BytesView::default(), Some("gzip"))).await.unwrap();
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_server_can_refuse_a_format_it_does_not_decompress() {
    block_on(async {
        let handler = server()
            .decompress_requests(&[Format::Gzip])
            .on_unsupported(UnsupportedCompression::Fail)
            .layer(echo());

        let error = handler.execute(request(bytes("encoded body"), Some("br"))).await.unwrap_err();

        assert_eq!(error.label(), "compression_unsupported");
    });
}

#[cfg_attr(
    miri,
    ignore = "the pure-Rust Brotli codec exceeds the per-test Miri budget for small round trips; native and cargo careful retain Brotli coverage; policy-only cases remain interpreted"
)]
#[test]
fn a_server_never_advertises_or_decompresses_its_responses() {
    block_on(async {
        for format in portable_formats(&[Format::Gzip, Format::Brotli]) {
            let compressed = compress(format, payload().as_bytes());
            let expected = compressed.clone();
            let token = format.content_encoding().unwrap();
            let len = compressed.len().to_string();

            let handler = server()
                .decompress_requests(&[Format::Gzip])
                .compress_responses(&[Format::Gzip])
                .on_unsupported(UnsupportedCompression::Fail)
                .layer(FakeHandler::from_fn(move |request: HttpRequest| {
                    assert!(request.headers().get(ACCEPT_ENCODING).is_none());
                    HttpResponseBuilder::new_fake()
                        .status(StatusCode::OK)
                        .header(CONTENT_ENCODING, HeaderValue::from_static(token))
                        .bytes(compressed.clone())
                        .build()
                }));

            let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

            assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), token);
            assert_eq!(response.headers().get(CONTENT_LENGTH).unwrap(), len.as_str());
            assert!(response.extensions().get::<OriginalBody>().is_none());
            assert_eq!(response.into_body().into_bytes().await.unwrap(), expected);
        }
    });
}

// Server: response compression

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
fn a_server_compresses_the_response_the_caller_accepts() {
    block_on(async {
        let expected = payload();
        let handler = server()
            .resources(RESOURCES.clone())
            .compress_responses(&[Format::Zstd, Format::Gzip])
            .layer(echo());

        let mut input = request(bytes(&expected), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        // zstd is preferred, but the caller only accepts gzip.
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");

        let wire = response.into_body().into_bytes().await.unwrap();
        assert_eq!(
            compressors::gzip::decompress(wire, &RESOURCES).unwrap().to_vec(),
            expected.as_bytes()
        );
    });
}

#[cfg_attr(
    miri,
    ignore = "the pure-Rust Brotli codec exceeds the per-test Miri budget for small round trips; native and cargo careful retain Brotli coverage; policy-only cases remain interpreted"
)]
#[test]
fn response_compression_defaults_to_fast_and_honours_the_configured_level() {
    block_on(async {
        for format in portable_formats(&[Format::Gzip, Format::Brotli, Format::Zstd, Format::Zlib]) {
            for (configured, expected_level) in [
                (None, Level::FAST),
                (Some(Level::MIN), Level::MIN),
                (Some(Level::DEFAULT), Level::DEFAULT),
                (Some(Level::HIGH), Level::HIGH),
            ] {
                for buffered in [true, false] {
                    let layer = server().compress_responses(&[format]);
                    let layer = match configured {
                        Some(level) => layer.level(level),
                        None => layer,
                    };
                    let handler = layer.layer(FakeHandler::from_async_fn(move |request: HttpRequest| async move {
                        let bytes = request.into_body().into_bytes().await?;
                        let body = if buffered {
                            builder().bytes(bytes)
                        } else {
                            builder().stream(futures::stream::iter([Ok(bytes)]))
                        };
                        HttpResponseBuilder::new_fake().status(StatusCode::OK).body(body).build()
                    }));
                    let expected = payload();
                    let mut input = request(bytes(&expected), None);
                    input
                        .headers_mut()
                        .insert(ACCEPT_ENCODING, HeaderValue::from_static(format.content_encoding().unwrap()));

                    let response = handler.execute(input).await.unwrap();
                    let actual = response.into_body().into_bytes().await.unwrap();

                    let compressor = CompressorBuilder::new()
                        .level(expected_level)
                        .build_format(format, &RESOURCES)
                        .unwrap();
                    let reference = if buffered {
                        compressors::compress(bytes(&expected), compressor).unwrap()
                    } else {
                        let source = futures::stream::iter([Ok::<_, std::io::Error>(bytes(&expected))]);
                        let chunks = CompressionStream::compress(source, compressor).collect::<Vec<_>>().await;
                        BytesView::from_views(chunks.into_iter().map(std::result::Result::unwrap))
                    };

                    assert_eq!(
                        actual.to_vec(),
                        reference.to_vec(),
                        "{format:?}, {configured:?}, buffered={buffered}"
                    );
                    assert_eq!(
                        compressors::format::decompress(format, actual, &RESOURCES).unwrap().to_vec(),
                        expected.as_bytes()
                    );
                }
            }
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_server_sends_plain_text_when_nothing_is_accepted() {
    block_on(async {
        let expected = payload();
        let handler = server().compress_responses(&[Format::Gzip]).layer(echo());

        // No `Accept-Encoding` at all.
        let response = handler.execute(request(bytes(&expected), None)).await.unwrap();

        assert!(response.headers().get(CONTENT_ENCODING).is_none());
        assert_eq!(response.into_body().into_text().await.unwrap(), expected);
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
fn building_a_server_captures_its_role_settings() {
    block_on(async {
        let layer = server().compress_responses(&[Format::Gzip]);
        let original = layer.layer(echo());
        let changed = layer.compress_responses(&[Format::Brotli]).layer(echo());
        let expected = payload();

        for (handler, format) in [(original, Format::Gzip), (changed, Format::Brotli)] {
            let mut input = request(bytes(&expected), None);
            input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip, br"));

            let response = handler.execute(input).await.unwrap();

            assert_eq!(
                response.headers().get(CONTENT_ENCODING).unwrap(),
                format.content_encoding().unwrap()
            );
            let wire = response.into_body().into_bytes().await.unwrap();
            assert_eq!(
                compressors::format::decompress(format, wire, &RESOURCES).unwrap().to_vec(),
                expected.as_bytes()
            );
        }
    });
}

// Both halves together

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_client_and_a_server_round_trip_through_each_other() {
    block_on(async {
        let expected = payload();

        // The inner server decompresses requests and compresses responses.
        let server = server()
            .decompress_requests(&[Format::Gzip])
            .compress_responses(&[Format::Brotli, Format::Gzip])
            .layer(echo());

        // The outer client decompresses the server response.
        let client = client().decompress_responses(&[Format::Brotli, Format::Gzip]).layer(server);

        let mut input = request(compress(Format::Gzip, expected.as_bytes()), Some("gzip"));
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("br"));

        let response = client.execute(input).await.unwrap();

        // The payload survives request decompression and response compression.
        assert_eq!(response.extensions().get::<OriginalBody>().unwrap().formats(), [Format::Brotli]);
        assert_eq!(response.into_body().into_text().await.unwrap(), expected);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn decompression_limits_use_the_same_error_label_in_both_roles() {
    block_on(async {
        let compressed = compress(Format::Gzip, payload().as_bytes());
        let response_body = compressed.clone();
        let limits = DecompressorLimits::new().max_output_len(NonZeroU64::new(16).unwrap());

        for buffered in [true, false] {
            let response_body = response_body.clone();
            let client = client()
                .decompress_responses(&[Format::Gzip])
                .limits(limits)
                .layer(responds_with(move || {
                    let body = if buffered {
                        builder().bytes(response_body.clone())
                    } else {
                        builder().stream(futures::stream::iter([Ok(response_body.clone())]))
                    };
                    HttpResponseBuilder::new_fake()
                        .status(StatusCode::OK)
                        .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                        .body(body)
                        .build()
                }));
            let response = client.execute(request(BytesView::default(), None)).await.unwrap();
            let error = response.into_body().into_bytes().await.unwrap_err();
            assert_eq!(error.label(), "compression_limit_exceeded");
        }

        let server = server().decompress_requests(&[Format::Gzip]).limits(limits).layer(echo());
        let error = server.execute(request(compressed, Some("gzip"))).await.unwrap_err();
        assert_eq!(error.label(), "compression_limit_exceeded");
    });
}

#[cfg_attr(
    miri,
    ignore = "zstd-safe calls native zstd FFI, which Miri cannot execute; native and cargo careful cover zstd"
)]
#[test]
fn decompressed_body_limit_can_be_raised_or_removed() {
    block_on(async {
        const DOCUMENTED_DEFAULT_MAX_DECOMPRESSED_BODY_LEN: usize = 64 * 1024 * 1024;

        let output_len = DOCUMENTED_DEFAULT_MAX_DECOMPRESSED_BODY_LEN + 1;
        let compressed = compress(Format::Zstd, &vec![0_u8; output_len]);
        let raised = DecompressorLimits::new().max_output_len(NonZeroU64::new(output_len as u64).unwrap());

        for (limits, succeeds) in [
            (None, false),
            (Some(raised), true),
            (Some(DecompressorLimits::new().unbounded_output_len()), true),
        ] {
            let layer = client().decompress_responses(&[Format::Zstd]);
            let layer = match limits {
                Some(limits) => layer.limits(limits),
                None => layer,
            };
            let response_body = compressed.clone();
            let handler = layer.layer(responds_with(move || {
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header(CONTENT_ENCODING, HeaderValue::from_static("zstd"))
                    .bytes(response_body.clone())
                    .build()
            }));

            let response = handler.execute(request(BytesView::default(), None)).await.unwrap();
            let result = response.into_body().into_bytes().await;
            if succeeds {
                assert_eq!(result.unwrap().len(), output_len);
            } else {
                assert_eq!(result.unwrap_err().label(), "compression_limit_exceeded");
            }
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn compressed_stream_limit_is_inclusive_and_can_be_raised_or_removed() {
    block_on(async {
        const DEFAULT_STREAM_COUNT: usize = 1_024;
        const FIRST_REJECTED_STREAM_COUNT: usize = DEFAULT_STREAM_COUNT + 1;

        let member = compress(Format::Gzip, b"");
        let at_limit = BytesView::from_views((0..DEFAULT_STREAM_COUNT).map(|_| member.clone()));
        let over_limit = BytesView::from_views((0..FIRST_REJECTED_STREAM_COUNT).map(|_| member.clone()));
        let raised = DecompressorLimits::new().max_streams(NonZeroU64::new(FIRST_REJECTED_STREAM_COUNT as u64).unwrap());

        for (compressed, limits, succeeds) in [
            (at_limit, None, true),
            (over_limit.clone(), None, false),
            (over_limit.clone(), Some(raised), true),
            (over_limit, Some(DecompressorLimits::new().unbounded_streams()), true),
        ] {
            let layer = client().decompress_responses(&[Format::Gzip]);
            let layer = match limits {
                Some(limits) => layer.limits(limits),
                None => layer,
            };
            let response_body = compressed.clone();
            let handler = layer.layer(responds_with(move || {
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                    .bytes(response_body.clone())
                    .build()
            }));

            let response = handler.execute(request(BytesView::default(), None)).await.unwrap();
            let result = response.into_body().into_bytes().await;
            if succeeds {
                assert!(result.unwrap().is_empty());
            } else {
                assert_eq!(result.unwrap_err().label(), "compression_limit_exceeded");
            }
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn buffered_decompression_preserves_the_body_buffer_limit() {
    block_on(async {
        let expected = payload();
        let compressed = compress(Format::Gzip, expected.as_bytes());

        for limit in [expected.len(), expected.len() - 1] {
            let response_body = compressed.clone();
            let body_builder = builder().with_options(HttpBodyOptions::new().buffer_limit(limit));
            let handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(move || {
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                    .body(body_builder.bytes(response_body.clone()))
                    .build()
            }));

            let response = handler.execute(request(BytesView::default(), None)).await.unwrap();
            assert!(response.body().try_clone().is_none());
            let result = response.into_body().into_buffered().await;
            if limit == expected.len() {
                assert_eq!(result.unwrap().into_bytes().await.unwrap().to_vec(), expected.as_bytes());
            } else {
                let error = result.unwrap_err();
                assert_eq!(error.label(), "body_size_limit");
                assert_eq!(error.message(), format!("body size exceeds the limit of {limit} bytes"));
            }
        }
    });
}

#[test]
fn raw_deflate_is_not_used_as_an_http_content_coding() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Deflate]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake().status(StatusCode::OK).text("unchanged").build()
        }));
        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("deflate"));

        let response = handler.execute(input).await.unwrap();

        assert!(response.headers().get(CONTENT_ENCODING).is_none());
        assert_eq!(response.into_body().into_text().await.unwrap(), "unchanged");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_no_content_response_is_never_given_a_body() {
    block_on(async {
        for status in [
            StatusCode::CONTINUE,
            StatusCode::NO_CONTENT,
            StatusCode::RESET_CONTENT,
            StatusCode::NOT_MODIFIED,
        ] {
            let handler = server().compress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(move |_| {
                HttpResponseBuilder::new_fake()
                    .status(status)
                    .text("must stay uncompressed")
                    .build()
            }));

            let mut input = request(BytesView::default(), None);
            input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

            let response = handler.execute(input).await.unwrap();

            // These statuses cannot contain a body. The middleware must leave bytes
            // from an invalid inner handler unchanged.
            assert!(response.headers().get(CONTENT_ENCODING).is_none(), "status {status}");
            assert_eq!(
                response.into_body().into_text().await.unwrap(),
                "must stay uncompressed",
                "status {status}"
            );
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_partial_representation_is_not_compressed() {
    block_on(async {
        for (status, content_range) in [(StatusCode::PARTIAL_CONTENT, None), (StatusCode::OK, Some("bytes 0-3/10"))] {
            let handler = server().compress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(move |_| {
                let mut response = HttpResponseBuilder::new_fake().status(status);
                if let Some(content_range) = content_range {
                    response = response.header(CONTENT_RANGE, HeaderValue::from_static(content_range));
                }
                response.text("part").build()
            }));

            let mut input = request(BytesView::default(), None);
            input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

            let response = handler.execute(input).await.unwrap();

            assert!(response.headers().get(CONTENT_ENCODING).is_none());
            assert_eq!(response.into_body().into_text().await.unwrap(), "part");
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_empty_body_is_not_grown_by_compressing_it() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(echo());

        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        assert!(response.headers().get(CONTENT_ENCODING).is_none());
        assert_eq!(response.into_body().into_bytes().await.unwrap().len(), 0);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_negotiated_response_says_it_varies_by_accept_encoding() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(echo());

        let mut input = request(bytes(&payload()), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.headers().get(VARY).unwrap(), "accept-encoding");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_uncompressed_response_still_says_it_varies() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(echo());

        // Without `Accept-Encoding`, the body stays uncompressed. `Vary` prevents a
        // cache from reusing it for a caller that accepts compression.
        let response = handler.execute(request(bytes(&payload()), None)).await.unwrap();

        assert!(response.headers().get(CONTENT_ENCODING).is_none());
        assert_eq!(response.headers().get(VARY).unwrap(), "accept-encoding");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_body_is_not_returned_when_no_representation_is_acceptable() {
    block_on(async {
        #[derive(Clone, Debug, PartialEq)]
        struct CorrelationId(&'static str);

        for accept_encoding in ["gzip;q=0, identity;q=0", "*;q=0"] {
            let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header("access-control-allow-origin", HeaderValue::from_static("*"))
                    .header(CONTENT_TYPE, HeaderValue::from_static("text/plain"))
                    .header(ETAG, HeaderValue::from_static("\"original\""))
                    .header("content-digest", HeaderValue::from_static("sha-256=:Y29udGVudA==:"))
                    .header("repr-digest", HeaderValue::from_static("sha-256=:cmVwcg==:"))
                    .extension(CorrelationId("request-42"))
                    .text(payload())
                    .build()
            }));
            let mut input = request(BytesView::default(), None);
            input
                .headers_mut()
                .insert(ACCEPT_ENCODING, HeaderValue::from_static(accept_encoding));

            let response = handler.execute(input).await.unwrap();

            assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE, "{accept_encoding}");
            assert_eq!(response.headers().get(VARY).unwrap(), "accept-encoding");
            assert_eq!(response.headers().get("access-control-allow-origin").unwrap(), "*");
            assert_eq!(response.extensions().get::<CorrelationId>(), Some(&CorrelationId("request-42")));
            assert!(response.headers().get(CONTENT_ENCODING).is_none(), "{accept_encoding}");
            assert!(response.headers().get(CONTENT_TYPE).is_none(), "{accept_encoding}");
            assert!(response.headers().get(ETAG).is_none(), "{accept_encoding}");
            assert!(response.headers().get("content-digest").is_none(), "{accept_encoding}");
            assert!(response.headers().get("repr-digest").is_none(), "{accept_encoding}");
            assert!(response.into_body().into_bytes().await.unwrap().is_empty(), "{accept_encoding}");
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_acceptable_pre_encoded_response_is_not_replaced_with_406() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("br"))
                .text("pre-encoded")
                .build()
        }));
        let mut input = request(BytesView::default(), None);
        input
            .headers_mut()
            .insert(ACCEPT_ENCODING, HeaderValue::from_static("br, identity;q=0"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "br");
        assert_eq!(response.into_body().into_text().await.unwrap(), "pre-encoded");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn empty_content_encoding_members_do_not_make_an_acceptable_response_fail() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip,,"))
                .text("pre-encoded")
                .build()
        }));
        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip,,");
        assert_eq!(response.into_body().into_text().await.unwrap(), "pre-encoded");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_unacceptable_pre_encoded_response_is_replaced_with_406() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("br"))
                .text("pre-encoded")
                .build()
        }));
        let mut input = request(BytesView::default(), None);
        input
            .headers_mut()
            .insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip, identity;q=0"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        assert!(response.into_body().into_bytes().await.unwrap().is_empty());
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_error_response_is_not_hidden_by_negotiation_failure() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .text("origin failure")
                .build()
        }));
        let mut input = request(BytesView::default(), None);
        input
            .headers_mut()
            .insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip;q=0, identity;q=0"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.into_body().into_text().await.unwrap(), "origin failure");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn rejected_identity_returns_406_for_a_non_compressible_response() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, HeaderValue::from_static("image/png"))
                .text("not compressed")
                .build()
        }));
        let mut input = request(BytesView::default(), None);
        input
            .headers_mut()
            .insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip, identity;q=0"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        assert!(response.into_body().into_bytes().await.unwrap().is_empty());
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_existing_vary_is_kept() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(|_| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(VARY, HeaderValue::from_static("origin"))
                .text("body")
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        let varies = response
            .headers()
            .get_all(VARY)
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect::<Vec<_>>();

        assert_eq!(varies, ["origin", "accept-encoding"]);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_existing_wildcard_vary_is_not_extended() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(|_| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(VARY, HeaderValue::from_static("*"))
                .text("body")
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();
        let varies = response.headers().get_all(VARY).iter().collect::<Vec<_>>();

        assert_eq!(varies, [HeaderValue::from_static("*")]);
    });
}

/// Produces one data frame followed by one trailer frame.
struct TrailingBody {
    data: Option<BytesView>,
    trailers: Option<http::HeaderMap>,
}

impl http_body::Body for TrailingBody {
    type Data = BytesView;
    type Error = http_extensions::HttpError;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<std::result::Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();

        if let Some(data) = this.data.take() {
            return std::task::Poll::Ready(Some(Ok(http_body::Frame::data(data))));
        }

        std::task::Poll::Ready(this.trailers.take().map(|t| Ok(http_body::Frame::trailers(t))))
    }
}

#[cfg_attr(
    miri,
    ignore = "the pure-Rust Brotli codec exceeds the per-test Miri budget for small round trips; native and cargo careful retain Brotli coverage; policy-only cases remain interpreted"
)]
#[test]
fn trailers_survive_every_format() {
    block_on(async {
        for format in portable_formats(&[Format::Gzip, Format::Brotli, Format::Zstd, Format::Zlib]) {
            let expected = payload();
            let compressed = compress(format, expected.as_bytes());
            let token = format.content_encoding().unwrap();

            let mut trailers = http::HeaderMap::new();
            trailers.insert("x-checksum", HeaderValue::from_static("abc123"));

            let handler = server()
                .decompress_requests(&[format])
                .layer(FakeHandler::from_async_fn(|request: HttpRequest| async move {
                    let mut body = Box::pin(request.into_body());
                    let mut seen = None;
                    while let Some(frame) = std::future::poll_fn(|cx| http_body::Body::poll_frame(body.as_mut(), cx)).await {
                        if let Err(f) = frame?.into_data() {
                            seen = f.into_trailers().ok();
                        }
                    }
                    let found = seen.and_then(|t| t.get("x-checksum").cloned()).is_some();
                    HttpResponseBuilder::new_fake()
                        .status(StatusCode::OK)
                        .text(found.to_string())
                        .build()
                }));

            let mut input = http::Request::post(URL)
                .body(builder().body(TrailingBody {
                    data: Some(compressed),
                    trailers: Some(trailers),
                }))
                .unwrap();
            input.headers_mut().insert(CONTENT_ENCODING, HeaderValue::from_str(token).unwrap());

            let response = handler.execute(input).await.unwrap();
            let found = response.into_body().into_text().await.unwrap();

            assert_eq!(found, "true", "trailers lost for {token}");
        }
    });
}

const CONTENT_TYPE_CASES: &[(&str, bool)] = &[
    ("text/event-stream", false),
    ("Text/Event-Stream; charset=utf-8", false),
    ("text/event-stream; comment=\"a;b\"", false),
    ("application/grpc", false),
    ("application/grpc+proto", false),
    ("application/grpc+json; charset=utf-8", false),
    ("APPLICATION/GRPC+PROTO", false),
    ("image/png", false),
    ("image/jpeg", false),
    ("IMAGE/WEBP; quality=90", false),
    ("audio/mpeg", false),
    ("VIDEO/MP4", false),
    ("application/zip", false),
    ("application/gzip", false),
    ("application/x-gzip", false),
    ("application/zstd", false),
    ("application/x-bzip2", false),
    ("application/x-xz", false),
    ("application/x-7z-compressed", false),
    ("application/vnd.rar", false),
    ("application/x-rar-compressed", false),
    ("image/svg+xml", true),
    ("IMAGE/SVG+XML; charset=utf-8", true),
    ("application/json", true),
    ("application/json; charset=\"utf-8\"", true),
    ("application/ld+json", true),
    ("application/x-ndjson", true),
    ("application/grpc+proto", false),
    ("APPLICATION/GRPC+JSON", false),
    ("text/plain; charset=utf-8", true),
    ("text/event-streaming", true),
    ("application/grpc-web", true),
    ("application/grpc-web+proto", true),
    ("application/grpc-web-text+proto", true),
    ("not a media type", false),
    ("text/plain, text/event-stream", false),
    ("image/svg+xml; charset", false),
    ("application/", false),
    ("/json", false),
];

async fn assert_content_type_policy(layer: &CompressionLayer<Server>) {
    for &(content_type, should_compress) in CONTENT_TYPE_CASES {
        let handler = layer.layer(FakeHandler::from_fn(move |_| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, HeaderValue::from_static(content_type))
                .header(CONTENT_LENGTH, HeaderValue::from_str(&payload().len().to_string()).unwrap())
                .header(ETAG, HeaderValue::from_static("\"original\""))
                .bytes(bytes(&payload()))
                .build()
        }));
        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();
        assert_eq!(response.headers().contains_key(CONTENT_ENCODING), should_compress, "{content_type}");
        assert_eq!(response.headers().get(VARY).unwrap(), "accept-encoding");
        if !should_compress {
            assert_eq!(response.headers().get(ETAG).unwrap(), "\"original\"");
            assert_eq!(
                response.headers().get(CONTENT_LENGTH).unwrap().to_str().unwrap(),
                payload().len().to_string()
            );
            assert_eq!(response.into_body().into_text().await.unwrap(), payload(), "{content_type}");
        }
    }
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn safe_content_type_exclusions_apply_without_a_custom_filter() {
    block_on(async {
        assert_content_type_policy(&server().compress_responses(&[Format::Gzip])).await;
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_wildcard_allowlist_cannot_override_the_builtin_exclusions() {
    block_on(async {
        assert_content_type_policy(&server().compress_responses(&[Format::Gzip]).compressible_types(["*/*"]).unwrap()).await;
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_response_with_an_unreadable_content_type_is_left_unchanged() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, HeaderValue::from_bytes(b"\xff").unwrap())
                .bytes(bytes(&payload()))
                .build()
        }));
        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        let response = handler.execute(input).await.unwrap();
        assert!(!response.headers().contains_key(CONTENT_ENCODING));
        assert_eq!(response.into_body().into_text().await.unwrap(), payload());
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn only_the_chosen_content_types_are_compressed() {
    block_on(async {
        use http_compression::DEFAULT_COMPRESSIBLE_TYPES;

        // `application/json` covers the `application/ld+json` suffix. JPEG data is
        // already compressed, so it stays unchanged.
        let cases = [
            ("text/html; charset=utf-8", true),
            ("text/markdown", true),
            ("text/csv", true),
            ("text/event-stream", false),
            ("application/grpc", false),
            ("application/json", true),
            ("application/ld+json", true),
            ("image/svg+xml", true),
            ("image/jpeg", false),
            ("video/mp4", false),
            ("application/zip", false),
        ];

        for (content_type, expected) in cases {
            let handler = server()
                .compress_responses(&[Format::Gzip])
                .compressible_types(DEFAULT_COMPRESSIBLE_TYPES.iter().copied())
                .unwrap()
                .layer(FakeHandler::from_fn(move |_| {
                    HttpResponseBuilder::new_fake()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, HeaderValue::from_static(content_type))
                        .text("a body long enough to be worth compressing ".repeat(20))
                        .build()
                }));

            let mut input = request(BytesView::default(), None);
            input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

            let response = handler.execute(input).await.unwrap();
            let compressed = response.headers().get(CONTENT_ENCODING).is_some();

            assert_eq!(compressed, expected, "content type {content_type}");
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn structured_suffix_allowlist_matches_only_the_requested_type() {
    block_on(async {
        for (content_type, expected) in [
            ("application/ld+json", true),
            ("application/ld+xml", false),
            ("application/foo+ld", false),
        ] {
            let handler = server()
                .compress_responses(&[Format::Gzip])
                .compressible_types(["application/ld+json"])
                .unwrap()
                .layer(FakeHandler::from_fn(move |_| {
                    HttpResponseBuilder::new_fake()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, HeaderValue::from_static(content_type))
                        .text("a body long enough to be worth compressing ".repeat(20))
                        .build()
                }));

            let mut input = request(BytesView::default(), None);
            input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

            let response = handler.execute(input).await.unwrap();
            assert_eq!(
                response.headers().contains_key(CONTENT_ENCODING),
                expected,
                "content type {content_type}"
            );
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn base_subtype_allowlist_matches_suffix_not_structured_prefix() {
    block_on(async {
        for (allowed, content_type, expected) in [
            ("application/soap", "application/soap", true),
            ("application/soap", "application/soap+xml", false),
            ("application/xml", "application/soap+xml", true),
        ] {
            let handler = server()
                .compress_responses(&[Format::Gzip])
                .compressible_types([allowed])
                .unwrap()
                .layer(FakeHandler::from_fn(move |_| {
                    HttpResponseBuilder::new_fake()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, HeaderValue::from_static(content_type))
                        .text("a body long enough to be worth compressing ".repeat(20))
                        .build()
                }));

            let mut input = request(BytesView::default(), None);
            input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

            let response = handler.execute(input).await.unwrap();
            assert_eq!(
                response.headers().contains_key(CONTENT_ENCODING),
                expected,
                "allowlist {allowed}, content type {content_type}"
            );
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_body_without_a_content_type_is_left_alone_once_filtering_is_on() {
    block_on(async {
        use http_compression::DEFAULT_COMPRESSIBLE_TYPES;

        let handler = server()
            .compress_responses(&[Format::Gzip])
            .compressible_types(DEFAULT_COMPRESSIBLE_TYPES.iter().copied())
            .unwrap()
            .layer(echo());

        let mut input = request(bytes(&payload()), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        assert!(response.headers().get(CONTENT_ENCODING).is_none());
    });
}

#[test]
fn an_invalid_compressible_type_is_rejected() {
    let error = server().compressible_types(["application/json", "not a media type"]).unwrap_err();

    assert_eq!(error.to_string(), "'not a media type' is not a valid media type");
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn compression_weakens_a_strong_validator() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(|_| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(ETAG, HeaderValue::from_static("\"v1\""))
                .text("a body long enough to be worth compressing ".repeat(20))
                .build()
        }));

        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        // A compressed body has different bytes, so it cannot share a strong entity
        // tag with the identity body.
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert_eq!(response.headers().get(ETAG).unwrap(), "W/\"v1\"");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn compression_preserves_an_already_weak_validator() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(|_| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(ETAG, HeaderValue::from_static("W/\"v1\""))
                .text("a body long enough to be worth compressing ".repeat(20))
                .build()
        }));

        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert_eq!(response.headers().get(ETAG).unwrap(), "W/\"v1\"");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn compression_weakens_a_non_ascii_strong_validator() {
    block_on(async {
        let etag = HeaderValue::from_bytes(b"\"\x80\"").unwrap();
        let handler = server().compress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(move |_| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(ETAG, etag.clone())
                .text("a body long enough to be worth compressing ".repeat(20))
                .build()
        }));

        let mut input = request(BytesView::default(), None);
        input.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert_eq!(response.headers().get(ETAG).unwrap().as_bytes(), b"W/\"\x80\"");
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn transformations_remove_stale_digest_fields() {
    block_on(async {
        let expected = payload();
        let compressed = compress(Format::Gzip, expected.as_bytes());

        let client_handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(move || {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                .header("content-digest", HeaderValue::from_static("sha-256=:Y29udGVudA==:"))
                .header("repr-digest", HeaderValue::from_static("sha-256=:cmVwcg==:"))
                .bytes(compressed.clone())
                .build()
        }));

        let response = client_handler.execute(request(BytesView::default(), None)).await.unwrap();
        assert!(response.headers().get("content-digest").is_none());
        assert!(response.headers().get("repr-digest").is_none());

        let server_handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header("content-digest", HeaderValue::from_static("sha-256=:Y29udGVudA==:"))
                .header("repr-digest", HeaderValue::from_static("sha-256=:cmVwcg==:"))
                .text(payload())
                .build()
        }));
        let input = http::Request::get(URL)
            .header(ACCEPT_ENCODING, "gzip")
            .body(builder().empty())
            .unwrap();

        let response = server_handler.execute(input).await.unwrap();
        assert!(response.headers().get("content-digest").is_none());
        assert!(response.headers().get("repr-digest").is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_head_response_is_never_decompressed() {
    block_on(async {
        let compressed = compress(Format::Gzip, payload().as_bytes());

        let handler = client().decompress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(move |_| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                .bytes(compressed.clone())
                .build()
        }));

        let input = http::Request::head(URL).body(builder().empty()).unwrap();
        let response = handler.execute(input).await.unwrap();

        // A `HEAD` response describes a body but does not contain it. Preserve its
        // metadata for the caller.
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert!(response.extensions().get::<OriginalBody>().is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_head_response_is_never_compressed() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake().status(StatusCode::OK).text(payload()).build()
        }));
        let input = http::Request::head(URL)
            .header(ACCEPT_ENCODING, "gzip")
            .body(builder().empty())
            .unwrap();

        let response = handler.execute(input).await.unwrap();

        assert!(response.headers().get(CONTENT_ENCODING).is_none());
        assert_eq!(response.into_body().into_text().await.unwrap(), payload());
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_head_response_is_not_replaced_when_its_existing_coding_is_unacceptable() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("br"))
                .text(payload())
                .build()
        }));
        let input = http::Request::head(URL)
            .header(ACCEPT_ENCODING, "gzip, identity;q=0")
            .body(builder().empty())
            .unwrap();

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "br");
        assert_eq!(response.into_body().into_text().await.unwrap(), payload());
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_successful_connect_response_is_never_decompressed() {
    block_on(async {
        let compressed = compress(Format::Gzip, payload().as_bytes());
        let expected = compressed.clone();
        let handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(move || {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip"))
                .bytes(compressed.clone())
                .build()
        }));
        let input = http::Request::builder()
            .method(http::Method::CONNECT)
            .uri(URL)
            .body(builder().empty())
            .unwrap();

        let response = handler.execute(input).await.unwrap();

        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert!(response.extensions().get::<OriginalBody>().is_none());
        assert_eq!(response.into_body().into_bytes().await.unwrap(), expected);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn a_successful_connect_response_is_never_compressed() {
    block_on(async {
        let handler = server().compress_responses(&[Format::Gzip]).layer(responds_with(|| {
            HttpResponseBuilder::new_fake().status(StatusCode::OK).text(payload()).build()
        }));
        let input = http::Request::builder()
            .method(http::Method::CONNECT)
            .uri(URL)
            .header(ACCEPT_ENCODING, "gzip")
            .body(builder().empty())
            .unwrap();

        let response = handler.execute(input).await.unwrap();

        assert!(response.headers().get(CONTENT_ENCODING).is_none());
        assert!(response.headers().get(VARY).is_none());
        assert_eq!(response.into_body().into_text().await.unwrap(), payload());
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn an_empty_list_member_does_not_stop_decompression() {
    block_on(async {
        let expected = payload();
        let compressed = compress(Format::Gzip, expected.as_bytes());

        let handler = client().decompress_responses(&[Format::Gzip]).layer(FakeHandler::from_fn(move |_| {
            HttpResponseBuilder::new_fake()
                .status(StatusCode::OK)
                .header(CONTENT_ENCODING, HeaderValue::from_static("gzip,,"))
                .bytes(compressed.clone())
                .build()
        }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();

        // Combined headers can produce empty members with no meaning.
        assert_eq!(response.into_body().into_text().await.unwrap(), expected);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn stacked_content_encodings_are_decoded_in_reverse_order() {
    block_on(async {
        let expected = payload();
        let gzip = compress(Format::Gzip, expected.as_bytes());
        let compressed = compress(Format::Brotli, &gzip.to_vec());
        let handler = client()
            .decompress_responses(&[Format::Gzip, Format::Brotli])
            .layer(responds_with(move || {
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header(CONTENT_ENCODING, HeaderValue::from_static("gzip, br"))
                    .bytes(compressed.clone())
                    .build()
            }));

        let response = handler.execute(request(BytesView::default(), None)).await.unwrap();
        let original = response.extensions().get::<OriginalBody>().unwrap().clone();

        assert_eq!(original.formats(), [Format::Gzip, Format::Brotli]);
        assert_eq!(response.into_body().into_text().await.unwrap(), expected);
    });
}

#[cfg_attr(
    miri,
    ignore = "zlib-rs Deflate/Inflate teardown violates Miri Stacked Borrows (upstream 491); native and cargo careful cover gzip/deflate"
)]
#[test]
fn content_encoding_layers_are_bounded_before_body_reading() {
    block_on(async {
        let accepted = std::iter::repeat_n("gzip", 16).collect::<Vec<_>>().join(", ");
        let rejected = std::iter::repeat_n("gzip", 17).collect::<Vec<_>>().join(", ");

        for (encodings, expected_layers) in [(accepted, Some(16)), (rejected, None)] {
            let value = HeaderValue::from_str(&encodings).unwrap();
            let handler = client().decompress_responses(&[Format::Gzip]).layer(responds_with(move || {
                HttpResponseBuilder::new_fake()
                    .status(StatusCode::OK)
                    .header(CONTENT_ENCODING, value.clone())
                    .text("body is intentionally never polled")
                    .build()
            }));

            let result = handler.execute(request(BytesView::default(), None)).await;
            if let Some(expected_layers) = expected_layers {
                let response = result.unwrap();
                assert_eq!(
                    response.extensions().get::<OriginalBody>().unwrap().formats().len(),
                    expected_layers
                );
            } else {
                let error = result.unwrap_err();
                assert_eq!(error.label(), "compression_limit_exceeded");
            }
        }
    });
}
