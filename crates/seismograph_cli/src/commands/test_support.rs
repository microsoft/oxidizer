// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::Read as _;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy, Request, Response};
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint};
use seismograph_protocol::transport::Listener;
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

pub(super) fn serve(listener: Listener, conversations: Vec<Vec<(u64, Response)>>) -> (Requests, thread::JoinHandle<()>) {
    serve_script(listener, conversations, false)
}

pub(super) fn serve_script(
    listener: Listener,
    conversations: Vec<Vec<(u64, Response)>>,
    disconnect_after_hello: bool,
) -> (Requests, thread::JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for conversation in conversations {
            let disconnect = disconnect_after_hello && matches!(conversation.last(), Some((_, Response::Hello { .. })));
            let mut connection = listener.accept().unwrap();
            connection.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            for (response_id, response) in conversation {
                let request = read_request(&mut connection).unwrap();
                requests.push(request);
                write_response(&mut connection, response_id, &response).unwrap();
            }
            if disconnect {
                let request = read_request(&mut connection).unwrap();
                assert_eq!(request.0, 2);
                requests.push(request);
            } else {
                let mut trailing = Vec::new();
                connection.read_to_end(&mut trailing).unwrap();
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
