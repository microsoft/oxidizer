// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::{self, Read as _};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy, Request, Response};
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint};
use seismograph_protocol::transport::{Connection, Listener};
use seismograph_protocol::{read_request, write_response};

const FIXTURE_TIMEOUT: Duration = Duration::from_secs(5);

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

pub(super) fn serve(listener: Listener, conversations: Vec<Vec<(u64, Response)>>) -> (Requests, thread::JoinHandle<()>) {
    serve_script(listener, conversations, false)
}

pub(super) fn accept_bounded(listener: &Listener) -> Connection {
    let deadline = Instant::now() + FIXTURE_TIMEOUT;
    loop {
        match listener.accept() {
            Ok(stream) => return stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "client did not connect for the scripted conversation");
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("scripted accept failed: {error}"),
        }
    }
}

pub(super) fn read_request_bounded(stream: &Connection) -> Result<(u64, Request), seismograph_protocol::Error> {
    let mut reader = stream.try_clone().unwrap();
    let (completed, completion) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = completed.send(read_request(&mut reader));
    });
    let result = completion.recv_timeout(FIXTURE_TIMEOUT);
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
    let result = completion.recv_timeout(FIXTURE_TIMEOUT);
    if result.is_err() {
        let _ = stream.close();
    }
    worker.join().unwrap();
    result.expect("client did not close the connection within the fixture timeout")
}

pub(super) fn serve_script(
    listener: Listener,
    conversations: Vec<Vec<(u64, Response)>>,
    disconnect_after_hello: bool,
) -> (Requests, thread::JoinHandle<()>) {
    listener.set_nonblocking(true).unwrap();
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for conversation in conversations {
            let disconnect = disconnect_after_hello && matches!(conversation.last(), Some((_, Response::Hello { .. })));
            let mut connection = accept_bounded(&listener);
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
    (receiver, worker)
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
