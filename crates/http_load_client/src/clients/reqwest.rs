// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reqwest HTTP client wrapper with configurable pipeline.

use performables::arc::Arc;

use http::Method;
use layered::{Service, Stack};
use ohno::{AppError, IntoAppError, app_err};
use reqwest::redirect::Policy;
use reqwest::{Client, Request, Response};
use seatbelt::retry::Retry;
use seatbelt::timeout::Timeout;
use seatbelt::{RecoveryInfo, ResilienceContext};
use thread_aware::ThreadAware;
use tick::Clock;

use crate::common::{ProtocolVersion, RequestPipeline, ResponseCompression};
use crate::url::Url;

/// A wrapper around the reqwest HTTP client with configurable request pipeline.
#[derive(Debug, Clone, ThreadAware)]
pub(crate) struct ReqwestClient {
    #[thread_aware(skip)]
    client: Client,
    #[thread_aware(skip)]
    pipeline: Arc<Pipeline>,
}

impl Service<Request> for ReqwestClient {
    type Out = Result<Response, AppError>;

    async fn execute(&self, input: Request) -> Self::Out {
        match self.pipeline.as_ref() {
            Pipeline::Minimal(client) => client.execute(input).await,
            Pipeline::Standard(client) => client.execute(input).await,
        }
    }
}

impl ReqwestClient {
    /// Creates a new reqwest client with the specified configuration.
    pub(crate) fn new(
        protocol_version: ProtocolVersion,
        request_pipeline: RequestPipeline,
        compression: ResponseCompression,
        clock: &Clock,
    ) -> Self {
        let client = create_client(protocol_version, compression);
        match request_pipeline {
            RequestPipeline::Minimal => Self::new_minimal(client),
            RequestPipeline::Standard => Self::new_standard(client, clock),
        }
    }

    fn new_minimal(client: Client) -> Self {
        Self {
            pipeline: Arc::new(Pipeline::Minimal(Wrapper(client.clone()))),
            client,
        }
    }

    fn new_standard(client: Client, clock: &Clock) -> Self {
        let seatbelt = ResilienceContext::<Request, Result<Response, AppError>>::new(clock);
        let stack = (
            Timeout::layer("timeout-outer", &seatbelt)
                .timeout_error(|_args| app_err!("request timed out"))
                .timeout(std::time::Duration::from_secs(30)),
            Retry::layer("retry", &seatbelt)
                .clone_input_with(|req, _| req.try_clone())
                .recovery_with(|_, _| RecoveryInfo::never()),
            Timeout::layer("timeout-inner", &seatbelt)
                .timeout_error(|_args| app_err!("request timed out"))
                .timeout(std::time::Duration::from_secs(10)),
            Wrapper(client.clone()),
        )
            .into_service();

        Self {
            client,
            pipeline: Arc::new(Pipeline::Standard(Box::new(stack))),
        }
    }

    /// Creates a request builder for the given method and URL.
    pub(crate) fn builder(&self, method: Method, url: Url) -> reqwest::RequestBuilder {
        self.client.request(method, url.into_reqwest_url())
    }
}

type HttpTimeout<S> = Timeout<Request, Result<Response, AppError>, S>;
type HttpRetry<S> = Retry<Request, Result<Response, AppError>, S>;

// TODO: This is still missing logging and metrics that are present on oxidizer's standard pipeline
type StandardPipeline = Box<HttpTimeout<HttpRetry<HttpTimeout<Wrapper>>>>;

#[derive(Debug)]
enum Pipeline {
    Minimal(Wrapper),
    Standard(StandardPipeline),
}

#[derive(Debug)]
struct Wrapper(reqwest::Client);

impl Service<Request> for Wrapper {
    type Out = Result<Response, AppError>;

    async fn execute(&self, input: Request) -> Self::Out {
        self.0.execute(input).await.into_app_err("request failed")
    }
}

fn create_client(version: ProtocolVersion, compression: ResponseCompression) -> Client {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true);

    builder = match compression {
        ResponseCompression::None => builder.gzip(false).deflate(false).brotli(false),
        ResponseCompression::Gzip => builder.gzip(true).deflate(false).brotli(false),
        ResponseCompression::Deflate => builder.gzip(false).deflate(true).brotli(false),
        ResponseCompression::Brotli => builder.gzip(false).deflate(false).brotli(true),
    };

    builder = match version {
        ProtocolVersion::Http1 => builder.http1_only(),
        ProtocolVersion::Http2 => builder.http2_prior_knowledge(),
        ProtocolVersion::Http3 => {
            unreachable!(
                "HTTP/3 is rejected by http_load_client::run_load_test before creating a reqwest load client"
            )
        }
    };

    builder.build().expect("failed to build reqwest client")
}
