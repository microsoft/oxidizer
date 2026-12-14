// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs an HTTP/1.1 request through the fetch Mio connector over loopback.

use std::future::poll_fn;
use std::io::{Read as _, Write as _};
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
async fn main(cx: Context) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the loopback address must be available");
    let address = listener.local_addr().expect("the listener must have a local address");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the client must connect to the loopback server");
        let mut request = Vec::new();
        let mut buffer = [0; 1_024];

        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let length = stream.read(&mut buffer).expect("the server must read the HTTP request");
            assert_ne!(length, 0, "the client must not close before sending the HTTP headers");
            request.extend_from_slice(&buffer[..length]);
        }

        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
            BODY.len()
        );
        stream
            .write_all(response.as_bytes())
            .expect("the server must write the HTTP response");
        stream.flush().expect("the server must flush the HTTP response");
    });

    let connector = MioConnector::new(
        cx.io().context::<MioContext>(&MioOptions::default()),
        cx.scheduler().clone(),
        cx.clock().clone(),
        MioConnectorOptions::default(),
    );
    let uri: BaseUri = format!("http://{address}")
        .parse()
        .expect("the loopback address must form a valid base URI");
    let mut stream = connector.execute(uri).await.expect("the connector must open the loopback stream");

    let request = format!("GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    let mut written = 0;
    while written < request.len() {
        let length = poll_fn(|context| Pin::new(&mut stream).poll_write(context, &request.as_bytes()[written..]))
            .await
            .expect("the stream must write the HTTP request");
        assert_ne!(length, 0, "the stream must not accept an empty write");
        written += length;
    }
    poll_fn(|context| Pin::new(&mut stream).poll_flush(context))
        .await
        .expect("the stream must flush the HTTP request");
    poll_fn(|context| Pin::new(&mut stream).poll_shutdown(context))
        .await
        .expect("the stream must shut down its write side");

    let mut response = Vec::new();
    let mut buffer = [0; 1_024];
    loop {
        let length = poll_fn(|context| {
            let mut buffer = ReadBuf::new(&mut buffer);
            Pin::new(&mut stream)
                .poll_read(context, buffer.unfilled())
                .map(|result| result.map(|()| buffer.filled().len()))
        })
        .await
        .expect("the stream must read the HTTP response");
        if length == 0 {
            break;
        }
        response.extend_from_slice(&buffer[..length]);
    }

    let response = String::from_utf8(response).expect("the loopback server must return an ASCII response");
    assert!(response.contains("HTTP/1.1 200 OK"), "the response must report a successful status");
    assert!(response.contains(BODY), "the response must contain the expected body");

    drop(stream);
    server.join().expect("the loopback server must finish cleanly");
    println!("received a 200 response with body: {BODY}");
}
