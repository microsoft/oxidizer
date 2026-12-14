// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public behavior for the Arty runtime integration.

#![allow(clippy::unwrap_used, reason = "test code")]

testing_aids::init_tracing!();

use std::fmt::Debug;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use arty::task::Context;
use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch::arty::ArtyDeps;
use fetch::{HttpClient, StatusCode};
use observed::Sink;
use observed_testing::{CapturedEvent, TEST_ID, test_emitter};
use static_assertions::{assert_impl_all, assert_not_impl_any};

assert_impl_all!(ArtyDeps: Clone, Debug, Send, Sync, Unpin);
// `ArtyDeps` exposes `Clock`, `Scheduler`, `OpaqueMemory`, and `Sink` as public fields; those
// types hold interior mutability (`UnsafeCell`) or erased trait objects without unwind-safety
// bounds, so `ArtyDeps` intentionally does not implement `UnwindSafe` or `RefUnwindSafe`.
assert_not_impl_any!(ArtyDeps: Copy, RefUnwindSafe, UnwindSafe);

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
    let server = LoopbackServer::start(
        b"GET /books HTTP/1.1\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
    );
    let (sink, processor) = test_emitter(TEST_ID);
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&context, GlobalPool::new(), sink))
        .name("books_client")
        .insecure_allow_http()
        // The scripted loopback peer implements HTTP/1.1 only.
        .supported_http_versions(&[http::Version::HTTP_11])
        .build();

    let response = client.get(format!("http://{}/books", server.address())).fetch().await.unwrap();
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
        let mut matching_events = events.iter().filter(|event| event.name() == expected_event);
        let Some(event) = matching_events.next() else {
            panic!("missing telemetry event: {expected_event}");
        };
        assert!(matching_events.next().is_none(), "duplicate telemetry event: {expected_event}");
        assert_eq!(event_field(event, "fetch.runtime").as_deref(), Some("arty"));
        assert_eq!(event_field(event, "fetch.transport").as_deref(), Some("hyper"));
        assert_eq!(event_field(event, "http.client.name").as_deref(), Some("books_client"));
    }
}

/// Serves one scripted request while preserving the test's original panic during cleanup.
struct LoopbackServer {
    address: SocketAddr,
    state: Arc<Mutex<LoopbackState>>,
    /// Present until the test checks the server's normal completion.
    thread: Option<JoinHandle<()>>,
}

/// Coordinates cleanup between the server worker and its test-owned guard.
struct LoopbackState {
    /// Prevents a peer accepted during cleanup from starting another request read.
    stopped: bool,
    /// Lets fallback cleanup wake a worker already blocked on request input.
    connection: Option<TcpStream>,
}

impl LoopbackServer {
    /// Starts a one-shot server for the supplied request and response.
    fn start(expected_request_line: &'static [u8], response: &'static [u8]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(LoopbackState {
            stopped: false,
            connection: None,
        }));
        let thread = thread::spawn({
            let state = Arc::clone(&state);
            move || serve_one(&listener, &state, expected_request_line, response)
        });

        Self {
            address,
            state,
            thread: Some(thread),
        }
    }

    /// Returns the listener endpoint used by the client.
    fn address(&self) -> SocketAddr {
        self.address
    }

    /// Checks that the server completed without panicking.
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

        if thread.is_finished() {
            _ = thread.join();
            return;
        }

        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.stopped = true;
        if let Some(connection) = state.connection.take() {
            _ = connection.shutdown(Shutdown::Both);
            drop(state);
            _ = thread.join();
            return;
        }
        drop(state);

        // A successful loopback connection wakes a worker blocked in `accept`.
        // If it fails, detach rather than risk hiding the original test failure.
        if TcpStream::connect(self.address).is_ok() {
            _ = thread.join();
        }
    }
}

/// Serves one HTTP request, relying on the watchdog timeout only for unexpected cleanup delays.
fn serve_one(listener: &TcpListener, state: &Mutex<LoopbackState>, expected_request_line: &[u8], response: &[u8]) {
    /// Clears the test socket clone when the worker exits or unwinds.
    struct ClearConnection<'a> {
        state: &'a Mutex<LoopbackState>,
    }

    impl Drop for ClearConnection<'_> {
        fn drop(&mut self) {
            if let Ok(mut state) = self.state.lock() {
                state.connection = None;
            }
        }
    }

    let (stream, _) = listener.accept().unwrap();
    let Ok(mut state_guard) = state.lock() else {
        return;
    };
    if state_guard.stopped {
        return;
    }
    // A cloned socket lets fallback cleanup interrupt a read without taking ownership
    // of the stream used by the server worker.
    state_guard.connection = Some(stream.try_clone().unwrap());
    let _clear_connection = ClearConnection { state };
    drop(state_guard);

    // This is a last-chance watchdog, not a request deadline. Normal requests complete locally.
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();

    let mut stream = stream;
    let mut request = Vec::new();
    let mut buffer = [0; 1_024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let length = stream.read(&mut buffer).unwrap();
        if length == 0 {
            return;
        }
        request.extend_from_slice(&buffer[..length]);
    }

    assert!(request.starts_with(expected_request_line));
    stream.write_all(response).unwrap();
    stream.flush().unwrap();
}

/// Returns the value of one captured event field as text.
fn event_field(event: &CapturedEvent, key: &str) -> Option<String> {
    event
        .dimensions()
        .into_iter()
        .find_map(|(field_key, value)| (field_key == key).then(|| value.to_string()))
}
