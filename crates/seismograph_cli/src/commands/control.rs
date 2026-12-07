// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use seismograph_protocol::discovery::directories;
use seismograph_protocol::io::MonitorIo;
#[cfg(any(test, feature = "monitor"))]
use seismograph_protocol::message::RecorderActivity;
use seismograph_protocol::message::{RecordingConfiguration, Request, Response, SnapshotOptions};
use seismograph_protocol::monitor::MonitorDescriptor;
use seismograph_protocol::transport::Connection;
use seismograph_protocol::{read_control_response, read_response, write_request};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const IO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub(crate) struct Monitor {
    pub(crate) descriptor: MonitorDescriptor,
    #[cfg_attr(
        not(any(test, feature = "monitor")),
        expect(dead_code, reason = "the interactive monitor consumes the discovered recording state")
    )]
    pub(crate) recording: RecordingConfiguration,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Discovery {
    pub(crate) monitors: Vec<Monitor>,
    pub(crate) warnings: Vec<String>,
}

pub(crate) fn discover(io: &MonitorIo) -> Result<Discovery, Error> {
    discover_matching(io, None)
}

pub(crate) fn target(io: &MonitorIo, process_id: u32) -> Result<Monitor, Error> {
    if process_id == 0 {
        return Err(Error::InvalidProcessId);
    }
    let discovery = discover_matching(io, Some(process_id))?;
    discovery.monitors.into_iter().next().ok_or(Error::ProcessNotFound {
        process_id,
        warnings: discovery.warnings,
    })
}

fn discover_matching(io: &MonitorIo, process_id: Option<u32>) -> Result<Discovery, Error> {
    let directories = directories(io).map_err(Error::Protocol)?;
    let mut discovery = Discovery::default();
    for directory in directories {
        let directory = match directory {
            Ok(directory) => directory,
            Err(error) => {
                discovery.warnings.push(error.to_string());
                continue;
            }
        };
        let descriptors = match directory.descriptors() {
            Ok(descriptors) => descriptors,
            Err(error) => {
                discovery.warnings.push(error.to_string());
                continue;
            }
        };
        for descriptor in descriptors {
            let descriptor = match descriptor {
                Ok(descriptor) => descriptor,
                Err(error) => {
                    discovery.warnings.push(error.to_string());
                    continue;
                }
            };
            if process_id.is_some_and(|process_id| process_id != descriptor.process_id) {
                continue;
            }
            match handshake(io, &descriptor) {
                Ok(recording) => discovery.monitors.push(Monitor { descriptor, recording }),
                Err(error) if error.is_stale_endpoint() => {}
                Err(error) if process_id.is_some() => return Err(error),
                Err(error) => discovery.warnings.push(format!("{}: {error}", descriptor.endpoint)),
            }
        }
    }
    sort_monitors(&mut discovery.monitors);
    Ok(discovery)
}

fn sort_monitors(monitors: &mut [Monitor]) {
    monitors.sort_by(|left, right| {
        let left = &left.descriptor;
        let right = &right.descriptor;
        (&left.owner, &left.name, &left.instance, left.process_id).cmp(&(&right.owner, &right.name, &right.instance, right.process_id))
    });
}

pub(crate) fn handshake(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<RecordingConfiguration, Error> {
    let mut stream = connect(io, descriptor)?;
    write_request(&mut stream, 1, &Request::Hello).map_err(Error::Protocol)?;
    let response = hello_recording(descriptor, read_control_response(&mut stream).map_err(Error::Protocol)?);
    let close = stream.close().map_err(Error::Io);
    match response {
        Ok(recording) => close.map(|()| recording),
        Err(error) => Err(error),
    }
}

pub(crate) fn set_recording(
    io: &MonitorIo,
    descriptor: &MonitorDescriptor,
    configuration: RecordingConfiguration,
) -> Result<RecordingConfiguration, Error> {
    apply_recording(io, descriptor, configuration)?;
    handshake(io, descriptor).map_err(Error::unconfirmed)
}

fn apply_recording(io: &MonitorIo, descriptor: &MonitorDescriptor, configuration: RecordingConfiguration) -> Result<(), Error> {
    let mut stream = connected_stream(io, descriptor)?;
    write_request(&mut stream, 2, &Request::SetRecording(configuration))
        .map_err(Error::Protocol)
        .map_err(Error::unconfirmed)?;
    let (request_id, response) = read_control_response(&mut stream)
        .map_err(Error::Protocol)
        .map_err(Error::unconfirmed)?;
    if request_id != 2 {
        return Err(Error::UnexpectedResponse.unconfirmed());
    }
    match response {
        Response::Acknowledged => stream.close().map_err(Error::Io).map_err(Error::unconfirmed),
        Response::Error(message) => Err(Error::Remote(message)),
        _ => Err(Error::UnexpectedResponse.unconfirmed()),
    }
}

pub(crate) fn capture_snapshot(io: &MonitorIo, descriptor: &MonitorDescriptor, options: SnapshotOptions) -> Result<Vec<u8>, Error> {
    match command(io, descriptor, &Request::CaptureSnapshot(options))? {
        Response::Snapshot(bytes) => Ok(bytes),
        _ => Err(Error::UnexpectedResponse),
    }
}

#[cfg(any(test, feature = "monitor"))]
pub(crate) fn capture_snapshot_and_stop(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<Vec<u8>, Error> {
    match command(io, descriptor, &Request::CaptureSnapshotAndStop)? {
        Response::Snapshot(bytes) => Ok(bytes),
        _ => Err(Error::UnexpectedResponse),
    }
}

#[cfg(any(test, feature = "monitor"))]
pub(crate) fn clear_event_buffers(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<(), Error> {
    match command(io, descriptor, &Request::ClearEventBuffers)? {
        Response::Acknowledged => Ok(()),
        _ => Err(Error::UnexpectedResponse),
    }
}

#[cfg(any(test, feature = "monitor"))]
pub(crate) fn recorder_activity(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<RecorderActivity, Error> {
    let Response::RecorderActivity(mut activity) = command(io, descriptor, &Request::ReadRecorderActivity)? else {
        return Err(Error::UnexpectedResponse);
    };
    activity.statistics.recording = handshake(io, descriptor)?;
    Ok(activity)
}

#[cfg(any(test, feature = "monitor"))]
pub(crate) fn server_version(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<String, Error> {
    match command(io, descriptor, &Request::ReadServerVersion)? {
        Response::ServerVersion(version) => Ok(version),
        _ => Err(Error::UnexpectedResponse),
    }
}

pub(crate) fn command(io: &MonitorIo, descriptor: &MonitorDescriptor, request: &Request) -> Result<Response, Error> {
    let mut stream = connected_stream(io, descriptor)?;
    write_request(&mut stream, 2, request).map_err(Error::Protocol)?;
    let snapshot = matches!(request, Request::CaptureSnapshot(_) | Request::CaptureSnapshotAndStop);
    if snapshot {
        stream.set_read_timeout(None).map_err(Error::Io)?;
    }
    let large_response = snapshot || matches!(request, Request::ReadRecorderActivity);
    let (request_id, response) = if large_response {
        read_response(&mut stream)
    } else {
        read_control_response(&mut stream)
    }
    .map_err(Error::Protocol)?;
    if request_id != 2 {
        return Err(Error::UnexpectedResponse);
    }
    stream.close().map_err(Error::Io)?;
    match response {
        Response::Error(message) => Err(Error::Remote(message)),
        response => Ok(response),
    }
}

pub(crate) fn sanitize_file_name_component(value: &str) -> String {
    let value: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect();
    if value.is_empty() { "seismograph".into() } else { value }
}

pub(crate) fn connected_stream(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<TimedConnection, Error> {
    let mut stream = connect(io, descriptor)?;
    write_request(&mut stream, 1, &Request::Hello).map_err(Error::Protocol)?;
    hello_recording(descriptor, read_control_response(&mut stream).map_err(Error::Protocol)?)?;
    Ok(stream)
}

fn hello_recording(descriptor: &MonitorDescriptor, response: (u64, Response)) -> Result<RecordingConfiguration, Error> {
    match response {
        (1, Response::Hello { instance_id, recording }) if instance_id == descriptor.instance_id => Ok(recording),
        (_, Response::Error(message)) => Err(Error::Remote(message)),
        _ => Err(Error::UnexpectedResponse),
    }
}

fn connect(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<TimedConnection, Error> {
    let stream = Connection::connect(io, descriptor, CONNECT_TIMEOUT).map_err(Error::Io)?;
    TimedConnection::new(io, stream).map_err(Error::Io)
}

pub(crate) struct TimedConnection {
    io: MonitorIo,
    stream: Connection,
    deadline: Option<Instant>,
}

impl TimedConnection {
    pub(crate) fn new(io: &MonitorIo, stream: Connection) -> io::Result<Self> {
        let mut connection = Self {
            io: io.clone(),
            stream,
            deadline: None,
        };
        connection.set_read_timeout(Some(IO_TIMEOUT))?;
        // #[gamma::skip(option.some_to_none, tag = "equivalent", reason = "Every write replaces this initial transport timeout with the remaining deadline before writing any bytes.")]
        connection.stream.set_write_timeout(Some(IO_TIMEOUT))?;
        Ok(connection)
    }

    pub(crate) fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        let deadline = timeout
            .map(|timeout| {
                self.io
                    .instant()
                    .checked_add(timeout)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "monitor response deadline is too large"))
            })
            .transpose()?;
        self.stream.set_read_timeout(timeout)?;
        self.deadline = deadline;
        Ok(())
    }

    pub(crate) fn remaining(&self) -> io::Result<Option<Duration>> {
        self.deadline
            .map(|deadline| {
                deadline
                    .checked_duration_since(self.io.instant())
                    .filter(|remaining| !remaining.is_zero())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "monitor response timed out"))
            })
            .transpose()
    }

    pub(crate) fn close(&self) -> io::Result<()> {
        self.stream.close()
    }
}

impl Read for TimedConnection {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.remaining()?)?;
        self.stream.read(bytes)
    }
}

impl Write for TimedConnection {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.remaining()?)?;
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Io(io::Error),
    Protocol(seismograph_protocol::Error),
    Remote(String),
    UnexpectedResponse,
    ConfigurationMismatch,
    RecordingUnconfirmed(Box<Self>),
    ProcessNotFound { process_id: u32, warnings: Vec<String> },
    InvalidProcessId,
}

impl Error {
    pub(super) fn unconfirmed(self) -> Self {
        Self::RecordingUnconfirmed(Box::new(self))
    }

    fn is_stale_endpoint(&self) -> bool {
        matches!(
            self,
            Self::Io(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Protocol(error) => error.fmt(formatter),
            Self::Remote(message) => write!(formatter, "monitor rejected the request: {message}"),
            Self::UnexpectedResponse => formatter.write_str("monitor returned an unexpected response"),
            Self::ConfigurationMismatch => formatter.write_str("monitor did not retain the requested recording configuration"),
            Self::RecordingUnconfirmed(error) => {
                write!(formatter, "recording configuration was applied but could not be confirmed: {error}")
            }
            Self::ProcessNotFound { process_id, warnings } => {
                write!(formatter, "no live Seismograph monitor found for process {process_id}")?;
                if !warnings.is_empty() {
                    write!(formatter, " (discovery warnings: {})", warnings.join("; "))?;
                }
                Ok(())
            }
            Self::InvalidProcessId => formatter.write_str("process ID must be greater than zero"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Protocol(error) => Some(error),
            Self::RecordingUnconfirmed(error) => Some(error),
            Self::Remote(_)
            | Self::UnexpectedResponse
            | Self::ConfigurationMismatch
            | Self::ProcessNotFound { .. }
            | Self::InvalidProcessId => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::fmt::Write as _;
    use std::path::Path;
    use std::thread;

    use seismograph_protocol::discovery::Directory;
    use seismograph_protocol::io::IoOperation;
    use seismograph_protocol::message::ThreadRecorderStatistics;
    use seismograph_protocol::monitor::{InstanceId, MonitorEndpoint, MonitorOwner};
    use seismograph_protocol::transport::Listener;
    use seismograph_protocol::write_response;

    use super::*;
    use crate::commands::test_support::{accept_bounded, hello, publish_monitor, read_request_bounded, serve};

    #[test]
    fn snapshot_file_names_keep_safe_characters_and_replace_unsupported_ones() {
        assert_eq!(sanitize_file_name_component("worker-name_1"), "worker-name_1");
        assert_eq!(sanitize_file_name_component("worker west/europe"), "worker-west-europe");
        assert_eq!(sanitize_file_name_component(""), "seismograph");
    }

    #[test]
    fn discovery_omits_missing_registries_but_reports_invalid_ones() {
        let (io, files) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        files.fail_next(IoOperation::OpenDirectory, io::ErrorKind::NotFound.into());
        let missing = discover(&io).unwrap();
        assert!(missing.monitors.is_empty());
        assert!(missing.warnings.is_empty());

        files.put_file(directory.path(), directory.owner().clone(), Vec::new());
        let invalid = discover(&io).unwrap();
        assert!(invalid.monitors.is_empty());
        assert_eq!(invalid.warnings.len(), 1);
        assert!(invalid.warnings[0].contains(&directory.path().display().to_string()));
    }

    #[test]
    fn monitor_order_uses_owner_then_name_instance_and_process_not_discovery_order() {
        let instance_id = InstanceId::from_bytes([1; 16]);
        let mut monitors = [
            (1002, "alpha", None, 1),
            (1001, "zeta", None, 1),
            (1001, "alpha", Some("b"), 1),
            (1001, "alpha", Some("a"), 2),
            (1001, "alpha", Some("a"), 1),
            (1001, "alpha", None, 99),
        ]
        .map(|(uid, name, instance, process_id)| {
            let owner = MonitorOwner::UnixUser(uid);
            Monitor {
                descriptor: MonitorDescriptor {
                    endpoint: MonitorEndpoint::for_instance(Path::new("/registry"), &owner, process_id, instance_id),
                    owner,
                    name: name.into(),
                    instance: instance.map(str::to_owned),
                    process_id,
                    instance_id,
                },
                recording: RecordingConfiguration::default(),
            }
        });
        sort_monitors(&mut monitors);
        let actual = monitors.each_ref().map(|monitor| {
            let descriptor = &monitor.descriptor;
            (
                descriptor.owner.to_string(),
                descriptor.name.as_str(),
                descriptor.instance.as_deref(),
                descriptor.process_id,
            )
        });
        assert_eq!(
            actual,
            [
                ("1001".into(), "alpha", None, 99),
                ("1001".into(), "alpha", Some("a"), 1),
                ("1001".into(), "alpha", Some("a"), 2),
                ("1001".into(), "alpha", Some("b"), 1),
                ("1001".into(), "zeta", None, 1),
                ("1002".into(), "alpha", None, 1),
            ]
        );
    }

    #[test]
    fn partial_progress_does_not_restart_a_probe_deadline() {
        let (io, clock) = MonitorIo::new_mocked();
        let (mut peer, connection) = clock.connected_pair();
        let mut connection = TimedConnection::new(&io, connection).unwrap();
        peer.write_all(b"abcdef").unwrap();
        clock.advance_time(Duration::from_secs(9));
        let mut bytes = [0; 2];
        assert_eq!(connection.read(&mut bytes).unwrap(), 2);
        assert_eq!(&bytes, b"ab");
        clock.advance_time(Duration::from_secs(1));
        let error = connection.read(&mut bytes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "monitor response timed out");
        assert_eq!(connection.write(b"request").unwrap_err().kind(), io::ErrorKind::TimedOut);
        connection.set_read_timeout(None).unwrap();
        assert_eq!(connection.read(&mut bytes).unwrap(), 2);
        assert_eq!(&bytes, b"cd");
        let error = connection.set_read_timeout(Some(Duration::MAX)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "monitor response deadline is too large");
    }

    #[test]
    fn connection_preserves_deadline_update_errors_during_io() {
        let (io, control) = MonitorIo::new_mocked();
        let (mut peer, connection) = control.connected_pair();
        let mut connection = TimedConnection::new(&io, connection).unwrap();
        peer.write_all(b"reply").unwrap();

        control.fail_next(IoOperation::ReadTimeout, io::ErrorKind::PermissionDenied.into());
        assert_eq!(connection.read(&mut [0; 5]).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        control.fail_next(IoOperation::WriteTimeout, io::ErrorKind::PermissionDenied.into());
        assert_eq!(connection.write(b"request").unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn target_preserves_discovery_warnings_when_no_monitor_is_found() {
        let (io, files) = MonitorIo::new_mocked();
        let error = target(&io, 42).unwrap_err().to_string();
        assert_eq!(error, "no live Seismograph monitor found for process 42");

        let directory = Directory::current(&io).unwrap();
        files.put_file(directory.path(), directory.owner().clone(), Vec::new());
        let error = target(&io, 42).unwrap_err().to_string();
        assert!(error.contains("no live Seismograph monitor found for process 42"));
        assert!(error.contains("discovery warnings:"));
        assert!(error.contains(&directory.path().display().to_string()));
    }

    fn publish_pid(io: &MonitorIo, directory: &Directory, process_id: u32, id_byte: u8) -> (MonitorDescriptor, Listener) {
        let owner = directory.owner().clone();
        let instance_id = InstanceId::from_bytes([id_byte; 16]);
        let descriptor = MonitorDescriptor {
            name: format!("worker-{process_id}"),
            instance: None,
            process_id,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
            owner,
        };
        io.publish_descriptor(directory, &descriptor).unwrap();
        let listener = Listener::bind(io, &descriptor).unwrap();
        (descriptor, listener)
    }

    #[test]
    fn target_validates_process_id_skips_other_processes_and_propagates_errors() {
        let (io, control) = MonitorIo::new_mocked();
        let invalid = target(&io, 0).unwrap_err();
        assert!(matches!(invalid, Error::InvalidProcessId));
        assert_eq!(invalid.to_string(), "process ID must be greater than zero");

        assert!(matches!(target(&io, 1), Err(Error::ProcessNotFound { process_id: 1, .. })));

        control.fail_next(IoOperation::DiscoverDirectories, io::Error::other("registry unavailable"));
        assert!(target(&io, 42).unwrap_err().to_string().contains("registry unavailable"));

        let directory = Directory::current(&io).unwrap();
        let (_other_descriptor, _other_listener) = publish_pid(&io, &directory, 10, 1);
        let (target_descriptor, target_listener) = publish_pid(&io, &directory, 42, 2);
        let (requests, worker) = serve(
            target_listener,
            vec![vec![(1, hello(&target_descriptor, RecordingConfiguration::default()))]],
        );
        let found = target(&io, 42).unwrap();
        assert_eq!(found.descriptor.process_id, 42);
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (io, _) = MonitorIo::new_mocked();
        let (descriptor, listener) = publish_monitor(&io);
        let (requests, worker) = serve(listener, vec![vec![(1, Response::Error("handshake denied".into()))]]);
        assert!(matches!(target(&io, descriptor.process_id), Err(Error::Remote(message)) if message == "handshake denied"));
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn discovery_continues_past_invalid_directories_enumeration_errors_and_bad_descriptors() {
        let (io, control) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let root = directory.path().parent().unwrap().to_path_buf();
        control.put_file(&root.join("000-invalid"), directory.owner().clone(), Vec::new());
        control.put_file(
            &directory.path().join("000-invalid.monitor"),
            directory.owner().clone(),
            b"corrupt".to_vec(),
        );
        let (descriptor, listener) = publish_pid(&io, &directory, 42, 7);
        let (requests, worker) = serve(listener, vec![vec![(1, hello(&descriptor, RecordingConfiguration::default()))]]);

        let found = discover(&io).unwrap();
        assert_eq!(found.monitors.len(), 1);
        assert_eq!(found.monitors[0].descriptor.process_id, 42);
        assert!(found.warnings.len() >= 2);
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (io, control) = MonitorIo::new_mocked();
        let original_owner = io.current_owner().unwrap();
        #[cfg(unix)]
        let earlier_owner = MonitorOwner::UnixUser(1000);
        #[cfg(windows)]
        let earlier_owner = MonitorOwner::WindowsSid("S-1-5-21-1-2-3-1000".into());
        control.set_owner(earlier_owner);
        let _earlier_directory = Directory::current(&io).unwrap();
        control.set_owner(original_owner);
        let second_directory = Directory::current(&io).unwrap();
        control.set_administrator(true);
        let (descriptor, listener) = publish_pid(&io, &second_directory, 42, 8);
        let (requests, worker) = serve(listener, vec![vec![(1, hello(&descriptor, RecordingConfiguration::default()))]]);
        control.fail_next(IoOperation::Enumerate, io::Error::other("cannot enumerate earlier registry"));

        let found = discover(&io).unwrap();
        assert_eq!(found.monitors.len(), 1);
        assert_eq!(found.monitors[0].descriptor.process_id, 42);
        assert!(
            found
                .warnings
                .iter()
                .any(|warning| warning.contains("cannot enumerate earlier registry"))
        );
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn set_recording_propagates_connection_io_and_mismatched_reply_id_failures() {
        let (io, control) = MonitorIo::new_mocked();
        let (descriptor, _listener) = publish_monitor(&io);
        control.fail_next(IoOperation::Connect, io::ErrorKind::ConnectionRefused.into());
        assert!(matches!(
            set_recording(&io, &descriptor, RecordingConfiguration::default()),
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::ConnectionRefused
        ));

        let (io, control) = MonitorIo::new_mocked();
        let (descriptor, listener) = publish_monitor(&io);
        listener.set_nonblocking(true).unwrap();
        let reply = hello(&descriptor, RecordingConfiguration::default());
        thread::scope(|scope| {
            let client = scope.spawn(|| set_recording(&io, &descriptor, RecordingConfiguration::default()));
            let mut peer = accept_bounded(&listener);
            assert_eq!(read_request_bounded(&peer).unwrap(), (1, Request::Hello));
            control.fail_next(IoOperation::WriteTimeout, io::ErrorKind::PermissionDenied.into());
            write_response(&mut peer, 1, &reply).unwrap();
            assert!(matches!(
                client.join().unwrap(),
                Err(Error::RecordingUnconfirmed(error))
                    if matches!(error.as_ref(), Error::Protocol(seismograph_protocol::Error::Io(io)) if io.kind() == io::ErrorKind::PermissionDenied)
            ));

            let client = scope.spawn(|| set_recording(&io, &descriptor, RecordingConfiguration::default()));
            let mut peer = accept_bounded(&listener);
            assert_eq!(read_request_bounded(&peer).unwrap(), (1, Request::Hello));
            write_response(&mut peer, 1, &reply).unwrap();
            assert_eq!(
                read_request_bounded(&peer).unwrap(),
                (2, Request::SetRecording(RecordingConfiguration::default()))
            );
            drop(peer);
            assert!(matches!(
                client.join().unwrap(),
                Err(Error::RecordingUnconfirmed(error)) if matches!(error.as_ref(), Error::Protocol(_))
            ));

            let client = scope.spawn(|| set_recording(&io, &descriptor, RecordingConfiguration::default()));
            let mut peer = accept_bounded(&listener);
            drop(listener);
            assert_eq!(read_request_bounded(&peer).unwrap(), (1, Request::Hello));
            write_response(&mut peer, 1, &reply).unwrap();
            assert_eq!(
                read_request_bounded(&peer).unwrap(),
                (2, Request::SetRecording(RecordingConfiguration::default()))
            );
            write_response(&mut peer, 3, &Response::Acknowledged).unwrap();
            drop(peer);
            assert!(matches!(
                client.join().unwrap(),
                Err(Error::RecordingUnconfirmed(error)) if matches!(error.as_ref(), Error::UnexpectedResponse)
            ));
        });
    }

    #[test]
    fn command_handles_large_activity_snapshot_timeouts_and_close_failures() {
        let (io, _) = MonitorIo::new_mocked();
        let (descriptor, listener) = publish_monitor(&io);
        let reply = hello(&descriptor, RecordingConfiguration::default());
        let large_activity = RecorderActivity {
            threads: (0..2_000)
                .map(|index| ThreadRecorderStatistics {
                    thread_id: index,
                    name: "worker-thread".into(),
                    ..ThreadRecorderStatistics::default()
                })
                .collect(),
            ..RecorderActivity::default()
        };
        let (requests, worker) = serve(
            listener,
            vec![
                vec![(1, reply.clone()), (2, Response::RecorderActivity(large_activity))],
                vec![(1, reply.clone())],
                vec![(1, reply), (2, Response::RecorderActivity(RecorderActivity::default()))],
                vec![(1, Response::Error("readback denied".into()))],
            ],
        );
        let actual = recorder_activity(&io, &descriptor).unwrap();
        assert_eq!(actual.threads.len(), 2_000);
        assert!(matches!(
            recorder_activity(&io, &descriptor),
            Err(Error::Remote(message)) if message == "readback denied"
        ));
        requests.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();

        let (io, control) = MonitorIo::new_mocked();
        let (descriptor, listener) = publish_monitor(&io);
        listener.set_nonblocking(true).unwrap();
        let reply = hello(&descriptor, RecordingConfiguration::default());
        let waits = || {
            control
                .operations()
                .iter()
                .filter(|operation| **operation == IoOperation::Wait)
                .count()
        };
        let wait_for_client = || {
            let before = waits();
            control.advance_time(Duration::ZERO);
            let watchdog = Instant::now() + Duration::from_secs(5);
            while waits() <= before {
                assert!(Instant::now() < watchdog, "client did not block on read");
                thread::yield_now();
            }
        };

        thread::scope(|scope| {
            let client = scope.spawn(|| capture_snapshot(&io, &descriptor, SnapshotOptions::default()));
            let mut peer = accept_bounded(&listener);
            assert_eq!(read_request_bounded(&peer).unwrap(), (1, Request::Hello));
            write_response(&mut peer, 1, &reply).unwrap();
            assert_eq!(
                read_request_bounded(&peer).unwrap(),
                (2, Request::CaptureSnapshot(SnapshotOptions::default()))
            );
            wait_for_client();
            control.advance_time(Duration::from_secs(20));
            write_response(&mut peer, 2, &Response::Snapshot(vec![9, 8])).unwrap();
            assert_eq!(client.join().unwrap().unwrap(), vec![9, 8]);

            let client = scope.spawn(|| capture_snapshot(&io, &descriptor, SnapshotOptions::default()));
            let mut peer = accept_bounded(&listener);
            assert_eq!(read_request_bounded(&peer).unwrap(), (1, Request::Hello));
            let mut hello_frame = Vec::new();
            write_response(&mut hello_frame, 1, &reply).unwrap();
            peer.write_all(&hello_frame[..20]).unwrap();
            wait_for_client();
            control.fail_next(IoOperation::ReadTimeout, io::ErrorKind::PermissionDenied.into());
            peer.write_all(&hello_frame[20..]).unwrap();
            assert!(matches!(
                client.join().unwrap(),
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied
            ));

            let client = scope.spawn(|| clear_event_buffers(&io, &descriptor));
            let mut peer = accept_bounded(&listener);
            drop(listener);
            assert_eq!(read_request_bounded(&peer).unwrap(), (1, Request::Hello));
            write_response(&mut peer, 1, &reply).unwrap();
            assert_eq!(read_request_bounded(&peer).unwrap(), (2, Request::ClearEventBuffers));
            control.fail_next(IoOperation::Close, io::ErrorKind::PermissionDenied.into());
            write_response(&mut peer, 2, &Response::Acknowledged).unwrap();
            drop(peer);
            assert!(matches!(
                client.join().unwrap(),
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied
            ));
        });

        let (_, connection) = control.connected_pair();
        let connection = TimedConnection::new(&io, connection).unwrap();
        control.fail_next(IoOperation::Close, io::ErrorKind::PermissionDenied.into());
        assert_eq!(connection.close().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn error_display_and_source_cover_all_variants() {
        struct FailAfter {
            remaining: usize,
        }
        impl fmt::Write for FailAfter {
            fn write_str(&mut self, _text: &str) -> fmt::Result {
                if self.remaining == 0 {
                    Err(fmt::Error)
                } else {
                    self.remaining -= 1;
                    Ok(())
                }
            }
        }

        assert_eq!(
            Error::ConfigurationMismatch.to_string(),
            "monitor did not retain the requested recording configuration"
        );
        assert_eq!(Error::InvalidProcessId.to_string(), "process ID must be greater than zero");

        let not_found = Error::ProcessNotFound {
            process_id: 42,
            warnings: vec!["registry error".into()],
        };
        assert!(write!(FailAfter { remaining: 0 }, "{not_found}").is_err());
        assert!(write!(FailAfter { remaining: 2 }, "{not_found}").is_err());

        assert!(Error::Io(io::Error::other("io")).source().is_some());
        assert!(Error::Protocol(seismograph_protocol::Error::InvalidDescriptor).source().is_some());
        assert!(Error::ConfigurationMismatch.unconfirmed().source().is_some());
        assert!(Error::Remote("denied".into()).source().is_none());
        assert!(Error::UnexpectedResponse.source().is_none());
        assert!(Error::ConfigurationMismatch.source().is_none());
        assert!(not_found.source().is_none());
        assert!(Error::InvalidProcessId.source().is_none());
    }
}
