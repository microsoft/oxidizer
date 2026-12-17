// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Sends an HTTP/1.1 request through `MioConnector` on one Arty worker.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::panic::resume_unwind;
use std::thread;
use std::time::Duration;

use anyspawn::Spawner;
use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use fetch_hyper::HyperTransportBuilder;
use fetch_mio::{MioConnector, MioConnectorOptions};
use fetch_options::{RequestFilter, TransportOptions};
use fetch_tls::TlsBackend;
use http::{StatusCode, Version};
use http_extensions::{HttpBodyBuilder, HttpRequestBuilder};
use layered::Service;
use observed::Sink;
use ohno::{AppError, IntoAppError};

/// Supplies the loopback response payload.
const BODY: &str = "hello from fetch_mio";

#[arty::main(workers = 1)]
async fn main(cx: Context) -> Result<(), AppError> {
    let tls: TlsBackend = native_tls::TlsConnector::new()
        .into_app_err("failed to initialize the example TLS backend")?
        .into();
    let listener = TcpListener::bind("127.0.0.1:0").into_app_err("failed to bind the loopback server")?;
    let address = listener.local_addr().into_app_err("failed to read the loopback server address")?;
    let server = thread::spawn(move || serve_one_request(&listener));

    let client_result = request(&cx, address, tls).await;
    // Return client errors before joining a server that may be blocked in accept.
    let (status, body) = client_result?;
    match server.join() {
        Ok(result) => result.into_app_err("loopback server failed")?,
        Err(payload) => resume_unwind(payload),
    }
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, BODY);

    println!("received a {status} response with body: {body}");
    Ok(())
}

/// Serves one fixed HTTP/1.1 response.
///
/// The server reads the complete request headers before responding.
fn serve_one_request(listener: &TcpListener) -> io::Result<()> {
    let (mut stream, _) = listener.accept()?;
    let mut request = Vec::new();
    let mut buffer = [0; 1_024];

    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let length = stream.read(&mut buffer)?;
        if length == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the client closed before sending the HTTP headers",
            ));
        }
        request.extend_from_slice(&buffer[..length]);
    }

    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
        BODY.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

/// Executes a `GET` request and returns its status and body.
async fn request(cx: &Context, address: SocketAddr, tls: TlsBackend) -> Result<(StatusCode, String), AppError> {
    let connector = MioConnector::new(
        cx.io()
            .context::<MioContext>(|| Ok(MioOptions::default()))
            .into_app_err("failed to create the Mio I/O context")?,
        cx.scheduler().clone(),
        cx.clock().clone(),
        MioConnectorOptions::default(),
    );
    let body_builder = HttpBodyBuilder::new_fake();
    let mut options = TransportOptions::default();
    options.request_filter = RequestFilter::HttpAndHttps;
    options.connect_timeout = Duration::from_secs(5);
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
        .get(format!("http://{address}/"))
        .build()
        .into_app_err("failed to build the loopback HTTP request")?;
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
    Ok((status, body))
}
