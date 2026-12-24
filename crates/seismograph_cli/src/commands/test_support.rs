// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::{self, Read as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Instant;

use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy, Request, Response};
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint};
use seismograph_protocol::transport::{Connection, Listener};
use seismograph_protocol::{read_request, write_response};

pub(super) fn fixture() -> (MonitorIo, MonitorDescriptor, Listener) {
    let (io, _) = MonitorIo::new_mocked();
    let (descriptor, listener) = publish_monitor(&io);
    (io, descriptor, listener)
}

pub(super) fn publish_monitor(io: &MonitorIo) -> (MonitorDescriptor, Listener) {
    let directory = Directory::current(io).unwrap();
    let owner = directory.owner().clone();
    let instance_id = InstanceId::from_bytes([7; 16]);
    let descriptor = MonitorDescriptor {
        name: "worker".into(),
        instance: None,
        process_id: 42,
        instance_id,
        endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, 42, instance_id),
        owner,
    };
    io.publish_descriptor(&directory, &descriptor).unwrap();
    let listener = Listener::bind(io, &descriptor).unwrap();
    (descriptor, listener)
}

type Requests = mpsc::Receiver<Vec<(u64, Request)>>;

/// Coordinates a scripted monitor worker with the client fixture that finishes it.
pub(super) struct ScriptedServer {
    /// Receives the request log after every scripted conversation completes.
    requests: Requests,
    /// Runs the scripted monitor endpoint.
    worker: Option<thread::JoinHandle<()>>,
    /// Signals that the client cannot start any remaining conversations.
    client_done: Arc<AtomicBool>,
}

impl ScriptedServer {
    /// Signals that the client cannot start more conversations, then collects
    /// the requests and joins the scripted worker.
    pub(super) fn finish(mut self) -> Vec<(u64, Request)> {
        // Release publishes that the client has finished every conversation it
        // can start; the scripted accept loop acquires this before aborting.
        self.client_done.store(true, Ordering::Release);
        let worker = self.worker.take().unwrap();
        match testing::recv_with_watchdog(&self.requests) {
            Ok(requests) => {
                worker.join().unwrap();
                requests
            }
            // A disconnected worker has exited, so joining cannot stall and surfaces its panic.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                worker.join().unwrap();
                panic!("scripted server exited without sending requests");
            }
            // A timed-out worker may still be stalled, so joining would defeat the watchdog.
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("scripted server did not finish within the watchdog timeout");
            }
        }
    }
}

impl Drop for ScriptedServer {
    fn drop(&mut self) {
        // Release publishes that the client cannot start any more
        // conversations to the scripted accept loop that acquires this state.
        self.client_done.store(true, Ordering::Release);
    }
}

pub(super) fn serve(listener: Listener, conversations: Vec<Vec<(u64, Response)>>) -> ScriptedServer {
    serve_script(listener, conversations, false)
}

pub(super) fn accept_bounded(listener: &Listener) -> Connection {
    accept_bounded_while(listener, || false)
}

pub(super) fn accept_bounded_while(listener: &Listener, mut should_abort: impl FnMut() -> bool) -> Connection {
    // Nonblocking accept turns a missing connection into `WouldBlock`, allowing
    // the loop to inspect the abort state and watchdog deadline.
    listener.set_nonblocking(true).unwrap();
    let deadline = if testing::watchdogs_disabled() {
        None
    } else {
        Some(Instant::now() + testing::TEST_TIMEOUT)
    };
    loop {
        match listener.accept() {
            Ok(connection) => return connection,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                assert!(!should_abort(), "client worker finished before connecting");
                if let Some(deadline) = deadline {
                    assert!(Instant::now() < deadline, "client did not connect for the scripted conversation");
                }
                thread::yield_now();
            }
            Err(error) => panic!("scripted accept failed: {error}"),
        }
    }
}

pub(super) fn recv_worker<T>(receiver: &performables::sync::channel::Receiver<T>) -> T {
    if testing::watchdogs_disabled() {
        receiver.recv().expect("fixture did not complete")
    } else {
        receiver.recv_timeout(testing::TEST_TIMEOUT).expect("fixture did not complete")
    }
}

/// Yields until a described test phase completes.
///
/// The local deadline is disabled under Miri and mutation testing, where a
/// watchdog cannot reliably detect the missing transition.
pub(super) fn wait_until(description: &str, mut condition: impl FnMut() -> bool) {
    let deadline = (!testing::watchdogs_disabled()).then(|| Instant::now() + testing::TEST_TIMEOUT);
    while !condition() {
        if let Some(deadline) = deadline {
            assert!(Instant::now() < deadline, "timed out waiting for {description}");
        }
        thread::yield_now();
    }
}

pub(super) fn read_request_bounded(stream: &Connection) -> Result<(u64, Request), seismograph_protocol::Error> {
    let mut reader = stream.try_clone().unwrap();
    let (completed, completion) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = completed.send(read_request(&mut reader));
    });
    let result = testing::recv_with_watchdog(&completion);
    if result.is_err() {
        let _ = stream.close();
    }
    worker.join().unwrap();
    result.expect("client did not send the expected request within the fixture timeout")
}

fn read_to_end_bounded(stream: &Connection) -> io::Result<Vec<u8>> {
    let mut reader = stream.try_clone().unwrap();
    let (completed, completion) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut trailing = Vec::new();
        let result = reader.read_to_end(&mut trailing).map(|_| trailing);
        let _ = completed.send(result);
    });
    let result = testing::recv_with_watchdog(&completion);
    if result.is_err() {
        let _ = stream.close();
    }
    worker.join().unwrap();
    result.expect("client did not close the connection within the fixture timeout")
}

pub(super) fn serve_script(listener: Listener, conversations: Vec<Vec<(u64, Response)>>, disconnect_after_hello: bool) -> ScriptedServer {
    let (sender, receiver) = mpsc::channel();
    let client_done = Arc::new(AtomicBool::new(false));
    let worker_client_done = Arc::clone(&client_done);
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for (conversation_index, conversation) in conversations.into_iter().enumerate() {
            let disconnect = disconnect_after_hello && matches!(conversation.last(), Some((_, Response::Hello { .. })));
            let mut connection = accept_bounded_while(&listener, || {
                // Acquire observes the client's release-store of `client_done`.
                // Each value identifies the scripted conversation the client
                // omitted, rather than timing out inside the worker.
                assert!(
                    !worker_client_done.load(Ordering::Acquire),
                    "client finished before scripted conversation {conversation_index}"
                );
                false
            });
            for (response_id, response) in conversation {
                let request = read_request_bounded(&connection).unwrap();
                requests.push(request);
                write_response(&mut connection, response_id, &response).unwrap();
            }
            if disconnect {
                let request = read_request_bounded(&connection).unwrap();
                assert_eq!(request.0, 2);
                requests.push(request);
            } else {
                let trailing = read_to_end_bounded(&connection).unwrap();
                assert!(trailing.is_empty());
            }
        }
        sender.send(requests).unwrap();
    });
    ScriptedServer {
        requests: receiver,
        worker: Some(worker),
        client_done,
    }
}

pub(super) fn hello(descriptor: &MonitorDescriptor, recording: RecordingConfiguration) -> Response {
    Response::Hello {
        instance_id: descriptor.instance_id,
        recording,
    }
}

pub(super) fn full_configuration() -> RecordingConfiguration {
    let enabled = RecordingPolicy {
        enabled: true,
        capture_backtraces: true,
        sampling_one_in: 1,
    };
    RecordingConfiguration {
        allocations: enabled,
        general_events: enabled,
        arc_dereferences: enabled,
        runtime_tasks: enabled,
        io: enabled,
        cache: enabled,
        ..RecordingConfiguration::default()
    }
}
