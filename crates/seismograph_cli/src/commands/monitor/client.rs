// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use std::io;
#[cfg(test)]
use std::io::Write as _;
use std::path::PathBuf;
#[cfg(test)]
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

use seismograph_protocol::io::MonitorIo;
#[cfg(test)]
use seismograph_protocol::message::{RecorderActivity, Request, Response};
use seismograph_protocol::message::{RecordingConfiguration, SnapshotOptions};
use seismograph_protocol::monitor::MonitorDescriptor;
#[cfg(test)]
use seismograph_protocol::transport::Connection;
#[cfg(test)]
use seismograph_protocol::{read_control_response, write_request};

use super::super::control;
#[cfg(test)]
use super::super::control::TimedConnection as ClientConnection;
use super::Error;
use super::app::Instance;
use super::live_activity::RecorderUpdate;

#[derive(Default)]
pub(super) struct Discovery {
    pub(super) instances: Vec<Instance>,
    pub(super) warnings: Vec<String>,
}

impl From<Vec<Instance>> for Discovery {
    fn from(instances: Vec<Instance>) -> Self {
        Self {
            instances,
            warnings: Vec::new(),
        }
    }
}

pub(super) fn discover(io: &MonitorIo) -> Result<Discovery, Error> {
    Ok(with_server_versions(io, control::discover(io)?))
}

fn with_server_versions(io: &MonitorIo, shared: control::Discovery) -> Discovery {
    let mut discovery = Discovery {
        warnings: shared.warnings,
        ..Discovery::default()
    };
    for monitor in shared.monitors {
        let descriptor = monitor.descriptor;
        match server_version(io, &descriptor) {
            Ok(server_version) => discovery.instances.push(Instance {
                descriptor,
                recording: monitor.recording,
                server_version: Some(server_version),
            }),
            Err(error) => {
                discovery.warnings.push(format!("{}: {error}", descriptor.endpoint));
            }
        }
    }
    discovery
}

pub(super) fn set_recording(
    io: &MonitorIo,
    descriptor: &MonitorDescriptor,
    configuration: RecordingConfiguration,
) -> Result<RecordingConfiguration, Error> {
    control::set_recording(io, descriptor, configuration).map_err(Into::into)
}

pub(super) fn capture_snapshot(io: &MonitorIo, descriptor: &MonitorDescriptor, options: SnapshotOptions) -> Result<Vec<u8>, Error> {
    control::capture_snapshot(io, descriptor, options).map_err(Into::into)
}

pub(super) fn capture_snapshot_and_stop(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<Vec<u8>, Error> {
    control::capture_snapshot_and_stop(io, descriptor).map_err(Into::into)
}

pub(super) fn clear_event_buffers(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<(), Error> {
    control::clear_event_buffers(io, descriptor).map_err(Into::into)
}

pub(super) fn recorder_activity(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<RecorderUpdate, Error> {
    control::recorder_activity(io, descriptor).map_err(Into::into)
}

pub(super) fn save_snapshot(io: &MonitorIo, descriptor: &MonitorDescriptor, bytes: &[u8]) -> Result<PathBuf, Error> {
    let directory = std::path::Path::new(".");
    save_snapshot_to(io, directory, descriptor, bytes, io.system_time())
}

fn save_snapshot_to(
    io: &MonitorIo,
    directory: &std::path::Path,
    descriptor: &MonitorDescriptor,
    bytes: &[u8],
    saved_at: SystemTime,
) -> Result<PathBuf, Error> {
    let timestamp = saved_at
        .duration_since(UNIX_EPOCH)
        .map_err(|error| Error::Clock(error.to_string()))?
        .as_nanos();
    let name = control::sanitize_file_name_component(&descriptor.name);
    let path = directory.join(format!("{name}-{}-{timestamp}.seismograph", descriptor.process_id));
    io.write_snapshot(&path, bytes).map_err(Error::Io)?;
    Ok(path)
}

pub(super) fn handshake(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<RecordingConfiguration, Error> {
    control::handshake(io, descriptor).map_err(Into::into)
}

fn server_version(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<String, Error> {
    control::server_version(io, descriptor).map_err(Into::into)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod io_tests;

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use seismograph_protocol::discovery::Directory;
    use seismograph_protocol::io::{IoOperation, MonitorIoControl};
    use seismograph_protocol::message::{EventBufferDisposition, RecorderStatistics, RecordingPolicy};
    use seismograph_protocol::monitor::{InstanceId, MonitorEndpoint};
    use seismograph_protocol::transport::Listener;
    use seismograph_protocol::write_response;

    use super::*;
    use crate::commands::test_support::{accept_bounded, read_request_bounded, serve_script};

    type ScriptedServer = (
        MonitorIo,
        MonitorDescriptor,
        mpsc::Receiver<Vec<(u64, Request)>>,
        thread::JoinHandle<()>,
    );

    fn serve_raw_after_hello(
        expected: Request,
        action: impl FnOnce(&MonitorIoControl, Connection) + Send + 'static,
    ) -> (MonitorIo, MonitorDescriptor, thread::JoinHandle<()>) {
        let (io, control) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let descriptor = descriptor_in(&directory, "worker", InstanceId::from_bytes([1; 16]));
        let listener = Listener::bind(&io, &descriptor).unwrap();
        listener.set_nonblocking(true).unwrap();
        let reply = hello(RecordingConfiguration::default());
        let worker = thread::spawn(move || {
            let mut connection = accept_bounded(&listener);
            assert_eq!(read_request_bounded(&connection).unwrap(), (1, Request::Hello));
            write_response(&mut connection, 1, &reply).unwrap();
            assert_eq!(read_request_bounded(&connection).unwrap(), (2, expected));
            action(&control, connection);
        });
        (io, descriptor, worker)
    }

    fn wait_for_client_read(control: &MonitorIoControl) {
        let waits = || {
            control
                .operations()
                .iter()
                .filter(|operation| **operation == IoOperation::Wait)
                .count()
        };
        let before = waits();
        control.advance_time(Duration::ZERO);
        let watchdog = Instant::now() + Duration::from_secs(5);
        while waits() <= before {
            assert!(Instant::now() < watchdog, "client did not block on its response read");
            thread::yield_now();
        }
    }

    fn descriptor_in(directory: &Directory, name: &str, instance_id: InstanceId) -> MonitorDescriptor {
        let owner = directory.owner().clone();
        MonitorDescriptor {
            name: name.into(),
            instance: Some("test".into()),
            process_id: 42,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, 42, instance_id),
            owner,
        }
    }

    fn serve(conversations: Vec<Vec<(u64, Response)>>) -> ScriptedServer {
        scripted_server(conversations, false)
    }

    fn serve_closing_after_handshake(conversations: Vec<Vec<(u64, Response)>>) -> ScriptedServer {
        scripted_server(conversations, true)
    }

    fn scripted_server(conversations: Vec<Vec<(u64, Response)>>, disconnect: bool) -> ScriptedServer {
        let (io, _) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let descriptor = descriptor_in(&directory, "worker", InstanceId::from_bytes([1; 16]));
        let listener = Listener::bind(&io, &descriptor).unwrap();
        let (requests, worker) = serve_script(listener, conversations, disconnect);
        (io, descriptor, requests, worker)
    }

    #[test]
    fn lifecycle_commands_use_distinct_authenticated_requests() {
        let hello = Response::Hello {
            instance_id: InstanceId::from_bytes([1; 16]),
            recording: RecordingConfiguration::default(),
        };
        let (io, descriptor, requests, worker) = serve(vec![
            vec![(1, hello.clone()), (2, Response::Snapshot(vec![42]))],
            vec![(1, hello), (2, Response::Acknowledged)],
        ]);
        assert_eq!(capture_snapshot_and_stop(&io, &descriptor).unwrap(), vec![42]);
        clear_event_buffers(&io, &descriptor).unwrap();
        let requests = requests.recv_timeout(Duration::from_secs(3)).unwrap();
        worker.join().unwrap();
        assert_eq!(
            requests,
            [
                (1, Request::Hello),
                (2, Request::CaptureSnapshotAndStop),
                (1, Request::Hello),
                (2, Request::ClearEventBuffers)
            ]
        );
    }

    #[test]
    fn interrupted_stop_and_clear_report_errors_without_retrying() {
        let hello = Response::Hello {
            instance_id: InstanceId::from_bytes([1; 16]),
            recording: RecordingConfiguration::default(),
        };
        let (io, descriptor, requests, worker) = serve_closing_after_handshake(vec![vec![(1, hello.clone())], vec![(1, hello)]]);
        let stop = capture_snapshot_and_stop(&io, &descriptor).unwrap_err();
        let clear = clear_event_buffers(&io, &descriptor).unwrap_err();
        let requests = requests.recv_timeout(Duration::from_secs(3)).unwrap();
        worker.join().unwrap();
        assert!(matches!(stop, Error::Protocol(_)));
        assert!(matches!(clear, Error::Protocol(_)));
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[1], (2, Request::CaptureSnapshotAndStop));
        assert_eq!(requests[3], (2, Request::ClearEventBuffers));
    }

    #[test]
    fn lifecycle_commands_reject_wrong_response_variants() {
        let hello = Response::Hello {
            instance_id: InstanceId::from_bytes([1; 16]),
            recording: RecordingConfiguration::default(),
        };
        let (io, descriptor, requests, worker) = serve(vec![
            vec![(1, hello.clone()), (2, Response::Acknowledged)],
            vec![(1, hello), (2, Response::Snapshot(Vec::new()))],
        ]);

        assert!(matches!(
            capture_snapshot_and_stop(&io, &descriptor),
            Err(Error::UnexpectedResponse)
        ));
        assert!(matches!(clear_event_buffers(&io, &descriptor), Err(Error::UnexpectedResponse)));
        requests.recv_timeout(Duration::from_secs(3)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn continue_uses_the_retain_request() {
        let (io, descriptor, requests, worker) = serve(vec![vec![
            (
                1,
                Response::Hello {
                    instance_id: InstanceId::from_bytes([1; 16]),
                    recording: RecordingConfiguration::default(),
                },
            ),
            (2, Response::Snapshot(vec![7])),
        ]]);
        assert_eq!(capture_snapshot(&io, &descriptor, SnapshotOptions::default()).unwrap(), vec![7]);
        let requests = requests.recv_timeout(Duration::from_secs(3)).unwrap();
        worker.join().unwrap();
        assert_eq!(requests[1], (2, Request::CaptureSnapshot(SnapshotOptions::default())));
    }

    fn hello(recording: RecordingConfiguration) -> Response {
        Response::Hello {
            instance_id: InstanceId::from_bytes([1; 16]),
            recording,
        }
    }

    #[test]
    fn version_query_rejects_missing_remote_and_unexpected_responses() {
        let (io, descriptor, requests, worker) = serve_closing_after_handshake(vec![vec![(1, hello(RecordingConfiguration::default()))]]);
        assert!(matches!(server_version(&io, &descriptor), Err(Error::Protocol(_))));
        assert_eq!(requests.recv().unwrap()[1], (2, Request::ReadServerVersion));
        worker.join().unwrap();

        for (id, response, expected) in [
            (
                2,
                Response::Error("version unavailable".into()),
                "monitor rejected the request: version unavailable",
            ),
            (
                3,
                Response::ServerVersion("9.8.7".into()),
                "monitor returned an unexpected response",
            ),
            (2, Response::Acknowledged, "monitor returned an unexpected response"),
        ] {
            let (io, descriptor, requests, worker) = serve(vec![vec![(1, hello(RecordingConfiguration::default())), (id, response)]]);
            assert_eq!(server_version(&io, &descriptor).unwrap_err().to_string(), expected);
            requests.recv().unwrap();
            worker.join().unwrap();
        }
    }

    #[test]
    fn version_query_does_not_hide_partial_frames_malformed_payloads_or_timeouts() {
        for bytes in [b"SGMP".to_vec(), {
            let mut bytes = Vec::new();
            write_response(&mut bytes, 2, &Response::ServerVersion("1.2.3".into())).unwrap();
            // The frame remains complete, but its string claims more bytes than exist.
            bytes[20] = 0xff;
            bytes
        }] {
            let (io, descriptor, worker) = serve_raw_after_hello(Request::ReadServerVersion, move |_, mut server| {
                server.write_all(&bytes).unwrap();
            });
            assert!(matches!(server_version(&io, &descriptor), Err(Error::Protocol(_))));
            worker.join().unwrap();
        }
        let (done_tx, done_rx) = mpsc::channel();
        let (io, descriptor, worker) = serve_raw_after_hello(Request::ReadServerVersion, move |control, _server| {
            wait_for_client_read(control);
            control.advance_time(Duration::from_secs(10));
            let _ = done_rx.recv_timeout(Duration::from_secs(1));
        });

        assert!(matches!(
            server_version(&io, &descriptor),
            Err(Error::Protocol(seismograph_protocol::Error::Io(error))) if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
        ));
        let _ = done_tx.send(());
        worker.join().unwrap();
    }

    #[test]
    fn live_activity_uses_detailed_counts_and_authoritative_configuration() {
        use seismograph_protocol::message::{EventClassCounts, ThreadRecorderStatistics};
        let activity = RecorderActivity {
            session_id: 7,
            statistics: RecorderStatistics {
                thread_count: 1,
                total_events: 100,
                retained_events: 64,
                lost_events: 36,
                event_capacity_per_thread: 64,
                ..RecorderStatistics::default()
            },
            class_events: EventClassCounts {
                general_events: 100,
                ..EventClassCounts::default()
            },
            threads: vec![ThreadRecorderStatistics {
                thread_id: 9,
                name: "worker".into(),
                total_events: 100,
                retained_events: 64,
                lost_events: 36,
                event_capacity: 64,
                ..ThreadRecorderStatistics::default()
            }],
        };
        let mut recording = RecordingConfiguration::default();
        recording.runtime_tasks.enabled = true;
        let (io, descriptor, requests, worker) = serve(vec![
            vec![(1, hello(recording)), (2, Response::RecorderActivity(activity.clone()))],
            vec![(1, hello(recording))],
        ]);
        let actual = recorder_activity(&io, &descriptor).unwrap();
        let observed = requests.recv().unwrap();
        worker.join().unwrap();
        let mut expected = activity;
        expected.statistics.recording = recording;
        assert_eq!(actual, expected);
        assert_eq!(observed[1], (2, Request::ReadRecorderActivity));
        assert!(!observed.iter().any(|(_, request)| matches!(request, Request::CaptureSnapshot(_))));
    }

    #[test]
    fn closed_activity_response_is_an_error_without_a_statistics_fallback() {
        let recording = RecordingConfiguration::default();
        let (io, descriptor, requests, worker) = serve_closing_after_handshake(vec![vec![(1, hello(recording))]]);
        assert!(matches!(recorder_activity(&io, &descriptor), Err(Error::Protocol(_))));
        let observed = requests.recv().unwrap();
        worker.join().unwrap();
        assert_eq!(
            observed
                .iter()
                .filter(|(_, request)| matches!(request, Request::ReadRecorderActivity))
                .count(),
            1
        );
        assert_eq!(
            observed
                .iter()
                .filter(|(_, request)| matches!(request, Request::ReadRecorderStatistics))
                .count(),
            0
        );
    }

    #[test]
    fn live_activity_does_not_hide_truncated_responses_timeouts_or_remote_errors() {
        for bytes in [b"SGMP".to_vec(), {
            let mut bytes = Vec::new();
            write_response(&mut bytes, 2, &Response::RecorderActivity(RecorderActivity::default())).unwrap();
            bytes.pop();
            bytes
        }] {
            let (io, descriptor, worker) = serve_raw_after_hello(Request::ReadRecorderActivity, move |_, mut server| {
                server.write_all(&bytes).unwrap();
            });
            assert!(matches!(recorder_activity(&io, &descriptor), Err(Error::Protocol(_))));
            worker.join().unwrap();
        }
        let (done_tx, done_rx) = mpsc::channel();
        let (io, descriptor, worker) = serve_raw_after_hello(Request::ReadRecorderActivity, move |control, _server| {
            wait_for_client_read(control);
            control.advance_time(Duration::from_secs(10));
            let _ = done_rx.recv_timeout(Duration::from_secs(1));
        });
        assert!(matches!(
            recorder_activity(&io, &descriptor),
            Err(Error::Protocol(seismograph_protocol::Error::Io(error))) if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
        ));
        let _ = done_tx.send(());
        worker.join().unwrap();

        let (io, descriptor, requests, worker) = serve(vec![vec![
            (1, hello(RecordingConfiguration::default())),
            (2, Response::Error("busy".into())),
        ]]);
        assert!(matches!(recorder_activity(&io, &descriptor), Err(Error::Remote(message)) if message == "busy"));
        requests.recv().unwrap();
        worker.join().unwrap();

        let (io, descriptor, requests, worker) = serve(vec![vec![
            (1, hello(RecordingConfiguration::default())),
            (3, Response::Acknowledged),
        ]]);
        assert!(matches!(recorder_activity(&io, &descriptor), Err(Error::UnexpectedResponse)));
        requests.recv().unwrap();
        worker.join().unwrap();
    }

    fn publish_with_version(
        io: &MonitorIo,
        directory: &Directory,
        descriptor: &MonitorDescriptor,
        version: &str,
    ) -> (mpsc::Receiver<Vec<(u64, Request)>>, thread::JoinHandle<()>) {
        io.publish_descriptor(directory, descriptor).unwrap();
        let listener = Listener::bind(io, descriptor).unwrap();
        let reply = crate::commands::test_support::hello(descriptor, RecordingConfiguration::default());
        serve_script(
            listener,
            vec![
                vec![(1, reply.clone())],
                vec![(1, reply), (2, Response::ServerVersion(version.into()))],
            ],
            false,
        )
    }

    #[test]
    fn discover_finds_a_published_monitor() {
        let (io, _) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let descriptor = descriptor_in(&directory, "worker", InstanceId::from_bytes([1; 16]));
        let (requests, worker) = publish_with_version(&io, &directory, &descriptor, "12.34.56-rc.7");
        let unavailable = descriptor_in(&directory, "unavailable", InstanceId::from_bytes([3; 16]));
        io.publish_descriptor(&directory, &unavailable).unwrap();

        let instances = discover(&io).unwrap();

        assert_eq!(
            instances
                .instances
                .iter()
                .map(|instance| (instance.descriptor.name.as_str(), instance.server_version.as_deref()))
                .collect::<Vec<_>>(),
            [("worker", Some("12.34.56-rc.7"))]
        );
        requests.recv().unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn handshake_reads_the_complete_recording_state() {
        let mut recording = RecordingConfiguration::default();
        recording.allocations.enabled = true;
        let cache = RecordingPolicy {
            enabled: true,
            capture_backtraces: true,
            sampling_one_in: 8,
        };
        recording.cache = cache;
        let (io, descriptor, requests, worker) = serve(vec![vec![(1, hello(recording))]]);
        // The scripted response needs the listener's instance identity, not its port.
        let result = handshake(&io, &descriptor).unwrap();
        let requests = requests.recv().unwrap();
        worker.join().unwrap();

        assert_eq!((result, requests), (recording, vec![(1, Request::Hello)],));
    }

    #[test]
    fn handshake_rejects_remote_wrong_identity_and_unexpected_responses() {
        let cases = [
            Response::Error("denied".into()),
            Response::Hello {
                instance_id: InstanceId::from_bytes([9; 16]),
                recording: RecordingConfiguration::default(),
            },
            Response::Acknowledged,
        ];
        let actual = cases.map(|response| {
            let (io, descriptor, requests, worker) = serve(vec![vec![(1, response)]]);
            let error = handshake(&io, &descriptor).unwrap_err().to_string();
            requests.recv().unwrap();
            worker.join().unwrap();
            error
        });

        assert_eq!(
            actual,
            [
                "monitor rejected the request: denied",
                "monitor returned an unexpected response",
                "monitor returned an unexpected response",
            ]
        );
    }

    #[test]
    fn set_recording_sends_all_policies_in_one_request_and_reads_authoritative_state() {
        let mut configuration = RecordingConfiguration::default();
        configuration.allocations.enabled = true;
        configuration.cache = RecordingPolicy {
            enabled: true,
            capture_backtraces: true,
            sampling_one_in: 16,
        };
        let mut authoritative = configuration;
        authoritative.event_capacity_per_thread = 1_024;
        let (io, descriptor, requests, worker) = serve(vec![
            vec![(1, hello(RecordingConfiguration::default())), (2, Response::Acknowledged)],
            vec![(1, hello(authoritative))],
        ]);

        let actual = set_recording(&io, &descriptor, configuration).unwrap();
        let requests = requests.recv().unwrap();
        worker.join().unwrap();
        assert_eq!(actual, authoritative);

        assert_eq!(
            requests,
            vec![
                (1, Request::Hello,),
                (2, Request::SetRecording(configuration)),
                (1, Request::Hello,),
            ]
        );
    }

    #[test]
    fn set_recording_reports_rejection_without_a_readback() {
        let (io, descriptor, requests, worker) = serve(vec![vec![
            (1, hello(RecordingConfiguration::default())),
            (2, Response::Error("configuration rejected".into())),
        ]]);
        let mut configuration = RecordingConfiguration::default();
        configuration.cache.enabled = true;

        let error = set_recording(&io, &descriptor, configuration).unwrap_err().to_string();
        let observed = requests.recv().unwrap();
        worker.join().unwrap();

        assert_eq!(
            (error, observed.len()),
            ("monitor rejected the request: configuration rejected".to_owned(), 2,)
        );
    }

    #[test]
    fn handshake_does_not_hide_remote_errors_or_wrong_response_ids() {
        for (response_id, response, expected) in [
            (
                2,
                hello(RecordingConfiguration::default()),
                "monitor returned an unexpected response",
            ),
            (
                1,
                Response::Error("configuration unavailable".into()),
                "monitor rejected the request: configuration unavailable",
            ),
            (1, Response::Acknowledged, "monitor returned an unexpected response"),
        ] {
            let (io, descriptor, requests, worker) = serve(vec![vec![(response_id, response)]]);
            let error = handshake(&io, &descriptor).unwrap_err().to_string();
            requests.recv().unwrap();
            worker.join().unwrap();
            assert_eq!(error, expected);
        }
    }

    #[test]
    fn unexpected_recording_write_response_is_not_reported_as_success() {
        let configuration = RecordingConfiguration::default();
        let (io, descriptor, requests, worker) = serve(vec![vec![(1, hello(configuration)), (2, Response::Snapshot(Vec::new()))]]);

        let error = set_recording(&io, &descriptor, configuration).unwrap_err().to_string();
        requests.recv().unwrap();
        worker.join().unwrap();

        assert_eq!(error, "monitor returned an unexpected response");
    }

    #[test]
    fn successful_write_requires_complete_configuration_readback() {
        let configuration = RecordingConfiguration::default();
        let (io, descriptor, requests, worker) = serve(vec![
            vec![(1, hello(configuration)), (2, Response::Acknowledged)],
            vec![(1, Response::Acknowledged)],
        ]);

        let error = set_recording(&io, &descriptor, configuration).unwrap_err().to_string();
        requests.recv().unwrap();
        worker.join().unwrap();

        assert_eq!(error, "monitor returned an unexpected response");
    }

    #[test]
    fn snapshot_and_activity_commands_return_complete_payloads() {
        let options = SnapshotOptions {
            event_buffers: EventBufferDisposition::Release,
        };
        let (io, descriptor, requests, worker) = serve(vec![vec![
            (1, hello(RecordingConfiguration::default())),
            (2, Response::Snapshot(vec![1, 2, 3])),
        ]]);
        let bytes = capture_snapshot(&io, &descriptor, options).unwrap();
        let snapshot_requests = requests.recv().unwrap();
        worker.join().unwrap();

        let recording = RecordingConfiguration {
            cache: RecordingPolicy {
                enabled: true,
                capture_backtraces: true,
                sampling_one_in: 8,
            },
            ..RecordingConfiguration::default()
        };
        let statistics = RecorderStatistics {
            thread_count: 2,
            total_events: 3,
            retained_events: 4,
            lost_events: 5,
            event_capacity_per_thread: 6,
            allocated_bytes: 7,
            recording: RecordingConfiguration::default(),
        };
        let (io, descriptor, requests, worker) = serve(vec![
            vec![
                (1, hello(RecordingConfiguration::default())),
                (
                    2,
                    Response::RecorderActivity(RecorderActivity {
                        statistics,
                        ..RecorderActivity::default()
                    }),
                ),
            ],
            vec![(1, hello(recording))],
        ]);
        let actual_statistics = recorder_activity(&io, &descriptor).unwrap().statistics;
        let statistics = RecorderStatistics { recording, ..statistics };
        let statistics_requests = requests.recv().unwrap();
        worker.join().unwrap();

        assert_eq!(
            (
                bytes,
                snapshot_requests[1].clone(),
                actual_statistics,
                statistics_requests[1].clone()
            ),
            (
                vec![1, 2, 3],
                (2, Request::CaptureSnapshot(options)),
                statistics,
                (2, Request::ReadRecorderActivity),
            )
        );
    }

    #[test]
    fn statistics_use_live_policy_instead_of_retained_session_policy() {
        let mut retained_recording = RecordingConfiguration::default();
        retained_recording.runtime_tasks.enabled = true;
        retained_recording.runtime_tasks.capture_backtraces = true;
        let statistics = RecorderStatistics {
            total_events: 42,
            retained_events: 42,
            recording: retained_recording,
            ..RecorderStatistics::default()
        };
        let current = RecordingConfiguration::default();
        let (io, descriptor, requests, worker) = serve(vec![
            vec![
                (1, hello(current)),
                (
                    2,
                    Response::RecorderActivity(RecorderActivity {
                        statistics,
                        ..RecorderActivity::default()
                    }),
                ),
            ],
            vec![(1, hello(current))],
        ]);

        let actual = recorder_activity(&io, &descriptor).unwrap().statistics;
        requests.recv().unwrap();
        worker.join().unwrap();

        assert_eq!(
            actual,
            RecorderStatistics {
                recording: current,
                ..statistics
            }
        );
    }

    #[test]
    fn command_rejects_wrong_ids_remote_errors_and_unexpected_payloads() {
        let cases = [
            (3, Response::Acknowledged, "monitor returned an unexpected response"),
            (2, Response::Error("failed".into()), "monitor rejected the request: failed"),
        ];
        let expected = cases.each_ref().map(|(_, _, expected)| (*expected).to_owned());
        let actual = cases.map(|(response_id, response, _)| {
            let (io, descriptor, requests, worker) =
                serve(vec![vec![(1, hello(RecordingConfiguration::default())), (response_id, response)]]);
            let error = control::command(&io, &descriptor, &Request::ReadRecorderStatistics)
                .unwrap_err()
                .to_string();
            requests.recv().unwrap();
            worker.join().unwrap();
            error
        });

        assert_eq!(actual, expected);

        let handshakes = [
            Response::Hello {
                instance_id: InstanceId::from_bytes([9; 16]),
                recording: RecordingConfiguration::default(),
            },
            Response::Error("hello failed".into()),
        ];
        let actual = handshakes.map(|response| {
            let (io, descriptor, requests, worker) = serve(vec![vec![(1, response)]]);
            let error = control::command(&io, &descriptor, &Request::ReadRecorderStatistics)
                .unwrap_err()
                .to_string();
            requests.recv().unwrap();
            worker.join().unwrap();
            error
        });
        assert_eq!(
            actual,
            [
                "monitor returned an unexpected response",
                "monitor rejected the request: hello failed",
            ]
        );
    }

    #[test]
    fn discover_filters_files_and_sorts_reachable_monitors() {
        let (io, files) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        files.put_file(
            &directory.path().join("ignored.txt"),
            directory.owner().clone(),
            b"not a descriptor".to_vec(),
        );
        files.put_file(
            &directory.path().join("bad.monitor"),
            directory.owner().clone(),
            b"invalid descriptor".to_vec(),
        );
        let second = descriptor_in(&directory, "zeta", InstanceId::from_bytes([1; 16]));
        let (second_requests, second_worker) = publish_with_version(&io, &directory, &second, "current");
        let first = descriptor_in(&directory, "alpha", InstanceId::from_bytes([2; 16]));
        let (first_requests, first_worker) = publish_with_version(&io, &directory, &first, "current");

        let instances = discover(&io).unwrap();
        first_requests.recv().unwrap();
        second_requests.recv().unwrap();
        first_worker.join().unwrap();
        second_worker.join().unwrap();

        assert_eq!(instances.warnings.len(), 1);
        assert!(instances.warnings[0].contains("invalid Seismograph monitor descriptor"));
        assert_eq!(
            instances
                .instances
                .iter()
                .map(|instance| (
                    instance.descriptor.name.as_str(),
                    instance.recording,
                    instance.server_version.as_deref()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("alpha", RecordingConfiguration::default(), Some("current")),
                ("zeta", RecordingConfiguration::default(), Some("current")),
            ]
        );
    }

    #[test]
    fn snapshot_saves_exact_bytes_to_selected_directory() {
        let (io, files) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let descriptor = descriptor_in(&directory, "worker west/europe", InstanceId::from_bytes([1; 16]));

        let path = save_snapshot_to(&io, directory.path(), &descriptor, &[1, 2, 3], io.system_time()).unwrap();
        let contents = files.file_bytes(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let current_directory_path = save_snapshot(&io, &descriptor, &[4, 5, 6]).unwrap();
        let current_directory_contents = files.file_bytes(&current_directory_path).unwrap();

        assert_eq!(
            (
                path.parent(),
                name.starts_with("worker-west-europe-42-"),
                name.ends_with(".seismograph"),
                contents,
                current_directory_contents,
            ),
            (Some(directory.path()), true, true, vec![1, 2, 3], vec![4, 5, 6])
        );
    }
}
