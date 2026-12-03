// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public recording lifecycle contracts.

#![cfg(feature = "test-util")]
#![expect(clippy::panic, reason = "test fixture failures must stop the worker with their exact I/O error")]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::io::Read as _;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use seismograph_model::recording::{Client, Profile};
use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::{IoOperation, MonitorIo, MonitorIoControl};
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy, Request, Response, SnapshotOptions};
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint, MonitorOwner};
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
    assert_eq!(format!("{:?}", Client::default()), "Client { .. }");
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
    assert!(format!("{process:?}").contains("worker west/europe"));
    let recording = process.start_recording(Profile::full()).unwrap();
    assert_eq!(recording.profile(), Profile::full());
    assert_eq!(recording.process().recording_configuration(), full);
    assert_eq!(recording.process().descriptor(), &descriptor);
    assert!(format!("{recording:?}").contains("Recording"));
    let snapshot = recording.capture_snapshot().unwrap();
    assert_eq!(snapshot.as_bytes(), [1, 2, 3]);
    assert_eq!(snapshot.into_bytes(), [1, 2, 3]);
    recording.stop().unwrap();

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

#[test]
fn profiles_build_combine_and_round_trip_through_json() {
    let profile = Profile::default()
        .runtime_tasks(true)
        .io(true)
        .backtraces(true)
        .sampling_one_in(NonZeroU32::new(10).unwrap())
        .event_capacity_per_thread(NonZeroU32::new(2_048).unwrap());
    let json = serde_json::to_value(profile).unwrap();
    let rendered = serde_json::to_string_pretty(&json).unwrap();
    #[cfg(not(miri))]
    insta::assert_snapshot!(rendered, @r#"
    {
      "allocations": false,
      "arc_dereferences": false,
      "backtraces": true,
      "cache": false,
      "event_capacity_per_thread": 2048,
      "general_events": false,
      "io": true,
      "runtime_tasks": true,
      "sampling_one_in": 10
    }
    "#);
    #[cfg(miri)]
    assert_eq!(
        rendered,
        "{\n  \"allocations\": false,\n  \"arc_dereferences\": false,\n  \"backtraces\": true,\n  \"cache\": false,\n  \"event_capacity_per_thread\": 2048,\n  \"general_events\": false,\n  \"io\": true,\n  \"runtime_tasks\": true,\n  \"sampling_one_in\": 10\n}"
    );
    assert_eq!(serde_json::from_value::<Profile>(json).unwrap(), profile);
    for invalid in [
        serde_json::json!({"sampling_one_in": 0}),
        serde_json::json!({"event_capacity_per_thread": 0}),
        serde_json::json!({"unknown": true}),
    ] {
        serde_json::from_value::<Profile>(invalid).unwrap_err();
    }
}

#[test]
fn discovery_reports_invalid_entries_without_hiding_valid_processes() {
    let (io, control, descriptor, listener) = fixture();
    let directory = Directory::current(&io).unwrap();
    control.put_file(
        &directory.path().join("000-invalid.monitor"),
        descriptor.owner.clone(),
        b"invalid".to_vec(),
    );
    let (requests, worker) = serve(listener, vec![vec![(1, hello(&descriptor, RecordingConfiguration::default()))]]);

    let discovery = Client::with_io(io).discover().unwrap();
    assert_eq!(discovery.processes().len(), 1, "{discovery:?}");
    assert_eq!(discovery.processes()[0].process_id(), 42);
    assert_eq!(discovery.warnings().len(), 1);
    assert!(discovery.warnings()[0].contains("invalid Seismograph monitor descriptor"));
    requests.recv_timeout(Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
}

#[test]
fn discovery_reports_directory_enumeration_failures() {
    let (io, control) = MonitorIo::new_mocked();
    Directory::current(&io).unwrap();
    control.fail_next(IoOperation::Enumerate, std::io::Error::other("enumeration failed"));
    let discovery = Client::with_io(io).discover().unwrap();
    assert!(discovery.processes().is_empty());
    assert_eq!(discovery.warnings().len(), 1);
    assert!(discovery.warnings()[0].contains("enumeration failed"));
}

#[test]
fn discovery_continues_to_other_registries_after_directory_failures() {
    for enumerate_failure in [false, true] {
        let (io, control) = MonitorIo::new_mocked();
        let first = Directory::current(&io).unwrap();
        let first_owner = first.owner().clone();
        control.put_file(&first.path().join("invalid.monitor"), first.owner().clone(), b"invalid".to_vec());
        control.set_owner(other_owner(first.owner()));
        let failing = Directory::current(&io).unwrap();
        if !enumerate_failure {
            control.set_secure(failing.path(), false);
        }
        control.set_owner(first_owner);
        control.set_administrator(true);
        if enumerate_failure {
            control.fail_next(IoOperation::Enumerate, std::io::Error::other("enumeration failed"));
        }

        let discovery = Client::with_io(io).discover().unwrap();
        assert!(discovery.processes().is_empty(), "{discovery:?}");
        assert_eq!(discovery.warnings().len(), 2, "{discovery:?}");
        assert!(
            discovery
                .warnings()
                .iter()
                .any(|warning| warning.contains("invalid Seismograph monitor descriptor"))
        );
    }
}

#[test]
fn discovery_start_failures_and_stale_descriptors_are_distinct() {
    let (io, control) = MonitorIo::new_mocked();
    control.fail_next(IoOperation::DiscoverDirectories, std::io::Error::other("discovery unavailable"));
    assert!(
        Client::with_io(io)
            .discover()
            .unwrap_err()
            .to_string()
            .contains("discovery unavailable")
    );

    let (io, _control, _descriptor, listener) = fixture();
    drop(listener);
    assert_eq!(
        Client::with_io(io).target(42).unwrap_err().to_string(),
        "no live Seismograph monitor found for process 42"
    );
}

#[test]
fn discovery_turns_nonstale_handshake_errors_into_warnings() {
    let (io, _control, _descriptor, listener) = fixture();
    let (requests, worker) = serve(listener, vec![vec![(1, Response::Error("busy".into()))]]);
    let discovery = Client::with_io(io).discover().unwrap();
    assert!(discovery.processes().is_empty());
    assert_eq!(discovery.warnings().len(), 1);
    assert!(discovery.warnings()[0].contains("monitor rejected the request: busy"));
    requests.recv_timeout(Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
}

#[test]
fn target_handshake_reports_remote_identity_and_response_errors() {
    for (response, expected) in [
        (Response::Error("busy".into()), "monitor rejected the request: busy"),
        (
            Response::Hello {
                instance_id: InstanceId::from_bytes([9; 16]),
                recording: RecordingConfiguration::default(),
            },
            "monitor returned an unexpected response",
        ),
        (Response::Acknowledged, "monitor returned an unexpected response"),
    ] {
        let (io, _control, _descriptor, listener) = fixture();
        let (requests, worker) = serve(listener, vec![vec![(1, response)]]);
        assert_eq!(Client::with_io(io).target(42).unwrap_err().to_string(), expected);
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }
}

#[test]
fn lost_recording_acknowledgment_is_uncertain_and_can_be_cleaned_up() {
    let (io, _control, descriptor, listener) = fixture();
    let full = full_configuration();
    let (requests, worker) = serve_lost_ack(listener, descriptor, full);
    let process = Client::with_io(io).target(42).unwrap();
    let error = process.start_recording(Profile::full()).unwrap_err();
    assert!(error.may_have_started_recording());
    assert!(error.to_string().contains("applied but could not be confirmed"));
    process.stop_recording().unwrap();
    let requests = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(requests.contains(&(2, Request::SetRecording(full))));
    assert!(requests.contains(&(2, Request::SetRecording(RecordingConfiguration::default()))));
    worker.join().unwrap();
}

#[test]
fn recording_rejections_before_and_after_dispatch_remain_distinct() {
    for (second_conversation, expected) in [
        (
            vec![(1, Response::Error("authentication denied".into()))],
            "monitor rejected the request: authentication denied",
        ),
        (
            vec![
                (
                    1,
                    Response::Hello {
                        instance_id: InstanceId::from_bytes([7; 16]),
                        recording: RecordingConfiguration::default(),
                    },
                ),
                (2, Response::Error("recording denied".into())),
            ],
            "monitor rejected the request: recording denied",
        ),
    ] {
        let (io, _control, descriptor, listener) = fixture();
        let conversations = vec![
            vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
            second_conversation
                .into_iter()
                .map(|(id, response)| {
                    let response = match response {
                        Response::Hello { recording, .. } => hello(&descriptor, recording),
                        response => response,
                    };
                    (id, response)
                })
                .collect(),
        ];
        let (requests, worker) = serve(listener, conversations);
        let process = Client::with_io(io).target(42).unwrap();
        let error = process.start_recording(Profile::full()).unwrap_err();
        assert!(!error.may_have_started_recording());
        assert_eq!(error.to_string(), expected);
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }
}

#[test]
fn connection_closed_after_authentication_is_uncertain() {
    let (io, _control, descriptor, listener) = fixture();
    let (requests, worker) = serve_closing_after_authentication(listener, descriptor);
    let process = Client::with_io(io).target(42).unwrap();
    let error = process.start_recording(Profile::full()).unwrap_err();
    assert!(error.may_have_started_recording());
    assert!(error.to_string().contains("applied but could not be confirmed"));
    requests.recv_timeout(Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
}

#[test]
fn recording_updates_reject_wrong_acknowledgments_and_readback() {
    let full = full_configuration();
    for (conversations, expected) in [
        (
            vec![
                vec![(
                    1,
                    Response::Hello {
                        instance_id: InstanceId::from_bytes([7; 16]),
                        recording: RecordingConfiguration::default(),
                    },
                )],
                vec![
                    (
                        1,
                        Response::Hello {
                            instance_id: InstanceId::from_bytes([7; 16]),
                            recording: RecordingConfiguration::default(),
                        },
                    ),
                    (2, Response::Snapshot(Vec::new())),
                ],
            ],
            "recording configuration was applied but could not be confirmed: monitor returned an unexpected response",
        ),
        (
            vec![
                vec![(
                    1,
                    Response::Hello {
                        instance_id: InstanceId::from_bytes([7; 16]),
                        recording: RecordingConfiguration::default(),
                    },
                )],
                vec![
                    (
                        1,
                        Response::Hello {
                            instance_id: InstanceId::from_bytes([7; 16]),
                            recording: RecordingConfiguration::default(),
                        },
                    ),
                    (2, Response::Acknowledged),
                ],
                vec![(
                    1,
                    Response::Hello {
                        instance_id: InstanceId::from_bytes([7; 16]),
                        recording: RecordingConfiguration::default(),
                    },
                )],
            ],
            "recording configuration was applied but could not be confirmed: monitor did not retain the requested recording configuration",
        ),
        (
            vec![
                vec![(
                    1,
                    Response::Hello {
                        instance_id: InstanceId::from_bytes([7; 16]),
                        recording: RecordingConfiguration::default(),
                    },
                )],
                vec![
                    (
                        1,
                        Response::Hello {
                            instance_id: InstanceId::from_bytes([7; 16]),
                            recording: RecordingConfiguration::default(),
                        },
                    ),
                    (3, Response::Acknowledged),
                ],
            ],
            "recording configuration was applied but could not be confirmed: monitor returned an unexpected response",
        ),
    ] {
        let (io, _control, descriptor, listener) = fixture();
        let conversations = conversations
            .into_iter()
            .map(|conversation| {
                conversation
                    .into_iter()
                    .map(|(id, response)| {
                        let response = match response {
                            Response::Hello { recording, .. } => hello(&descriptor, recording),
                            response => response,
                        };
                        (id, response)
                    })
                    .collect()
            })
            .collect();
        let (requests, worker) = serve(listener, conversations);
        let process = Client::with_io(io).target(42).unwrap();
        assert_eq!(process.start_recording(Profile::full()).unwrap_err().to_string(), expected);
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(observed.contains(&(2, Request::SetRecording(full))));
        worker.join().unwrap();
    }
}

#[test]
fn acknowledged_recording_with_a_close_failure_is_uncertain() {
    let (io, control, descriptor, listener) = fixture();
    let full = full_configuration();
    let (requests, worker) = serve(
        listener,
        vec![
            vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
            vec![
                (1, hello(&descriptor, RecordingConfiguration::default())),
                (2, Response::Acknowledged),
            ],
        ],
    );
    let process = Client::with_io(io).target(42).unwrap();
    control.fail_next(IoOperation::Close, std::io::Error::other("close failed"));
    let error = process.start_recording(Profile::full()).unwrap_err();
    assert!(error.may_have_started_recording());
    assert!(error.to_string().contains("close failed"));
    assert!(
        requests
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .contains(&(2, Request::SetRecording(full)))
    );
    worker.join().unwrap();
}

#[test]
fn invalid_profile_limits_fail_before_recording_dispatch() {
    for profile in [
        Profile::default()
            .runtime_tasks(true)
            .sampling_one_in(NonZeroU32::new(1_048_576).unwrap()),
        Profile::default()
            .runtime_tasks(true)
            .event_capacity_per_thread(NonZeroU32::new(64).unwrap()),
        Profile::default()
            .runtime_tasks(true)
            .event_capacity_per_thread(NonZeroU32::new(1_048_576).unwrap()),
    ] {
        profile.validate().unwrap();
    }

    let invalid = [
        (Profile::default(), "at least one recording category must be enabled"),
        (
            Profile::default()
                .runtime_tasks(true)
                .sampling_one_in(NonZeroU32::new(1_048_577).unwrap()),
            "sampling_one_in must not exceed 1048576",
        ),
        (
            Profile::default()
                .runtime_tasks(true)
                .event_capacity_per_thread(NonZeroU32::new(65).unwrap()),
            "event_capacity_per_thread must be a power of two from 64 through 1048576",
        ),
        (
            Profile::default()
                .runtime_tasks(true)
                .event_capacity_per_thread(NonZeroU32::new(32).unwrap()),
            "event_capacity_per_thread must be a power of two from 64 through 1048576",
        ),
        (
            Profile::default()
                .runtime_tasks(true)
                .event_capacity_per_thread(NonZeroU32::new(2_097_152).unwrap()),
            "event_capacity_per_thread must be a power of two from 64 through 1048576",
        ),
    ];
    for (profile, expected) in invalid {
        assert!(profile.validate().unwrap_err().to_string().contains(expected));

        let (io, _control, descriptor, listener) = fixture();
        let (requests, worker) = serve(listener, vec![vec![(1, hello(&descriptor, RecordingConfiguration::default()))]]);
        let process = Client::with_io(io).target(42).unwrap();
        assert!(process.start_recording(profile).unwrap_err().to_string().contains(expected));
        assert_eq!(requests.recv_timeout(Duration::from_secs(2)).unwrap(), [(1, Request::Hello)]);
        worker.join().unwrap();
    }
}

#[test]
fn snapshot_capture_rejects_remote_wrong_id_and_wrong_response() {
    for (response_id, response, expected) in [
        (
            2,
            Response::Error("capture busy".into()),
            "monitor rejected the request: capture busy",
        ),
        (3, Response::Snapshot(vec![1]), "monitor returned an unexpected response"),
        (2, Response::Acknowledged, "monitor returned an unexpected response"),
    ] {
        let (io, _control, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![(1, hello(&descriptor, RecordingConfiguration::default())), (response_id, response)],
            ],
        );
        let process = Client::with_io(io).target(42).unwrap();
        assert_eq!(process.capture_snapshot().unwrap_err().to_string(), expected);
        let observed = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(observed.last(), Some(&(2, Request::CaptureSnapshot(SnapshotOptions::default()))));
        worker.join().unwrap();
    }
}

#[test]
fn authenticated_commands_reject_remote_and_wrong_handshakes() {
    for (response, expected) in [
        (
            Response::Error("authentication busy".into()),
            "monitor rejected the request: authentication busy",
        ),
        (
            Response::Hello {
                instance_id: InstanceId::from_bytes([9; 16]),
                recording: RecordingConfiguration::default(),
            },
            "monitor returned an unexpected response",
        ),
    ] {
        let (io, _control, descriptor, listener) = fixture();
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, hello(&descriptor, RecordingConfiguration::default()))],
                vec![(1, response)],
            ],
        );
        let process = Client::with_io(io).target(42).unwrap();
        assert_eq!(process.capture_snapshot().unwrap_err().to_string(), expected);
        assert_eq!(
            requests.recv_timeout(Duration::from_secs(2)).unwrap().last(),
            Some(&(1, Request::Hello))
        );
        worker.join().unwrap();
    }
}

#[test]
fn target_skips_other_live_processes_before_connecting_to_the_requested_one() {
    let (io, _) = MonitorIo::new_mocked();
    let directory = Directory::current(&io).unwrap();
    let owner = directory.owner().clone();
    let descriptor = |name: &str, process_id, byte| {
        let instance_id = InstanceId::from_bytes([byte; 16]);
        MonitorDescriptor {
            name: name.into(),
            instance: None,
            process_id,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
            owner: owner.clone(),
        }
    };
    let other = descriptor("other", 41, 1);
    let requested = descriptor("requested", 42, 2);
    for descriptor in [&other, &requested] {
        io.publish_descriptor(&directory, descriptor).unwrap();
    }
    let (other_contacted, other_done, other_worker) = serve_optional(Listener::bind(&io, &other).unwrap(), other.clone());
    let (requested_contacted, requested_done, requested_worker) =
        serve_optional(Listener::bind(&io, &requested).unwrap(), requested.clone());

    assert_eq!(Client::with_io(io).target(42).unwrap().process_id(), 42);
    other_done.store(true, Ordering::Release);
    requested_done.store(true, Ordering::Release);
    assert!(!other_contacted.recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(requested_contacted.recv_timeout(Duration::from_secs(2)).unwrap());
    other_worker.join().unwrap();
    requested_worker.join().unwrap();
}

fn fixture() -> (MonitorIo, MonitorIoControl, MonitorDescriptor, Listener) {
    let (io, control) = MonitorIo::new_mocked();
    let directory = Directory::current(&io).unwrap();
    let owner = directory.owner().clone();
    let instance_id = InstanceId::from_bytes([7; 16]);
    let descriptor = MonitorDescriptor {
        name: "worker west/europe".into(),
        instance: Some("blue".into()),
        process_id: 42,
        instance_id,
        endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, 42, instance_id),
        owner,
    };
    io.publish_descriptor(&directory, &descriptor).unwrap();
    let listener = Listener::bind(&io, &descriptor).unwrap();
    (io, control, descriptor, listener)
}

type Requests = mpsc::Receiver<Vec<(u64, Request)>>;

fn serve(listener: Listener, conversations: Vec<Vec<(u64, Response)>>) -> (Requests, thread::JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for conversation in conversations {
            let mut connection = listener.accept().unwrap();
            connection.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            for (response_id, response) in conversation {
                let request = read_request(&mut connection).unwrap();
                requests.push(request);
                write_response(&mut connection, response_id, &response).unwrap();
            }
            let mut trailing = Vec::new();
            connection.read_to_end(&mut trailing).unwrap();
            assert!(trailing.is_empty());
        }
        sender.send(requests).unwrap();
    });
    (receiver, worker)
}

fn serve_optional(listener: Listener, descriptor: MonitorDescriptor) -> (mpsc::Receiver<bool>, Arc<AtomicBool>, thread::JoinHandle<()>) {
    listener.set_nonblocking(true).unwrap();
    let (sender, receiver) = mpsc::channel();
    let done = Arc::new(AtomicBool::new(false));
    let worker_done = Arc::clone(&done);
    let worker = thread::spawn(move || {
        let mut connection = loop {
            match listener.accept() {
                Ok(connection) => break Some(connection),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && !worker_done.load(Ordering::Acquire) => {
                    thread::yield_now();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break None,
                Err(error) => panic!("test listener failed: {error}"),
            }
        };
        let Some(mut connection) = connection.take() else {
            sender.send(false).unwrap();
            return;
        };
        connection.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(read_request(&mut connection).unwrap(), (1, Request::Hello));
        write_response(&mut connection, 1, &hello(&descriptor, RecordingConfiguration::default())).unwrap();
        let mut trailing = Vec::new();
        connection.read_to_end(&mut trailing).unwrap();
        assert!(trailing.is_empty());
        sender.send(true).unwrap();
    });
    (receiver, done, worker)
}

fn serve_lost_ack(listener: Listener, descriptor: MonitorDescriptor, full: RecordingConfiguration) -> (Requests, thread::JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();

        let mut target = listener.accept().unwrap();
        target.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = read_request(&mut target).unwrap();
        requests.push(request.clone());
        write_response(&mut target, request.0, &hello(&descriptor, RecordingConfiguration::default())).unwrap();
        let mut trailing = Vec::new();
        target.read_to_end(&mut trailing).unwrap();
        assert!(trailing.is_empty());

        let mut start = listener.accept().unwrap();
        start.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = read_request(&mut start).unwrap();
        requests.push(request.clone());
        write_response(&mut start, request.0, &hello(&descriptor, RecordingConfiguration::default())).unwrap();
        requests.push(read_request(&mut start).unwrap());
        drop(start);

        let mut stop = listener.accept().unwrap();
        stop.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = read_request(&mut stop).unwrap();
        requests.push(request.clone());
        write_response(&mut stop, request.0, &hello(&descriptor, full)).unwrap();
        let request = read_request(&mut stop).unwrap();
        requests.push(request.clone());
        write_response(&mut stop, request.0, &Response::Acknowledged).unwrap();
        trailing.clear();
        stop.read_to_end(&mut trailing).unwrap();
        assert!(trailing.is_empty());

        let mut verify = listener.accept().unwrap();
        verify.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = read_request(&mut verify).unwrap();
        requests.push(request.clone());
        write_response(&mut verify, request.0, &hello(&descriptor, RecordingConfiguration::default())).unwrap();
        trailing.clear();
        verify.read_to_end(&mut trailing).unwrap();
        assert!(trailing.is_empty());

        sender.send(requests).unwrap();
    });
    (receiver, worker)
}

fn serve_closing_after_authentication(listener: Listener, descriptor: MonitorDescriptor) -> (Requests, thread::JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();

        let mut target = listener.accept().unwrap();
        target.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = read_request(&mut target).unwrap();
        requests.push(request.clone());
        write_response(&mut target, request.0, &hello(&descriptor, RecordingConfiguration::default())).unwrap();
        let mut trailing = Vec::new();
        target.read_to_end(&mut trailing).unwrap();
        assert!(trailing.is_empty());

        let mut start = listener.accept().unwrap();
        start.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let request = read_request(&mut start).unwrap();
        requests.push(request.clone());
        write_response(&mut start, request.0, &hello(&descriptor, RecordingConfiguration::default())).unwrap();
        drop(start);

        sender.send(requests).unwrap();
    });
    (receiver, worker)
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

fn other_owner(owner: &MonitorOwner) -> MonitorOwner {
    match owner {
        MonitorOwner::UnixUser(_) => MonitorOwner::UnixUser(1),
        MonitorOwner::WindowsSid(_) => MonitorOwner::WindowsSid("S-1-5-21-1-2-3-1".into()),
    }
}
