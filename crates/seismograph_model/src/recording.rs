// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Recording lifecycle control for monitored processes.

use std::fmt;
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy, Request, Response, SnapshotOptions};
use seismograph_protocol::monitor::MonitorDescriptor;
use seismograph_protocol::transport::Connection;
use seismograph_protocol::{read_control_response, read_response, write_request};
use serde::{Deserialize, Serialize};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SAMPLING_ONE_IN: u32 = 1_048_576;
const MIN_EVENT_CAPACITY_PER_THREAD: u32 = 64;
const MAX_EVENT_CAPACITY_PER_THREAD: u32 = 1_048_576;

/// A serializable recording configuration with builder-style setters.
///
/// The default profile records nothing. Preset constructors enable one or all
/// categories. Setters can combine categories:
///
/// ```
/// use seismograph_model::recording::Profile;
///
/// let profile = Profile::default()
///     .runtime_tasks(true)
///     .io(true)
///     .backtraces(true);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Profile(ProfileData);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProfileData {
    allocations: Enabled,
    general_events: Enabled,
    arc_dereferences: Enabled,
    runtime_tasks: Enabled,
    io: Enabled,
    cache: Enabled,
    backtraces: Enabled,
    sampling_one_in: NonZeroU32,
    event_capacity_per_thread: NonZeroU32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
struct Enabled(bool);

impl Profile {
    /// Records every supported category with backtraces.
    #[must_use]
    pub fn full() -> Self {
        Self::default()
            .allocations(true)
            .general_events(true)
            .arc_dereferences(true)
            .runtime_tasks(true)
            .io(true)
            .cache(true)
            .backtraces(true)
    }

    /// Records allocation lifecycle events with backtraces.
    #[must_use]
    pub fn allocations_only() -> Self {
        Self::default().allocations(true).backtraces(true)
    }

    /// Records general primitive events with backtraces.
    #[must_use]
    pub fn general_events_only() -> Self {
        Self::default().general_events(true).backtraces(true)
    }

    /// Records `Arc` dereference events with backtraces.
    #[must_use]
    pub fn arc_dereferences_only() -> Self {
        Self::default().arc_dereferences(true).backtraces(true)
    }

    /// Records runtime task and scheduling events with backtraces.
    #[must_use]
    pub fn runtime_tasks_only() -> Self {
        Self::default().runtime_tasks(true).backtraces(true)
    }

    /// Records I/O operation events with backtraces.
    #[must_use]
    pub fn io_only() -> Self {
        Self::default().io(true).backtraces(true)
    }

    /// Records cache operation events with backtraces.
    #[must_use]
    pub fn cache_only() -> Self {
        Self::default().cache(true).backtraces(true)
    }

    /// Enables or disables allocation lifecycle events.
    #[must_use]
    pub const fn allocations(mut self, enabled: bool) -> Self {
        self.0.allocations = Enabled(enabled);
        self
    }

    /// Enables or disables general primitive events.
    #[must_use]
    pub const fn general_events(mut self, enabled: bool) -> Self {
        self.0.general_events = Enabled(enabled);
        self
    }

    /// Enables or disables `Arc` dereference events.
    #[must_use]
    pub const fn arc_dereferences(mut self, enabled: bool) -> Self {
        self.0.arc_dereferences = Enabled(enabled);
        self
    }

    /// Enables or disables runtime task and scheduling events.
    #[must_use]
    pub const fn runtime_tasks(mut self, enabled: bool) -> Self {
        self.0.runtime_tasks = Enabled(enabled);
        self
    }

    /// Enables or disables I/O operation events.
    #[must_use]
    pub const fn io(mut self, enabled: bool) -> Self {
        self.0.io = Enabled(enabled);
        self
    }

    /// Enables or disables cache operation events.
    #[must_use]
    pub const fn cache(mut self, enabled: bool) -> Self {
        self.0.cache = Enabled(enabled);
        self
    }

    /// Enables or disables backtraces for every recorded category.
    #[must_use]
    pub const fn backtraces(mut self, enabled: bool) -> Self {
        self.0.backtraces = Enabled(enabled);
        self
    }

    /// Sets the object sampling rate for every recorded category.
    #[must_use]
    pub const fn sampling_one_in(mut self, sampling_one_in: NonZeroU32) -> Self {
        self.0.sampling_one_in = sampling_one_in;
        self
    }

    /// Sets the event capacity for each participating thread.
    #[must_use]
    pub const fn event_capacity_per_thread(mut self, event_capacity_per_thread: NonZeroU32) -> Self {
        self.0.event_capacity_per_thread = event_capacity_per_thread;
        self
    }

    /// Validates protocol limits for this profile.
    ///
    /// # Errors
    ///
    /// Returns an error when sampling exceeds 1,048,576 or event capacity is
    /// not a power of two from 64 through 1,048,576. At least one recording
    /// category must be enabled.
    pub fn validate(self) -> Result<(), Error> {
        // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "category enablement uses unordered any(), so reversing this fixed array preserves the result")]
        if ![
            self.0.allocations,
            self.0.general_events,
            self.0.arc_dereferences,
            self.0.runtime_tasks,
            self.0.io,
            self.0.cache,
        ]
        .into_iter()
        .any(|enabled| enabled.0)
        {
            return Err(Error::InvalidProfile("at least one recording category must be enabled".into()));
        }
        let sampling_one_in = self.0.sampling_one_in.get();
        if sampling_one_in > MAX_SAMPLING_ONE_IN {
            return Err(Error::InvalidProfile(format!(
                "sampling_one_in must not exceed {MAX_SAMPLING_ONE_IN}"
            )));
        }
        let event_capacity_per_thread = self.0.event_capacity_per_thread.get();
        let minimum = MIN_EVENT_CAPACITY_PER_THREAD;
        let maximum = MAX_EVENT_CAPACITY_PER_THREAD;
        // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "the adjacent values outside this range are not powers of two, so expanding either boundary by one admits no profile")]
        if !(minimum..=maximum).contains(&event_capacity_per_thread) || !event_capacity_per_thread.is_power_of_two() {
            return Err(Error::InvalidProfile(format!(
                "event_capacity_per_thread must be a power of two from {MIN_EVENT_CAPACITY_PER_THREAD} through {MAX_EVENT_CAPACITY_PER_THREAD}"
            )));
        }
        Ok(())
    }

    fn configuration(self) -> Result<RecordingConfiguration, Error> {
        self.validate()?;
        let policy = |enabled| RecordingPolicy {
            enabled,
            capture_backtraces: enabled && self.0.backtraces.0,
            sampling_one_in: if enabled { self.0.sampling_one_in.get() } else { 1 },
        };
        Ok(RecordingConfiguration {
            allocations: policy(self.0.allocations.0),
            general_events: policy(self.0.general_events.0),
            arc_dereferences: policy(self.0.arc_dereferences.0),
            runtime_tasks: policy(self.0.runtime_tasks.0),
            io: policy(self.0.io.0),
            cache: policy(self.0.cache.0),
            event_capacity_per_thread: self.0.event_capacity_per_thread.get(),
        })
    }
}

impl Default for ProfileData {
    fn default() -> Self {
        let configuration = RecordingConfiguration::default();
        Self {
            allocations: Enabled::default(),
            general_events: Enabled::default(),
            arc_dereferences: Enabled::default(),
            runtime_tasks: Enabled::default(),
            io: Enabled::default(),
            cache: Enabled::default(),
            backtraces: Enabled::default(),
            sampling_one_in: NonZeroU32::new(1).expect("one is nonzero"),
            event_capacity_per_thread: NonZeroU32::new(configuration.event_capacity_per_thread)
                .expect("the protocol default event capacity is nonzero"),
        }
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
                if !matches_process(process_id, descriptor.process_id) {
                    continue;
                }
                match handshake(&self.io, &descriptor) {
                    Ok(recording) => {
                        discovery.add_process(Process {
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
        Ok(discovery)
    }
}

fn matches_process(expected: Option<u32>, actual: u32) -> bool {
    expected.is_none_or(|expected| expected == actual)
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
    fn add_process(&mut self, process: Process) {
        let key = (
            &process.descriptor.owner,
            &process.descriptor.name,
            &process.descriptor.instance,
            process.descriptor.process_id,
        );
        let index = self
            .processes
            .binary_search_by(|candidate| {
                (
                    &candidate.descriptor.owner,
                    &candidate.descriptor.name,
                    &candidate.descriptor.instance,
                    candidate.descriptor.process_id,
                )
                    .cmp(&key)
            })
            .unwrap_or_else(|index| index);
        self.processes.insert(index, process);
    }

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
        let configuration = profile.configuration()?;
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
        match capture_command(&self.io, &self.descriptor, SnapshotOptions::default())? {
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
    /// The monitor applied a configuration but confirmation failed.
    RecordingUnconfirmed(Box<Self>),
    /// A profile contains values outside protocol limits.
    InvalidProfile(String),
    /// No live monitor matches the process identifier.
    ProcessNotFound(u32),
    /// Process identifier zero is not valid.
    InvalidProcessId,
}

impl Error {
    /// Returns true when recording may have started before this error.
    #[must_use]
    pub fn may_have_started_recording(&self) -> bool {
        matches!(self, Self::RecordingUnconfirmed(_))
    }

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
            Self::RecordingUnconfirmed(error) => {
                write!(f, "recording configuration was applied but could not be confirmed: {error}")
            }
            Self::InvalidProfile(message) => write!(f, "invalid recording profile: {message}"),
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
            Self::RecordingUnconfirmed(error) => Some(error),
            Self::Remote(_)
            | Self::UnexpectedResponse
            | Self::ConfigurationMismatch
            | Self::InvalidProfile(_)
            | Self::ProcessNotFound(_)
            | Self::InvalidProcessId => None,
        }
    }
}

fn set_recording(io: &MonitorIo, descriptor: &MonitorDescriptor, configuration: RecordingConfiguration) -> Result<(), Error> {
    set_recording_command(io, descriptor, configuration)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "recording integration tests inject readback failures; the diff selector cannot associate this private adapter")]
    let confirmed = handshake(io, descriptor).map_err(|error| Error::RecordingUnconfirmed(Box::new(error)))?;
    if confirmed != configuration {
        return Err(Error::RecordingUnconfirmed(Box::new(Error::ConfigurationMismatch)));
    }
    Ok(())
}

fn set_recording_command(io: &MonitorIo, descriptor: &MonitorDescriptor, configuration: RecordingConfiguration) -> Result<(), Error> {
    let mut stream = connected_stream(io, descriptor)?;
    write_request(&mut stream, 2, &Request::SetRecording(configuration))
        .map_err(Error::Protocol)
        .map_err(recording_unconfirmed)?;
    let (request_id, response) = read_control_response(&mut stream)
        .map_err(Error::Protocol)
        .map_err(recording_unconfirmed)?;
    if request_id != 2 {
        return Err(Error::RecordingUnconfirmed(Box::new(Error::UnexpectedResponse)));
    }
    match response {
        Response::Acknowledged => stream.close().map_err(Error::Io).map_err(recording_unconfirmed),
        Response::Error(message) => Err(Error::Remote(message)),
        _ => Err(Error::RecordingUnconfirmed(Box::new(Error::UnexpectedResponse))),
    }
}

fn recording_unconfirmed(error: Error) -> Error {
    Error::RecordingUnconfirmed(Box::new(error))
}

// #[gamma::skip(fn_value.ok_default, tag = "timeout", reason = "handshake response tests reject a fabricated default result, but the Windows CI campaign exceeded its per-mutant timeout")]
fn handshake(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<RecordingConfiguration, Error> {
    let mut stream = connect(io, descriptor)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "recording integration tests cover handshake write failures; the diff selector cannot associate this private adapter")]
    write_request(&mut stream, 1, &Request::Hello).map_err(Error::Protocol)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "recording integration tests cover malformed handshake responses; the diff selector cannot associate this private adapter")]
    let response = match read_control_response(&mut stream).map_err(Error::Protocol)? {
        // #[gamma::skip(match_guard.always_true, tag = "timeout", reason = "the wrong-instance integration test rejects this mutation, but the campaign exceeded its per-mutant timeout")]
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

fn capture_command(io: &MonitorIo, descriptor: &MonitorDescriptor, options: SnapshotOptions) -> Result<Response, Error> {
    let mut stream = connected_stream(io, descriptor)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "recording integration tests inject command write failures; the diff selector cannot associate this private adapter")]
    write_request(&mut stream, 2, &Request::CaptureSnapshot(options)).map_err(Error::Protocol)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "unit tests inject read-timeout setup failures; the diff selector cannot associate this private adapter")]
    stream.set_read_timeout(None).map_err(Error::Io)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "tests cover malformed large snapshot frames; the diff selector cannot associate this private adapter")]
    let (request_id, response) = read_response(&mut stream).map_err(Error::Protocol)?;
    if request_id != 2 {
        return Err(Error::UnexpectedResponse);
    }
    // #[gamma::skip(try.propagate_to_unwrap, reason = "unit tests inject close failures; the diff selector cannot associate this private adapter")]
    stream.close().map_err(Error::Io)?;
    match response {
        Response::Error(message) => Err(Error::Remote(message)),
        response => Ok(response),
    }
}

fn connected_stream(io: &MonitorIo, descriptor: &MonitorDescriptor) -> Result<ClientConnection, Error> {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "recording integration tests cover connection failures; the diff selector cannot associate this private adapter")]
    let mut stream = connect(io, descriptor)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "recording integration tests cover authentication write failures; the diff selector cannot associate this private adapter")]
    write_request(&mut stream, 1, &Request::Hello).map_err(Error::Protocol)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "recording integration tests cover remote and malformed authentication responses; the diff selector cannot associate this private adapter")]
    match read_control_response(&mut stream).map_err(Error::Protocol)? {
        // #[gamma::skip(match_guard.always_true, tag = "timeout", reason = "the wrong-instance integration test rejects this mutation, but the campaign exceeded its per-mutant timeout")]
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
        // #[gamma::skip(option.some_to_none, reason = "unit tests assert the finite initial read deadline; the diff selector cannot associate this private adapter")]
        connection.set_read_timeout(Some(IO_TIMEOUT))?;
        // #[gamma::skip(option.some_to_none, reason = "unit tests assert the finite initial write deadline; the diff selector cannot associate this private adapter")]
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
        // #[gamma::skip(try.propagate_to_unwrap, reason = "unit tests advance the mock deadline and assert the timeout error; the diff selector cannot associate this private adapter")]
        self.stream.set_read_timeout(self.remaining()?)?;
        self.stream.read(buf)
    }
}

impl Write for ClientConnection {
    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "the byte-forwarding unit test rejects a fabricated one-byte write, but the campaign exceeded its per-mutant timeout")]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // #[gamma::skip(try.propagate_to_unwrap, reason = "unit tests advance the mock deadline and assert the timeout error; the diff selector cannot associate this private adapter")]
        self.stream.set_write_timeout(self.remaining()?)?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::io::{Read as _, Write as _};

    use seismograph_protocol::io::{IoOperation, MonitorIoControl};
    use seismograph_protocol::monitor::{InstanceId, MonitorEndpoint};

    use super::*;

    #[test]
    fn profiles_enable_only_their_documented_categories() {
        let enabled = RecordingPolicy {
            enabled: true,
            capture_backtraces: true,
            sampling_one_in: 1,
        };
        let disabled = RecordingPolicy::default();
        for (profile, expected) in [
            (
                Profile::full(),
                RecordingConfiguration {
                    allocations: enabled,
                    general_events: enabled,
                    arc_dereferences: enabled,
                    runtime_tasks: enabled,
                    io: enabled,
                    cache: enabled,
                    ..RecordingConfiguration::default()
                },
            ),
            (
                Profile::allocations_only(),
                RecordingConfiguration {
                    allocations: enabled,
                    ..RecordingConfiguration::default()
                },
            ),
            (
                Profile::general_events_only(),
                RecordingConfiguration {
                    general_events: enabled,
                    ..RecordingConfiguration::default()
                },
            ),
            (
                Profile::arc_dereferences_only(),
                RecordingConfiguration {
                    arc_dereferences: enabled,
                    ..RecordingConfiguration::default()
                },
            ),
            (
                Profile::runtime_tasks_only(),
                RecordingConfiguration {
                    runtime_tasks: enabled,
                    ..RecordingConfiguration::default()
                },
            ),
            (
                Profile::io_only(),
                RecordingConfiguration {
                    io: enabled,
                    ..RecordingConfiguration::default()
                },
            ),
            (
                Profile::cache_only(),
                RecordingConfiguration {
                    cache: enabled,
                    ..RecordingConfiguration::default()
                },
            ),
        ] {
            let actual = profile.configuration().unwrap();
            assert_eq!(actual, expected, "{profile:?}");
            for policy in [
                actual.allocations,
                actual.general_events,
                actual.arc_dereferences,
                actual.runtime_tasks,
                actual.io,
                actual.cache,
            ] {
                assert!(policy == enabled || policy == disabled);
            }
        }

        let custom = Profile::default()
            .runtime_tasks(true)
            .io(true)
            .backtraces(true)
            .sampling_one_in(NonZeroU32::new(10).unwrap());
        let actual = custom.configuration().unwrap();
        assert_eq!(
            actual.runtime_tasks,
            RecordingPolicy {
                enabled: true,
                capture_backtraces: true,
                sampling_one_in: 10,
            }
        );
        assert_eq!(actual.io, actual.runtime_tasks);
        assert_eq!(actual.allocations, RecordingPolicy::default());
        assert_eq!(actual.cache, RecordingPolicy::default());
        assert_eq!(
            Profile::default().runtime_tasks(true).configuration().unwrap().runtime_tasks,
            RecordingPolicy {
                enabled: true,
                capture_backtraces: false,
                sampling_one_in: 1,
            }
        );
    }

    #[test]
    fn recording_errors_preserve_messages_and_sources() {
        let io = Error::Io(io::Error::other("transport failed"));
        let protocol = Error::Protocol(seismograph_protocol::Error::InvalidMessage);
        assert_eq!(io.to_string(), "transport failed");
        assert_eq!(protocol.to_string(), "invalid Seismograph monitor message");
        assert!(io.source().is_some());
        assert!(protocol.source().is_some());
        assert_eq!(Error::Remote("busy".into()).to_string(), "monitor rejected the request: busy");
        assert_eq!(Error::UnexpectedResponse.to_string(), "monitor returned an unexpected response");
        assert_eq!(
            Error::ConfigurationMismatch.to_string(),
            "monitor did not retain the requested recording configuration"
        );
        let unconfirmed = Error::RecordingUnconfirmed(Box::new(Error::ConfigurationMismatch));
        assert!(unconfirmed.may_have_started_recording());
        assert_eq!(
            unconfirmed.to_string(),
            "recording configuration was applied but could not be confirmed: monitor did not retain the requested recording configuration"
        );
        assert!(unconfirmed.source().is_some());
        assert_eq!(
            Error::InvalidProfile("sampling is too large".into()).to_string(),
            "invalid recording profile: sampling is too large"
        );
        assert!(!Error::InvalidProfile("invalid".into()).may_have_started_recording());
        assert_eq!(
            Error::ProcessNotFound(42).to_string(),
            "no live Seismograph monitor found for process 42"
        );
        assert_eq!(Error::InvalidProcessId.to_string(), "process ID must be greater than zero");
        for error in [
            Error::Remote("busy".into()),
            Error::UnexpectedResponse,
            Error::ConfigurationMismatch,
            Error::InvalidProfile("invalid".into()),
            Error::ProcessNotFound(42),
            Error::InvalidProcessId,
        ] {
            assert!(error.source().is_none());
        }

        assert!(Error::Io(io::ErrorKind::NotFound.into()).is_stale_endpoint());
        assert!(Error::Io(io::ErrorKind::ConnectionRefused.into()).is_stale_endpoint());
        assert!(!Error::Io(io::ErrorKind::PermissionDenied.into()).is_stale_endpoint());
        assert!(!Error::Protocol(seismograph_protocol::Error::InvalidMessage).is_stale_endpoint());
    }

    #[test]
    fn process_filtering_and_insertion_are_deterministic() {
        assert!(matches_process(None, 42));
        assert!(matches_process(Some(42), 42));
        assert!(!matches_process(Some(41), 42));

        let (io, _) = MonitorIo::new_mocked();
        let owner = io.current_owner().unwrap();
        let process = |name: &str, process_id, instance_id| Process {
            io: io.clone(),
            descriptor: MonitorDescriptor {
                name: name.into(),
                instance: None,
                process_id,
                instance_id: InstanceId::from_bytes([instance_id; 16]),
                endpoint: MonitorEndpoint::for_instance(
                    std::path::Path::new(r"C:\seismograph-mock"),
                    &owner,
                    process_id,
                    InstanceId::from_bytes([instance_id; 16]),
                ),
                owner: owner.clone(),
            },
            recording: RecordingConfiguration::default(),
        };
        let mut discovery = Discovery::default();
        discovery.add_process(process("zeta", 42, 2));
        discovery.add_process(process("alpha", 43, 3));
        discovery.add_process(process("alpha", 41, 1));
        assert_eq!(
            discovery
                .processes()
                .iter()
                .map(|process| (process.name().to_owned(), process.process_id()))
                .collect::<Vec<_>>(),
            [("alpha".into(), 41), ("alpha".into(), 43), ("zeta".into(), 42)]
        );
    }

    fn connection_fixture() -> (ClientConnection, Connection, MonitorIoControl) {
        let (io, control) = MonitorIo::new_mocked();
        let (client, peer) = control.connected_pair();
        (ClientConnection::new(&io, client).unwrap(), peer, control)
    }

    #[test]
    fn client_connection_tracks_deadlines_and_rejects_elapsed_or_unbounded_timeouts() {
        let (mut connection, _peer, control) = connection_fixture();
        assert_eq!(connection.remaining().unwrap(), Some(IO_TIMEOUT));
        connection.set_read_timeout(None).unwrap();
        assert_eq!(connection.remaining().unwrap(), None);
        connection.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        control.advance_time(Duration::from_secs(1));
        let error = connection.remaining().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "monitor response timed out");

        let error = connection.set_read_timeout(Some(Duration::MAX)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "monitor response deadline is too large");
    }

    #[test]
    fn client_connection_forwards_bytes_and_every_io_failure() {
        let (mut connection, mut peer, _control) = connection_fixture();
        connection.write_all(b"request").unwrap();
        let mut bytes = [0; 7];
        peer.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"request");
        peer.write_all(b"response").unwrap();
        let mut bytes = [0; 8];
        connection.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"response");

        for (operation, call) in [
            (
                IoOperation::ReadTimeout,
                Box::new(|connection: &mut ClientConnection| {
                    let mut byte = [0];
                    connection.read(&mut byte).map(|_read| ())
                }) as Box<dyn Fn(&mut ClientConnection) -> io::Result<()>>,
            ),
            (
                IoOperation::WriteTimeout,
                Box::new(|connection: &mut ClientConnection| connection.write(b"x").map(|_written| ())),
            ),
            (IoOperation::Flush, Box::new(ClientConnection::flush)),
            (IoOperation::Close, Box::new(|connection: &mut ClientConnection| connection.close())),
        ] {
            let (mut connection, _peer, control) = connection_fixture();
            control.fail_next(operation, io::Error::other("injected failure"));
            assert_eq!(call(&mut connection).unwrap_err().to_string(), "injected failure");
        }
    }

    #[test]
    fn client_connection_construction_propagates_timeout_setup_failures() {
        for operation in [IoOperation::ReadTimeout, IoOperation::WriteTimeout] {
            let (io, control) = MonitorIo::new_mocked();
            let (client, _peer) = control.connected_pair();
            control.fail_next(operation, io::Error::other("timeout setup failed"));
            assert_eq!(
                ClientConnection::new(&io, client).err().unwrap().to_string(),
                "timeout setup failed"
            );
        }
    }
}
