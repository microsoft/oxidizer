// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sends an HTTP/1.1 request through `MioConnector` on one Arty worker.

use std::time::Duration;

use anyspawn::Spawner;
use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use bytesbuf::mem::GlobalPool;
use fetch_hyper::HyperTransportBuilder;
use fetch_mio::{MioConnector, MioConnectorOptions};
use fetch_options::{RequestFilter, TransportOptions};
use fetch_tls::TlsBackend;
use http::{StatusCode, Version};
use http_extensions::{HttpBodyBuilder, HttpRequestBuilder};
use layered::Service;
use native_tls::TlsConnector;
use observed::Sink;
use ohno::{AppError, IntoAppError};
use tick::FutureExt as _;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Supplies the loopback response payload.
const BODY: &str = "hello from fetch_mio";

#[arty::main(workers = 1)]
async fn main(cx: Context) -> Result<(), AppError> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(BODY))
        .mount(&server)
        .await;

    // The transport requires a TLS backend configuration even though this
    // example sends a plain HTTP request.
    let tls: TlsBackend = TlsConnector::new()
        .into_app_err("failed to initialize the example TLS backend")?
        .into();
    let (status, body) = request(&cx, server.uri(), tls).await?;
    if status != StatusCode::OK {
        return Err(AppError::new(format!(
            "the loopback server returned unexpected HTTP status {status}"
        )));
    }
    if body != BODY {
        return Err(AppError::new(format!("the loopback server returned unexpected body {body:?}")));
    }

    println!("received a {status} response with body: {body}");
    Ok(())
}

/// Executes a `GET` request and returns its status and body.
async fn request(cx: &Context, uri: String, tls: TlsBackend) -> Result<(StatusCode, String), AppError> {
    let connector = MioConnector::new(
        cx.io()
            .context::<MioContext>(|| Ok(MioOptions::default()))
            .into_app_err("failed to create the Mio I/O context")?,
        cx.scheduler().clone(),
        cx.clock().clone(),
        MioConnectorOptions::default(),
    );
    let body_builder = HttpBodyBuilder::new(GlobalPool::new(), cx.clock());
    let mut options = TransportOptions::default();
    options.request_filter = RequestFilter::HttpAndHttps;
    // This outer timeout budgets the whole local request. The transport keeps
    // its own default connect timeout for the connection stage.
    let request_timeout = Duration::from_secs(5);
    options.supported_http_versions = vec![Version::HTTP_11];
    let transport = HyperTransportBuilder::new(
        connector,
        Spawner::new_arty(cx.scheduler().clone()),
        cx.clock().clone(),
        body_builder.clone(),
        options,
        Sink::noop(),
    )
    .build(tls);
    let request = HttpRequestBuilder::new(&body_builder)
        .get(uri)
        .build()
        .into_app_err("failed to build the loopback HTTP request")?;
    let (status, body) = async {
        let response = transport
            .execute(request)
            .await
            .into_app_err("failed to execute the loopback HTTP request")?;
        let status = response.status();
        let body = response
            .into_body()
            .into_text()
            .await
            .into_app_err("failed to read the loopback HTTP response body")?;
        Ok::<_, AppError>((status, body))
    }
    .timeout(cx.clock(), request_timeout)
    .await
    .into_app_err("the loopback HTTP request did not complete before the deadline")??;
    Ok((status, body))
}
