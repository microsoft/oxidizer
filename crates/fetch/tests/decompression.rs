// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for automatic response decompression.

#![allow(clippy::unwrap_used, reason = "test code")]

use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use bytesbuf::BytesView;
use bytesbuf::mem::GlobalPool;
use compressors::Resources;
use compressors::format::Format;
use fetch::fake::{FakeDeps, FakeHandler};
use fetch::options::{DecompressionFormat, DecompressionOptions};
use fetch::{HttpClient, HttpClientBuilder, HttpResponseBuilder};
use futures::StreamExt as _;
use http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH};
use http::{HeaderMap, HeaderValue, StatusCode};
use http_compression::OriginalBody;
use http_extensions::HttpBodyOptions;
use ohno::Labeled as _;

testing::init_tracing!();

const URL: &str = "https://example.com/resource";

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);
static RESOURCES: LazyLock<Resources> = LazyLock::new(|| Resources::new(MEMORY.clone()));

fn payload() -> String {
    // The short interpreted case exercises the codec and output boundary without
    // repeating independent compression work.
    if cfg!(miri) {
        "xx".to_owned()
    } else {
        "the quick brown fox jumps over the lazy dog. ".repeat(64)
    }
}

fn compress(format: Format, data: &[u8]) -> BytesView {
    #[cfg(miri)]
    if format == Format::Brotli {
        assert_eq!(data, b"xx", "the Miri Brotli fixture encodes two bytes");
        return inert_body(&[0x8f, 0x00, 0x80, 0x78, 0x78, 0x03]);
    }

    compressors::format::compress(format, data, &RESOURCES).unwrap()
}

fn inert_body(data: &[u8]) -> BytesView {
    BytesView::copied_from_slice(data, &fetch::HttpBodyBuilder::new_fake())
}

fn compress_zeroes(format: Format, len: usize) -> BytesView {
    const CHUNK_SIZE: usize = 64 * 1024;
    let chunk = BytesView::copied_from_slice(&vec![0; CHUNK_SIZE], &fetch::HttpBodyBuilder::new_fake());
    // Share input chunks so a large-output regression does not retain the full payload.
    let input =
        BytesView::from_views(std::iter::repeat_n(chunk.clone(), len / CHUNK_SIZE).chain(std::iter::once(chunk.range(..len % CHUNK_SIZE))));
    let compressor = compressors::CompressorBuilder::new()
        .level(compressors::Level::FAST)
        .build_format(format, &RESOURCES)
        .unwrap();
    compressors::compress(input, compressor).unwrap()
}

async fn streamed_len(response: fetch::HttpResponse) -> http_extensions::Result<u64> {
    let mut stream = std::pin::pin!(response.into_body().into_stream());
    let mut len = 0;
    while let Some(chunk) = stream.next().await {
        len += u64::try_from(chunk?.len()).unwrap();
    }
    Ok(len)
}

/// Records the headers of every request the client sends.
#[derive(Clone, Default)]
struct SeenRequests(Arc<Mutex<Vec<HeaderMap>>>);

impl SeenRequests {
    fn last(&self) -> HeaderMap {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).last().cloned().unwrap()
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }
}

fn build(
    format_token: Option<&'static str>,
    body: BytesView,
    configure: impl FnOnce(HttpClientBuilder) -> HttpClient,
) -> (HttpClient, SeenRequests) {
    build_with_body_options(format_token, body, HttpBodyOptions::new(), configure)
}

fn build_with_body_options(
    format_token: Option<&'static str>,
    body: BytesView,
    body_options: HttpBodyOptions,
    configure: impl FnOnce(HttpClientBuilder) -> HttpClient,
) -> (HttpClient, SeenRequests) {
    let seen = SeenRequests::default();
    let recorder = seen.clone();
    let body_builder = fetch::HttpBodyBuilder::new_fake().with_options(body_options);

    let handler = FakeHandler::from_fn(move |request| {
        recorder
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.headers().clone());

        let mut response = HttpResponseBuilder::new(&body_builder).status(StatusCode::OK);
        if let Some(format_token) = format_token {
            response = response.header(CONTENT_ENCODING, HeaderValue::from_static(format_token));
        }

        response.bytes(body.clone()).build()
    });

    (configure(HttpClient::builder_fake(handler, FakeDeps::default())), seen)
}

/// A client that decompresses every compression format available in this build.
fn client_with(format_token: Option<&'static str>, body: BytesView) -> (HttpClient, SeenRequests) {
    build(format_token, body, |builder| {
        builder.decompression(DecompressionFormat::ALL).build()
    })
}

#[test]
fn a_default_client_decompresses_nothing() {
    futures::executor::block_on(async {
        let encoded = inert_body(b"opaque gzip body");
        // The client does not call `decompression`. Compiled features must not change the request or
        // response.
        let (client, seen) = build(Some("gzip"), encoded.clone(), HttpClientBuilder::build);

        let response = client.get(URL).fetch().await.unwrap();

        assert!(seen.last().get(ACCEPT_ENCODING).is_none());
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert!(response.extensions().get::<OriginalBody>().is_none());
        assert_eq!(response.into_body().into_bytes().await.unwrap(), encoded);
    });
}

#[test]
fn an_empty_format_array_keeps_decompression_disabled() {
    futures::executor::block_on(async {
        let encoded = inert_body(b"opaque gzip body");
        let (client, seen) = build(Some("gzip"), encoded.clone(), |builder| builder.decompression(&[]).build());
        let response = client.get(URL).fetch().await.unwrap();

        assert!(!seen.last().contains_key(ACCEPT_ENCODING));
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert_eq!(response.into_body().into_bytes().await.unwrap(), encoded);
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs gzip inflation trips its known Stacked Borrows incompatibility; native and cargo careful tests cover gzip"
)]
fn a_gzip_response_is_decompressed() {
    futures::executor::block_on(async {
        let expected = payload();
        let compressed = compress(Format::Gzip, expected.as_bytes());
        let len = compressed.len() as u64;
        let (client, _) = client_with(Some("gzip"), compressed);

        let response = client.get(URL).fetch().await.unwrap();

        // Neither header describes the decompressed body.
        assert!(response.headers().get(CONTENT_ENCODING).is_none());
        assert!(response.headers().get(CONTENT_LENGTH).is_none());

        let wire = response.extensions().get::<OriginalBody>().unwrap().clone();
        assert_eq!(wire.formats(), [Format::Gzip]);
        assert_eq!(wire.content_length(), Some(len));

        assert_eq!(response.into_body().into_text().await.unwrap(), expected);
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "full Brotli round-trip decoding exceeds the 10-second Miri test budget; bounded Brotli output-limit coverage and native tests retain codec coverage"
)]
fn every_compiled_format_round_trips() {
    futures::executor::block_on(async {
        let expected = payload();

        // The token spelling is part of the wire contract, so it is written out
        // here rather than taken from the same source the client reads.
        let formats: &[(&str, Format)] = &[
            ("gzip", Format::Gzip),
            ("deflate", Format::Zlib),
            ("br", Format::Brotli),
            ("zstd", Format::Zstd),
        ];
        for &(token, format) in formats {
            let (client, _) = client_with(Some(token), compress(format, expected.as_bytes()));
            let response = client.get(URL).fetch().await.unwrap();

            assert_eq!(body_text(response).await, expected, "token {token}");
        }
    });
}

async fn body_text(response: fetch::HttpResponse) -> String {
    response.into_body().into_text().await.unwrap()
}

#[test]
fn the_advertised_order_states_the_preference() {
    futures::executor::block_on(async {
        let (client, seen) = client_with(None, BytesView::default());

        drop(client.get(URL).fetch().await.unwrap());

        // Descending quality values preserve the order. `deflate` is last because servers disagree
        // about whether it means zlib-wrapped or raw DEFLATE.
        assert_eq!(
            seen.last().get(ACCEPT_ENCODING).unwrap(),
            "zstd, br;q=0.9, gzip;q=0.8, deflate;q=0.7"
        );
    });
}

#[test]
fn a_caller_supplied_accept_encoding_is_left_alone() {
    futures::executor::block_on(async {
        let (client, seen) = client_with(None, BytesView::default());

        drop(
            client
                .get(URL)
                .header(ACCEPT_ENCODING, HeaderValue::from_static("br"))
                .fetch()
                .await
                .unwrap(),
        );

        assert_eq!(seen.last().get(ACCEPT_ENCODING).unwrap(), "br");
    });
}

#[test]
fn narrowing_the_format_set_passes_the_rest_through() {
    futures::executor::block_on(async {
        let encoded = inert_body(b"opaque brotli body");
        let (client, seen) = build(Some("br"), encoded, |builder| {
            builder.decompression(&[DecompressionFormat::Gzip]).build()
        });

        let response = client.get(URL).fetch().await.unwrap();

        assert_eq!(seen.last().get(ACCEPT_ENCODING).unwrap(), "gzip");
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "br");
    });
}

#[test]
fn clearing_formats_disables_decompression_and_advertisement() {
    futures::executor::block_on(async {
        let encoded = inert_body(b"opaque gzip body");
        let (client, seen) = build(Some("gzip"), encoded.clone(), |builder| {
            builder
                .decompression(
                    DecompressionOptions::with_formats(&[DecompressionFormat::Gzip])
                        .max_output_len(1)
                        .formats(&[]),
                )
                .build()
        });
        let response = client.get(URL).fetch().await.unwrap();

        assert!(!seen.last().contains_key(ACCEPT_ENCODING));
        assert_eq!(response.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
        assert_eq!(response.into_body().into_bytes().await.unwrap(), encoded);
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "native and cargo careful tests retain repeated-configuration option-replacement coverage; the bounded Brotli output-limit test retains Miri codec and limit coverage"
)]
fn replacing_options_replaces_both_formats_and_limits() {
    futures::executor::block_on(async {
        let expected = payload();
        let (client, seen) = build(Some("br"), compress(Format::Brotli, expected.as_bytes()), |builder| {
            builder
                .decompression(DecompressionOptions::with_formats(&[DecompressionFormat::Gzip]).max_output_len(1))
                .decompression(&[DecompressionFormat::Brotli])
                .build()
        });
        let response = client.get(URL).fetch().await.unwrap();

        assert_eq!(seen.last().get(ACCEPT_ENCODING).unwrap(), "br");
        assert_eq!(body_text(response).await, expected);
    });
}

#[test]
fn output_limits_apply_at_the_exact_boundary_for_every_format_and_pipeline() {
    type FormatCase = (&'static str, Format, DecompressionFormat);

    futures::executor::block_on(async {
        let expected = payload();
        let len = u64::try_from(expected.len()).unwrap();

        // Miri runs standard-pipeline Brotli at exact-cap acceptance and over-limit
        // rejection to stay within budget. Native and cargo careful tests cover the
        // remaining codecs and the minimal pipeline.
        let (formats, pipelines, limits): (&[FormatCase], &[bool], &[u64]) = if cfg!(miri) {
            (&[("br", Format::Brotli, DecompressionFormat::Brotli)], &[false], &[len, len - 1])
        } else {
            (
                &[
                    ("gzip", Format::Gzip, DecompressionFormat::Gzip),
                    ("deflate", Format::Zlib, DecompressionFormat::Deflate),
                    ("br", Format::Brotli, DecompressionFormat::Brotli),
                    ("zstd", Format::Zstd, DecompressionFormat::Zstd),
                ],
                &[false, true],
                &[len, len - 1],
            )
        };
        for &(token, compression_format, decompression_format) in formats {
            let compressed = compress(compression_format, expected.as_bytes());
            for &minimal in pipelines {
                for &limit in limits {
                    let (client, _) = build(Some(token), compressed.clone(), |builder| {
                        let builder = if minimal { builder.minimal_pipeline() } else { builder };
                        let options = DecompressionOptions::with_formats(&[decompression_format]).max_output_len(None);
                        let options = if minimal {
                            options.max_output_len(Some(limit))
                        } else {
                            options.max_output_len(limit)
                        };
                        builder
                            .response_body_options(HttpBodyOptions::new().buffer_limit(1))
                            .decompression(options)
                            .build()
                    });
                    let response = client.get(URL).fetch().await.unwrap();
                    let result = streamed_len(response).await;

                    if limit == len {
                        assert_eq!(result.unwrap(), len, "{token}, minimal={minimal}");
                    } else {
                        assert_eq!(
                            result.unwrap_err().label(),
                            "compression_limit_exceeded",
                            "{token}, minimal={minimal}"
                        );
                    }
                }
            }
        }
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the 64-MiB Brotli policy fixture exceeds the 10-second Miri test budget; smaller Brotli output-limit cases and native tests retain coverage"
)]
fn http_output_default_is_preserved_even_when_stream_count_is_limited() {
    futures::executor::block_on(async {
        const LEN: usize = 64 * 1024 * 1024 + 1;
        let compressed = compress_zeroes(Format::Brotli, LEN);
        let options = DecompressionOptions::from(&[DecompressionFormat::Brotli]);
        for options in [options.clone(), options.max_streams(1)] {
            let (client, _) = build(Some("br"), compressed.clone(), |builder| {
                builder
                    .response_body_options(HttpBodyOptions::new().buffer_limit(1))
                    .decompression(options)
                    .build()
            });

            assert_eq!(
                streamed_len(client.get(URL).fetch().await.unwrap()).await.unwrap_err().label(),
                "compression_limit_exceeded"
            );
        }
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs gzip inflation trips its known Stacked Borrows incompatibility; native and cargo careful tests cover output-limit removal"
)]
fn none_removes_a_previously_configured_output_limit() {
    futures::executor::block_on(async {
        let expected = payload();
        let (client, _) = build(Some("gzip"), compress(Format::Gzip, expected.as_bytes()), |builder| {
            builder
                .response_body_options(HttpBodyOptions::new().buffer_limit(1))
                .decompression(
                    DecompressionOptions::with_formats(&[DecompressionFormat::Gzip])
                        .max_output_len(1)
                        .max_output_len(None),
                )
                .build()
        });

        assert_eq!(
            streamed_len(client.get(URL).fetch().await.unwrap()).await.unwrap(),
            u64::try_from(expected.len()).unwrap()
        );
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs gzip inflation and the native zstd backend are unavailable in Miri; native and cargo careful tests cover stream defaults"
)]
fn automatic_decompression_inherits_the_http_stream_default() {
    futures::executor::block_on(async {
        for (token, compression_format, decompression_format) in [
            ("gzip", Format::Gzip, DecompressionFormat::Gzip),
            ("zstd", Format::Zstd, DecompressionFormat::Zstd),
        ] {
            let member = compress(compression_format, b"");
            for count in [1024, 1025] {
                let members = BytesView::from_views(std::iter::repeat_n(member.clone(), count));
                for options in [
                    DecompressionOptions::from(&[decompression_format]),
                    DecompressionOptions::from(&[decompression_format]).max_output_len(1),
                ] {
                    let (client, _) = build(Some(token), members.clone(), |builder| builder.decompression(options).build());
                    let result = streamed_len(client.get(URL).fetch().await.unwrap()).await;

                    if count == 1024 {
                        assert_eq!(result.unwrap(), 0, "{token}, count={count}");
                    } else {
                        assert_eq!(result.unwrap_err().label(), "compression_limit_exceeded", "{token}, count={count}");
                    }
                }
            }
        }
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs gzip inflation and the native zstd backend are unavailable in Miri; native and cargo careful tests cover empty-member limits"
)]
fn stream_limits_count_empty_members_even_with_unbounded_output() {
    futures::executor::block_on(async {
        for (token, compression_format, decompression_format) in [
            ("gzip", Format::Gzip, DecompressionFormat::Gzip),
            ("zstd", Format::Zstd, DecompressionFormat::Zstd),
        ] {
            let member = compress(compression_format, b"");
            for count in [2, 3] {
                let members = BytesView::from_views(std::iter::repeat_n(member.clone(), count));
                let (client, _) = build(Some(token), members, |builder| {
                    let options = DecompressionOptions::with_formats(&[decompression_format])
                        .max_streams(2)
                        .max_output_len(None);
                    builder.decompression(options).build()
                });
                let result = streamed_len(client.get(URL).fetch().await.unwrap()).await;

                if count == 2 {
                    assert_eq!(result.unwrap(), 0, "{token}, count={count}");
                } else {
                    assert_eq!(result.unwrap_err().label(), "compression_limit_exceeded", "{token}, count={count}");
                }
            }
        }
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs gzip inflation trips its known Stacked Borrows incompatibility; native and cargo careful tests cover unbounded streams"
)]
fn stream_limit_can_be_explicitly_removed() {
    futures::executor::block_on(async {
        let member = compress(Format::Gzip, b"");
        let members = BytesView::from_views(std::iter::repeat_n(member, 1025));
        let options = DecompressionOptions::with_formats(&[DecompressionFormat::Gzip]).unbounded_streams();
        let (client, _) = build(Some("gzip"), members, |builder| builder.decompression(options).build());

        assert_eq!(streamed_len(client.get(URL).fetch().await.unwrap()).await.unwrap(), 0);
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs gzip inflation trips its known Stacked Borrows incompatibility; native and cargo careful tests cover corrupt bodies"
)]
fn a_corrupt_body_fails_when_it_is_read_without_retrying() {
    futures::executor::block_on(async {
        let mut corrupt = compress(Format::Gzip, payload().as_bytes()).to_vec();
        let tail = corrupt.len() - 8;
        corrupt[tail..].fill(0);

        let (client, seen) = build(
            Some("gzip"),
            BytesView::copied_from_slice(&corrupt, &fetch::HttpBodyBuilder::new_fake()),
            |builder| {
                builder
                    .standard_pipeline(|pipeline, _| pipeline.retry(|retry| retry.max_retry_attempts(3).base_delay(Duration::ZERO)))
                    .decompression(DecompressionFormat::ALL)
                    .build()
            },
        );

        // Lazy decompression returns the response before the body reports the error.
        let response = client.get(URL).fetch().await.unwrap();
        let error = response.into_body().into_text().await.unwrap_err();

        assert_eq!(error.label(), "compression_invalid");
        assert_eq!(seen.count(), 1);
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs gzip inflation trips its known Stacked Borrows incompatibility; native and cargo careful tests cover body limits"
)]
fn the_buffer_limit_applies_to_the_decompressed_body() {
    futures::executor::block_on(async {
        let expected = payload();
        let options = DecompressionOptions::with_formats(&[DecompressionFormat::Gzip]);
        let body_options = HttpBodyOptions::new().buffer_limit(16);
        for options in [options.clone(), options.max_output_len(None)] {
            let (client, _) = build_with_body_options(Some("gzip"), compress(Format::Gzip, expected.as_bytes()), body_options, |builder| {
                builder.response_body_options(body_options).decompression(options).build()
            });

            let response = client.get(URL).fetch().await.unwrap();
            let error = response.into_body().into_text().await.unwrap_err();

            // The tighter buffering policy is independent of the decompression output cap.
            assert_eq!(error.label(), "body_size_limit");
        }
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "zlib-rs gzip inflation trips its known Stacked Borrows incompatibility; native and cargo careful tests cover the minimal pipeline"
)]
fn decompression_also_applies_to_the_minimal_pipeline() {
    futures::executor::block_on(async {
        let expected = payload();
        let (client, _) = build(Some("gzip"), compress(Format::Gzip, expected.as_bytes()), |builder| {
            builder
                .minimal_pipeline()
                .decompression(DecompressionOptions::with_formats(&[DecompressionFormat::Gzip]))
                .build()
        });

        let response = client.get(URL).fetch().await.unwrap();

        assert_eq!(body_text(response).await, expected);
    });
}
