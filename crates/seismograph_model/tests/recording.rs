// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public recording lifecycle contracts.

#![cfg(feature = "test-util")]

use std::io::Read as _;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use seismograph_model::recording::{Client, Profile};
use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy, Request, Response, SnapshotOptions};
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint};
use seismograph_protocol::transport::Listener;
use seismograph_protocol::{read_request, write_response};

#[test]
fn full_profile_records_every_category_and_supports_the_complete_lifecycle() {
    let (io, _) = MonitorIo::new_mocked();
    let directory = Directory::current(&io).unwrap();
    let owner = directory.owner().clone();
    let descriptor = MonitorDescriptor {
        name: "worker west/europe".into(),
        instance: Some("blue".into()),
        process_id: 42,
        instance_id: InstanceId::from_bytes([7; 16]),
        endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, 42, InstanceId::from_bytes([7; 16])),
        owner,
    };
    io.publish_descriptor(&directory, &descriptor).unwrap();
    let listener = Listener::bind(&io, &descriptor).unwrap();
    let full = full_configuration();
    let conversations = vec![
        vec![hello(&descriptor, RecordingConfiguration::default())],
        vec![hello(&descriptor, RecordingConfiguration::default()), Response::Acknowledged],
        vec![hello(&descriptor, full)],
        vec![hello(&descriptor, full), Response::Snapshot(vec![1, 2, 3])],
        vec![hello(&descriptor, full), Response::Acknowledged],
        vec![hello(&descriptor, RecordingConfiguration::default())],
    ];
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for conversation in conversations {
            let mut connection = listener.accept().unwrap();
            connection.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            for response in conversation {
                let (request_id, request) = read_request(&mut connection).unwrap();
                requests.push((request_id, request));
                write_response(&mut connection, request_id, &response).unwrap();
            }
            let mut trailing = Vec::new();
            connection.read_to_end(&mut trailing).unwrap();
            assert!(trailing.is_empty());
        }
        sender.send(requests).unwrap();
    });

    let client = Client::with_io(io);
    let discovery = client.discover().unwrap();
    assert!(discovery.warnings().is_empty());
    let process = discovery.into_processes().into_iter().next().unwrap();
    assert_eq!(
        (process.name(), process.instance(), process.process_id(), process.instance_id()),
        (
            "worker west/europe",
            Some("blue"),
            42,
            "07070707070707070707070707070707".to_owned()
        )
    );
    let recording = process.start_recording(Profile::Full).unwrap();
    assert_eq!(recording.profile(), Profile::Full);
    drop(recording);
    assert_eq!(process.capture_snapshot().unwrap().into_bytes(), [1, 2, 3]);
    process.stop_recording().unwrap();

    let requests = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
    assert_eq!(
        requests,
        [
            (1, Request::Hello),
            (1, Request::Hello),
            (2, Request::SetRecording(full)),
            (1, Request::Hello),
            (1, Request::Hello),
            (2, Request::CaptureSnapshot(SnapshotOptions::default())),
            (1, Request::Hello),
            (2, Request::SetRecording(RecordingConfiguration::default())),
            (1, Request::Hello),
        ]
    );
}

#[test]
fn targeting_rejects_zero_and_reports_a_missing_process() {
    let (io, _) = MonitorIo::new_mocked();
    let client = Client::with_io(io);

    assert_eq!(client.target(0).unwrap_err().to_string(), "process ID must be greater than zero");
    assert_eq!(
        client.target(42).unwrap_err().to_string(),
        "no live Seismograph monitor found for process 42"
    );
}

fn hello(descriptor: &MonitorDescriptor, recording: RecordingConfiguration) -> Response {
    Response::Hello {
        instance_id: descriptor.instance_id,
        recording,
    }
}

fn full_configuration() -> RecordingConfiguration {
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
