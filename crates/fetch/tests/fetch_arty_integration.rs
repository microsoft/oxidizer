// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies the public API behavior of the `fetch` Arty runtime integration.
//!
//! The suite covers `ArtyDeps` trait bounds, the `HttpClient::builder_arty` and
//! `HttpClient::new_arty` construction paths, end-to-end HTTP/1.1 requests over the Arty
//! transport, worker relocation, and emitted client telemetry events and dimensions.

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
        assert_eq!(event_field(event, "fetch.io").as_deref(), Some("mio"));
        assert_eq!(event_field(event, "http.client.name").as_deref(), Some("books_client"));
    }
}

#[cfg_attr(miri, ignore = "native tests cover OS sockets, Mio I/O, and platform TLS initialization")]
#[arty::test(workers = 2)]
async fn relocated_arty_client_initializes_destination_worker_io(context: Context) {
    let destination = context
        .control()
        .workers()
        .find(|worker| worker.id() != context.thread().id())
        .unwrap();
    let server = LoopbackServer::start(
        b"GET /relocated HTTP/1.1\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nRELOCATED",
    );
    let (sink, processor) = test_emitter(TEST_ID);
    let client = HttpClient::builder_arty(ArtyDeps::from_context(&context, GlobalPool::new(), sink))
        .insecure_allow_http()
        .supported_http_versions(&[http::Version::HTTP_11])
        .build();
    let uri = format!("http://{}/relocated", server.address());
    let source_worker_id = format!("{:?}", context.thread().id());
    let destination_worker_id = format!("{:?}", destination.id());

    let events = processor.events();
    assert!(events.iter().any(|event| {
        event.name() == "arty.mio.driver.started" && event_field(event, "worker.id").as_deref() == Some(source_worker_id.as_str())
    }));
    assert!(!events.iter().any(|event| {
        event.name() == "arty.mio.driver.started" && event_field(event, "worker.id").as_deref() == Some(destination_worker_id.as_str())
    }));

    let (worker_id, status_code, body) = context
        .scheduler()
        .spawn_at(&destination, (client, uri), |(client, uri)| async move {
            let response = client.get(uri).fetch().await.unwrap();
            let status_code = response.status().as_u16();
            let body = response.into_body().into_text().await.unwrap();

            (thread::current().id(), status_code, body)
        })
        .await
        .unwrap();

    assert_eq!(worker_id, destination.id());
    assert_eq!(status_code, StatusCode::OK.as_u16());
    assert_eq!(body, "RELOCATED");
    server.join();

    assert!(processor.events().iter().any(|event| {
        event.name() == "arty.mio.driver.started" && event_field(event, "worker.id").as_deref() == Some(destination_worker_id.as_str())
    }));
}

/// Serves one scripted HTTP/1.1 request on an OS-assigned loopback port.
///
/// The background worker coordinates shutdown on `Drop` without hiding an earlier test panic.
struct LoopbackServer {
    address: SocketAddr,
    /// Shares worker and `Drop` cleanup state under the invariant guarded by [`LoopbackState`].
    state: Arc<Mutex<LoopbackState>>,
    /// Keeps the background worker until `join` or `Drop` consumes it so it is joined at most once.
    thread: Option<JoinHandle<()>>,
}

/// Shares cleanup state between `serve_one` and [`LoopbackServer::drop`] under a `Mutex`.
///
/// Holding the lock prevents the worker from storing a socket or starting a read after `Drop`
/// sets `stopped`. This ensures that `Drop` either shuts down an active socket or wakes `accept`
/// cleanly.
struct LoopbackState {
    /// Stops a worker that wakes from `accept` during cleanup from beginning a request read.
    stopped: bool,
    /// Holds a clone of the accepted client socket so `Drop` can interrupt a request read.
    connection: Option<TcpStream>,
}

impl LoopbackServer {
    /// Binds a TCP listener on `127.0.0.1:0` and starts a background worker.
    ///
    /// The worker expects one request starting with `expected_request_line` and replies with
    /// `response`.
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

    /// Returns the bound loopback endpoint for the test client.
    fn address(&self) -> SocketAddr {
        self.address
    }

    /// Waits for the worker to finish and propagates any server panic.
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

/// Accepts one TCP connection and reads through the HTTP header terminator (`\r\n\r\n`).
///
/// The worker verifies that the request starts with `expected_request_line`, writes and flushes
/// `response`, and exits.
///
/// The socket read timeout is a last-chance watchdog for unexpected cleanup delays, not a normal
/// request deadline.
fn serve_one(listener: &TcpListener, state: &Mutex<LoopbackState>, expected_request_line: &[u8], response: &[u8]) {
    /// Clears the shared socket clone when `serve_one` returns or unwinds.
    ///
    /// This keeps [`LoopbackServer::drop`] from shutting down a stale socket clone.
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

/// Looks up the dimension named `key` on `event` and formats its value as text.
///
/// Returns `None` when the dimension is absent.
fn event_field(event: &CapturedEvent, key: &str) -> Option<String> {
    event
        .dimensions()
        .into_iter()
        .find_map(|(field_key, value)| (field_key == key).then(|| value.to_string()))
}
