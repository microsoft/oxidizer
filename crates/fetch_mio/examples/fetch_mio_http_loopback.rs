// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs an HTTP/1.1 request through the fetch Mio connector over loopback.

use std::error::Error;
use std::future::poll_fn;
use std::io::{self, Read as _, Write as _};
use std::net::TcpListener;
use std::pin::Pin;

use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use fetch_mio::{MioConnector, MioConnectorOptions};
use hyper::rt::{Read as _, ReadBuf, Write as _};
use layered::Service as _;
use templated_uri::BaseUri;

/// Gives the example an identifiable response body.
const BODY: &str = "hello from fetch_mio";

#[arty::main(workers = 1)]
async fn main(cx: Context) -> Result<(), Box<dyn Error + Send + Sync>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = std::thread::spawn(move || -> io::Result<()> {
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
        stream.flush()?;
        Ok(())
    });

    let connector = MioConnector::new(
        cx.io().context::<MioContext>(&MioOptions::default()),
        cx.scheduler().clone(),
        cx.clock().clone(),
        MioConnectorOptions::default(),
    );
    let uri: BaseUri = format!("http://{address}").parse()?;
    let mut stream = connector.execute(uri).await?;

    let request = format!("GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    let mut written = 0;
    while written < request.len() {
        let length = poll_fn(|context| Pin::new(&mut stream).poll_write(context, &request.as_bytes()[written..])).await?;
        if length == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "the TCP stream accepted no bytes").into());
        }
        written += length;
    }
    poll_fn(|context| Pin::new(&mut stream).poll_flush(context)).await?;
    poll_fn(|context| Pin::new(&mut stream).poll_shutdown(context)).await?;

    let mut response = Vec::new();
    let mut buffer = [0; 1_024];
    loop {
        let length = poll_fn(|context| {
            let mut buffer = ReadBuf::new(&mut buffer);
            Pin::new(&mut stream)
                .poll_read(context, buffer.unfilled())
                .map(|result| result.map(|()| buffer.filled().len()))
        })
        .await?;
        if length == 0 {
            break;
        }
        response.extend_from_slice(&buffer[..length]);
    }

    let response = String::from_utf8(response)?;
    assert!(response.contains("HTTP/1.1 200 OK"), "the response must report a successful status");
    assert!(response.contains(BODY), "the response must contain the expected body");

    drop(stream);
    match server.join() {
        Ok(result) => result?,
        Err(payload) => std::panic::resume_unwind(payload),
    }
    println!("received a 200 response with body: {BODY}");
    Ok(())
}
