// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Recording lifecycle control for monitored processes.

use std::fmt;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy, Request, Response, SnapshotOptions};
use seismograph_protocol::monitor::MonitorDescriptor;
use seismograph_protocol::transport::Connection;
use seismograph_protocol::{read_control_response, read_response, write_request};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Selects a predefined recording configuration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum Profile {
    /// Records every supported category with backtraces.
    #[default]
    Full,
    /// Records allocation lifecycle events with backtraces.
    Allocations,
    /// Records general primitive events with backtraces.
    GeneralEvents,
    /// Records `Arc` dereference events with backtraces.
    ArcDereferences,
    /// Records runtime task and scheduling events with backtraces.
    RuntimeTasks,
    /// Records I/O operation events with backtraces.
    Io,
    /// Records cache operation events with backtraces.
    Cache,
}

impl Profile {
    fn configuration(self) -> RecordingConfiguration {
        let enabled = RecordingPolicy {
            enabled: true,
            capture_backtraces: true,
            sampling_one_in: 1,
        };
        let mut configuration = RecordingConfiguration::default();
        match self {
            Self::Full => {
                configuration.allocations = enabled;
                configuration.general_events = enabled;
                configuration.arc_dereferences = enabled;
                configuration.runtime_tasks = enabled;
                configuration.io = enabled;
                configuration.cache = enabled;
            }
            Self::Allocations => configuration.allocations = enabled,
            Self::GeneralEvents => configuration.general_events = enabled,
            Self::ArcDereferences => configuration.arc_dereferences = enabled,
            Self::RuntimeTasks => configuration.runtime_tasks = enabled,
            Self::Io => configuration.io = enabled,
            Self::Cache => configuration.cache = enabled,
        }
        configuration
    }
}

/// Finds monitored processes and opens recording sessions.
#[derive(Clone)]
pub struct Client {
    io: MonitorIo,
}

impl Client {
    /// Creates a client backed by native local monitor I/O.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            io: MonitorIo::new_native(),
        }
    }

    /// Creates a client from an existing monitor I/O capability.
    ///
    /// Use this constructor when another component already owns the capability.
    #[must_use]
    pub const fn with_io(io: MonitorIo) -> Self {
        Self { io }
    }

    /// Discovers live monitored process instances.
    ///
    /// Invalid registries, descriptors, and peers become warnings. Stale
    /// descriptors are omitted.
    ///
    /// # Errors
    ///
    /// Returns an error when discovery cannot start.
    pub fn discover(&self) -> Result<Discovery, Error> {
        self.discover_matching(None)
    }

    /// Targets the monitored process with `process_id`.
    ///
    /// The handshake checks the process-instance identity before this method
    /// returns. This protects later operations from process ID reuse.
    ///
    /// # Errors
    ///
    /// Returns an error when the process ID is zero, discovery fails, no live
    /// monitor matches the process, or the handshake fails.
    pub fn target(&self, process_id: u32) -> Result<Process, Error> {
        if process_id == 0 {
            return Err(Error::InvalidProcessId);
        }
        self.discover_matching(Some(process_id))?
            .into_processes()
            .into_iter()
            .next()
            .ok_or(Error::ProcessNotFound(process_id))
    }

    fn discover_matching(&self, process_id: Option<u32>) -> Result<Discovery, Error> {
        let directories = seismograph_protocol::discovery::directories(&self.io).map_err(Error::Protocol)?;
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
                if process_id.is_some_and(|process_id| descriptor.process_id != process_id) {
                    continue;
                }
                match handshake(&self.io, &descriptor) {
                    Ok(recording) => {
                        discovery.processes.push(Process {
                            io: self.io.clone(),
                            descriptor,
                            recording,
                        });
                    }
                    Err(error) if error.is_stale_endpoint() => {}
                    Err(error) if process_id.is_some() => return Err(error),
                    Err(error) => discovery.warnings.push(format!("{}: {error}", descriptor.endpoint)),
                }
            }
        }
        discovery.processes.sort_by(|left, right| {
            (
                &left.descriptor.owner,
                &left.descriptor.name,
                &left.descriptor.instance,
                left.descriptor.process_id,
            )
                .cmp(&(
                    &right.descriptor.owner,
                    &right.descriptor.name,
                    &right.descriptor.instance,
                    right.descriptor.process_id,
                ))
        });
        Ok(discovery)
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

/// Live monitored processes and nonfatal discovery warnings.
#[derive(Clone, Debug, Default)]
pub struct Discovery {
    processes: Vec<Process>,
    warnings: Vec<String>,
}

impl Discovery {
    /// Returns the discovered process instances.
    #[must_use]
    pub fn processes(&self) -> &[Process] {
        &self.processes
    }

    /// Consumes the result and returns the discovered process instances.
    #[must_use]
    pub fn into_processes(self) -> Vec<Process> {
        self.processes
    }

    /// Returns nonfatal discovery warnings.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

/// One monitored process instance.
#[derive(Clone)]
pub struct Process {
    io: MonitorIo,
    descriptor: MonitorDescriptor,
    recording: RecordingConfiguration,
}

impl Process {
    /// Returns the application name from the monitor descriptor.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.descriptor.name
    }

    /// Returns the optional application instance label.
    #[must_use]
    pub fn instance(&self) -> Option<&str> {
        self.descriptor.instance.as_deref()
    }

    /// Returns the operating-system process identifier.
    #[must_use]
    pub const fn process_id(&self) -> u32 {
        self.descriptor.process_id
    }

    /// Returns the process-instance identity as lowercase hexadecimal text.
    #[must_use]
    pub fn instance_id(&self) -> String {
        self.descriptor.instance_id.to_hex()
    }

    /// Returns the verified monitor descriptor.
    #[must_use]
    pub const fn descriptor(&self) -> &MonitorDescriptor {
        &self.descriptor
    }

    /// Returns the recording configuration read during discovery.
    #[must_use]
    pub const fn recording_configuration(&self) -> RecordingConfiguration {
        self.recording
    }

    /// Starts recording with `profile`.
    ///
    /// The monitor reads the applied configuration back before this method
    /// returns.
    ///
    /// # Errors
    ///
    /// Returns an error when the monitor cannot apply or confirm the profile.
    pub fn start_recording(&self, profile: Profile) -> Result<Recording, Error> {
        let configuration = profile.configuration();
        set_recording(&self.io, &self.descriptor, configuration)?;
        let mut process = self.clone();
        process.recording = configuration;
        Ok(Recording { process, profile })
    }

    /// Captures one encoded snapshot without stopping recording.
    ///
    /// # Errors
    ///
    /// Returns an error when the monitor rejects the request, transport I/O
    /// fails, or the response is invalid.
    pub fn capture_snapshot(&self) -> Result<Snapshot, Error> {
        match command(&self.io, &self.descriptor, &Request::CaptureSnapshot(SnapshotOptions::default()))? {
            Response::Snapshot(bytes) => Ok(Snapshot { bytes }),
            _ => Err(Error::UnexpectedResponse),
        }
    }

    /// Stops every recording category for this process.
    ///
    /// # Errors
    ///
    /// Returns an error when the monitor cannot apply or confirm the stopped
    /// configuration.
    pub fn stop_recording(&self) -> Result<(), Error> {
        set_recording(&self.io, &self.descriptor, RecordingConfiguration::default())
    }
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process")
            .field("name", &self.name())
            .field("instance", &self.instance())
            .field("process_id", &self.process_id())
            .field("instance_id", &self.instance_id())
            .finish_non_exhaustive()
    }
}

/// An active recording session for one process instance.
pub struct Recording {
    process: Process,
    profile: Profile,
}

impl Recording {
    /// Returns the targeted process.
    #[must_use]
    pub const fn process(&self) -> &Process {
        &self.process
    }

    /// Returns the active recording profile.
    #[must_use]
    pub const fn profile(&self) -> Profile {
        self.profile
    }

    /// Captures one encoded snapshot without stopping recording.
    ///
    /// # Errors
    ///
    /// Returns an error when the monitor rejects the request, transport I/O
    /// fails, or the response is invalid.
    pub fn capture_snapshot(&self) -> Result<Snapshot, Error> {
        self.process.capture_snapshot()
    }

    /// Stops every recording category for the targeted process.
    ///
    /// This method consumes the session because the active profile no longer
    /// describes the process after a successful stop.
    ///
    /// # Errors
    ///
    /// Returns an error when the monitor cannot apply or confirm the stopped
    /// configuration.
    pub fn stop(self) -> Result<(), Error> {
        self.process.stop_recording()
    }
}

impl fmt::Debug for Recording {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recording")
            .field("process", &self.process)
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

/// One encoded Seismograph snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    bytes: Vec<u8>,
}

impl Snapshot {
    /// Returns the encoded snapshot bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Consumes the snapshot and returns its encoded bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// A recording lifecycle failure.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Native or mocked I/O failed.
    Io(io::Error),
    /// Monitor protocol or discovery failed.
    Protocol(seismograph_protocol::Error),
    /// The monitor rejected a request.
    Remote(String),
    /// The monitor returned the wrong response or request identity.
    UnexpectedResponse,
    /// The monitor did not retain the requested configuration.
    ConfigurationMismatch,
    /// No live monitor matches the process identifier.
    ProcessNotFound(u32),
    /// Process identifier zero is not valid.
    InvalidProcessId,
}

impl Error {
    fn is_stale_endpoint(&self) -> bool {
        matches!(
            self,
            Self::Io(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Protocol(error) => error.fmt(f),
            Self::Remote(message) => write!(f, "monitor rejected the request: {message}"),
            Self::UnexpectedResponse => f.write_str("monitor returned an unexpected response"),
            Self::ConfigurationMismatch => f.write_str("monitor did not retain the requested recording configuration"),
            Self::ProcessNotFound(process_id) => write!(f, "no live Seismograph monitor found for process {process_id}"),
            Self::InvalidProcessId => f.write_str("process ID must be greater than zero"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Protocol(error) => Some(error),
            Self::Remote(_)
            | Self::UnexpectedResponse
            | Self::ConfigurationMismatch
            | Self::ProcessNotFound(_)
            | Self::InvalidProcessId => None,
        }
    }
}

fn set_recording(io: &MonitorIo, descriptor: &MonitorDescriptor, configuration: RecordingConfiguration) -> Result<(), Error> {
    match command(io, descriptor, &Request::SetRecording(configuration))? {
        Response::Acknowledged => {}
        _ => return Err(Error::UnexpectedResponse),
    }
    if handshake(io, descriptor)? != configuration {
        return Err(Error::ConfigurationMismatch);
    }
    Ok(())
}

fn handshake(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<RecordingConfiguration, Error> {
    let mut stream = connect(io, descriptor)?;
    write_request(&mut stream, 1, &Request::Hello).map_err(Error::Protocol)?;
    let response = match read_control_response(&mut stream).map_err(Error::Protocol)? {
        (1, Response::Hello { instance_id, recording }) if instance_id == descriptor.instance_id => Ok(recording),
        (_, Response::Error(message)) => Err(Error::Remote(message)),
        _ => Err(Error::UnexpectedResponse),
    };
    let close = stream.close().map_err(Error::Io);
    match response {
        Ok(recording) => close.map(|()| recording),
        Err(error) => Err(error),
    }
}

fn command(io: &MonitorIo, descriptor: &MonitorDescriptor, request: &Request) -> Result<Response, Error> {
    let mut stream = connected_stream(io, descriptor)?;
    write_request(&mut stream, 2, request).map_err(Error::Protocol)?;
    let snapshot = matches!(request, Request::CaptureSnapshot(_));
    if snapshot {
        stream.set_read_timeout(None).map_err(Error::Io)?;
    }
    let (request_id, response) = if snapshot {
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

fn connected_stream(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<ClientConnection, Error> {
    let mut stream = connect(io, descriptor)?;
    write_request(&mut stream, 1, &Request::Hello).map_err(Error::Protocol)?;
    match read_control_response(&mut stream).map_err(Error::Protocol)? {
        (1, Response::Hello { instance_id, .. }) if instance_id == descriptor.instance_id => {}
        (_, Response::Error(message)) => return Err(Error::Remote(message)),
        _ => return Err(Error::UnexpectedResponse),
    }
    Ok(stream)
}

fn connect(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<ClientConnection, Error> {
    let stream = Connection::connect(io, descriptor, CONNECT_TIMEOUT).map_err(Error::Io)?;
    ClientConnection::new(io, stream).map_err(Error::Io)
}

struct ClientConnection {
    io: MonitorIo,
    stream: Connection,
    deadline: Option<Instant>,
}

impl ClientConnection {
    fn new(io: &MonitorIo, stream: Connection) -> io::Result<Self> {
        let mut connection = Self {
            io: io.clone(),
            stream,
            deadline: None,
        };
        connection.set_read_timeout(Some(IO_TIMEOUT))?;
        connection.stream.set_write_timeout(Some(IO_TIMEOUT))?;
        Ok(connection)
    }

    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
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

    fn remaining(&self) -> io::Result<Option<Duration>> {
        self.deadline
            .map(|deadline| {
                deadline
                    .checked_duration_since(self.io.instant())
                    .filter(|remaining| !remaining.is_zero())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "monitor response timed out"))
            })
            .transpose()
    }

    fn close(&self) -> io::Result<()> {
        self.stream.close()
    }
}

impl Read for ClientConnection {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.remaining()?)?;
        self.stream.read(buf)
    }
}

impl Write for ClientConnection {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.remaining()?)?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
