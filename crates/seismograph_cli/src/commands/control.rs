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
    discovery.monitors.into_iter().next().ok_or_else(|| Error::ProcessNotFound {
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
    use std::path::Path;

    use seismograph_protocol::discovery::Directory;
    use seismograph_protocol::io::IoOperation;
    use seismograph_protocol::monitor::{InstanceId, MonitorEndpoint, MonitorOwner};

    use super::*;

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
}
