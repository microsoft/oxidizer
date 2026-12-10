// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::convert::Infallible;

use bytes::Bytes;
use bytesbuf::BytesView;
use fetch::{HttpError, StatusExt};
use futures::stream;
use http::header::{ACCEPT_LANGUAGE, AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use http::{HeaderMap, HeaderName, HeaderValue, Method};
use layered::Service;
use ohno::bail;
use reqwest::Body as ReqwestBody;

use crate::clients::HttpClient;
use crate::common::ExampleContext;
use crate::examples::Example;
use crate::url::Url;

// Large enough to exercise body transfer while keeping per-request memory modest.
const PAYLOAD_SIZE: usize = 10 * 1024;

const CONTENT_TYPE_HEADER: HeaderValue = HeaderValue::from_static("application/octet-stream");

const USER_AGENT_HEADER: HeaderValue = HeaderValue::from_static(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0",
);

// generate 1Kb bearer token

const AUTHORIZATION_HEADER: HeaderValue = HeaderValue::from_static(
    "Bearer XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX",
);

const TRACE_PARENT_HEADER: HeaderValue =
    HeaderValue::from_static("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01");

const TRACE_PARENT: HeaderName = HeaderName::from_static("traceparent");

const ACCEPT_LANGUAGE_HEADER: HeaderValue =
    HeaderValue::from_static("en-US,en;q=0.9,cs;q=0.8,cy;q=0.7");

/// Runs the request-response workload with declared body lengths.
#[derive(Debug, Clone, Default)]
pub(crate) struct RequestResponse {
    config: RequestResponseConfig,
}

impl Example for RequestResponse {
    type Config = RequestResponseConfig;

    fn config(&self) -> Self::Config {
        self.config.clone()
    }

    fn path(&self) -> &'static str {
        "/request-response"
    }

    async fn run(
        client: HttpClient,
        config: Self::Config,
        url: Url,
        _context: ExampleContext,
    ) -> Result<(), ohno::AppError> {
        run_request_response(client, config, url, RequestFraming::ContentLength).await
    }
}

/// Runs the request-response workload without declaring body lengths.
#[derive(Debug, Clone, Default)]
pub(crate) struct RequestResponseStreaming {
    config: RequestResponseConfig,
}

impl Example for RequestResponseStreaming {
    type Config = RequestResponseConfig;

    fn config(&self) -> Self::Config {
        self.config.clone()
    }

    fn path(&self) -> &'static str {
        "/request-response-streaming"
    }

    async fn run(
        client: HttpClient,
        config: Self::Config,
        url: Url,
        _context: ExampleContext,
    ) -> Result<(), ohno::AppError> {
        run_request_response(client, config, url, RequestFraming::Streaming).await
    }
}

/// Selects whether the client declares the request body size before sending.
#[derive(Debug, Clone, Copy)]
enum RequestFraming {
    ContentLength,
    Streaming,
}

/// Reusable request payloads for each supported HTTP client implementation.
#[derive(Debug, Clone)]
pub(crate) struct RequestResponseConfig {
    payload_bytes: Bytes,
    payload_sequence: BytesView,
}

impl Default for RequestResponseConfig {
    fn default() -> Self {
        let bytes = Bytes::from(vec![0; PAYLOAD_SIZE]);
        let seq = BytesView::from(bytes.clone());

        Self {
            payload_bytes: bytes,
            payload_sequence: seq,
        }
    }
}

async fn run_request_response(
    client: HttpClient,
    config: RequestResponseConfig,
    url: Url,
    framing: RequestFraming,
) -> Result<(), ohno::AppError> {
    match client {
        HttpClient::Oxidizer(client) => {
            let requester = client.post(url);
            let mut requester = match framing {
                RequestFraming::ContentLength => requester.bytes(config.payload_sequence),
                RequestFraming::Streaming => {
                    requester.stream(stream::iter([Ok::<_, HttpError>(config.payload_sequence)]))
                }
            };
            set_common_headers(requester.headers_mut().unwrap());

            let response = requester.fetch().await?.ensure_success()?;

            let _count = response.headers().iter().count();
            let _response = response.into_body().into_bytes().await?;

            Ok(())
        }
        HttpClient::Reqwest(client) => {
            let body = match framing {
                RequestFraming::ContentLength => ReqwestBody::from(config.payload_bytes),
                RequestFraming::Streaming => {
                    ReqwestBody::wrap_stream(stream::iter([Ok::<_, Infallible>(
                        config.payload_bytes,
                    )]))
                }
            };
            let mut request = client.builder(Method::POST, url).body(body).build()?;
            set_common_headers(request.headers_mut());

            let response = client.execute(request).await?;

            if !response.status().is_success() {
                bail!("Request failed with status: {}", response.status());
            }

            let _count = response.headers().iter().count();
            let _response = response.bytes().await?;

            Ok(())
        }
    }
}

fn set_common_headers(headers: &mut HeaderMap) {
    headers.insert(CONTENT_TYPE, CONTENT_TYPE_HEADER);
    headers.insert(USER_AGENT, USER_AGENT_HEADER);
    headers.insert(AUTHORIZATION, AUTHORIZATION_HEADER);
    headers.insert(TRACE_PARENT, TRACE_PARENT_HEADER);
    headers.insert(ACCEPT_LANGUAGE, ACCEPT_LANGUAGE_HEADER);
}
