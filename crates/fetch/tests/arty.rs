// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public behavior for the Arty runtime integration.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread::JoinHandle;

use arty::task::Context;
use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch::arty::ArtyDeps;
use fetch::{HttpClient, StatusCode};
use observed::Sink;
use observed_testing::{CapturedEvent, TEST_ID, test_emitter};
use static_assertions::{assert_impl_all, assert_not_impl_any};

assert_impl_all!(ArtyDeps: Clone, Send, Sync, std::fmt::Debug);
// `ArtyDeps` exposes `Clock`, `Scheduler`, `OpaqueMemory`, and `Sink` as public fields; those
// types hold interior mutability (`UnsafeCell`) or erased trait objects without unwind-safety
// bounds, so `ArtyDeps` intentionally does not implement `UnwindSafe` or `RefUnwindSafe`.
assert_not_impl_any!(ArtyDeps: Copy, std::panic::UnwindSafe, std::panic::RefUnwindSafe);

#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and Mio I/O setup")]
#[arty::test]
async fn public_constructors_build_clients(context: Context) {
    let deps = ArtyDeps::from_context(&context, GlobalPool::new(), Sink::noop());
    let _builder = HttpClient::builder_arty(deps.clone());
    let _client = HttpClient::new_arty(deps);
    let _client_from_context = HttpClient::new_arty(&context);
}

#[cfg_attr(miri, ignore = "native tests cover platform TLS initialization and Mio I/O setup")]
#[arty::test]
async fn explicit_dependencies_build_clients(context: Context) {
    let deps = ArtyDeps {
        clock: context.clock().clone(),
        scheduler: context.scheduler().clone(),
        io: context.io().clone(),
        memory: OpaqueMemory::new(GlobalPool::new()),
        sink: Sink::noop(),
    };
    let _client = HttpClient::new_arty(deps);
}

#[cfg_attr(miri, ignore = "native tests cover OS sockets, Mio I/O, and platform TLS initialization")]
#[arty::test]
async fn arty_transport_sends_request_and_emits_client_telemetry(context: Context) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = LoopbackServer::new(
        address,
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1_024];

            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let length = stream.read(&mut buffer).unwrap();
                if length == 0 {
                    return;
                }
                request.extend_from_slice(&buffer[..length]);
            }

            assert!(request.starts_with(b"GET /books HTTP/1.1\r\n"));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .unwrap();
            stream.flush().unwrap();
        }),
    );
    let (sink, processor) = test_emitter(TEST_ID);
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&context, GlobalPool::new(), sink))
        .name("books_client")
        .insecure_allow_http()
        .build();

    let response = client.get(format!("http://{address}/books")).fetch().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.into_body().into_text().await.unwrap(), "OK");
    server.join();

    let events = processor.events();
    let expected_events = [
        "http.client.connection.start",
        "http.client.connection.success",
        "http.client.request.complete",
        "http.client.request.total.complete",
    ];

    for expected_event in expected_events {
        let matching_events: Vec<_> = events.iter().filter(|event| event.name() == expected_event).collect();
        assert_eq!(matching_events.len(), 1);
        let event = matching_events[0];
        assert_eq!(event_field(event, "fetch.runtime").as_deref(), Some("arty"));
        assert_eq!(event_field(event, "fetch.transport").as_deref(), Some("hyper"));
        assert_eq!(event_field(event, "http.client.name").as_deref(), Some("books_client"));
    }
}

/// Ensures the loopback server cannot remain blocked in `accept`.
struct LoopbackServer {
    /// Address used to cancel a pending `accept` call.
    address: SocketAddr,
    /// Server thread, or `None` after a clean join.
    thread: Option<JoinHandle<()>>,
}

impl LoopbackServer {
    /// Creates a server guard for the supplied listener thread.
    fn new(address: SocketAddr, thread: JoinHandle<()>) -> Self {
        Self {
            address,
            thread: Some(thread),
        }
    }

    /// Joins the server thread after normal test completion.
    fn join(mut self) {
        let thread = self.thread.take();
        thread.unwrap().join().unwrap();
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };

        if !thread.is_finished() {
            _ = TcpStream::connect(self.address);
        }
        thread.join().unwrap();
    }
}

/// Returns the value of one captured event field as text.
fn event_field(event: &CapturedEvent, key: &str) -> Option<String> {
    event
        .dimensions()
        .into_iter()
        .find_map(|(field_key, value)| (field_key == key).then(|| value.to_string()))
}
