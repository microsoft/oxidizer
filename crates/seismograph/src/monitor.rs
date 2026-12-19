// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-gated local monitor server.
//!
//! Each monitor publishes a Unix socket or local Windows named pipe in the
//! user's private registry. The owning user and root/elevated administrators
//! can connect through OS access control; no authentication token is needed.
//!
//! On Unix the monitor first tries `$XDG_RUNTIME_DIR/seismograph`. If the
//! directory is unavailable or read-only, the monitor uses a private directory
//! under `/tmp` and reports the path on standard error. The CLI must see the
//! same `/tmp` to find that monitor. Windows uses local application data.
//! The monitor never relaxes permissions on existing directories.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use std::{fmt, io};

use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::MonitorIo;
#[cfg(test)]
use seismograph_protocol::message::SnapshotOptions;
use seismograph_protocol::message::{
    EventBufferDisposition, EventClassCounts, RecorderActivity, RecorderStatistics, RecordingConfiguration, Request, Response,
    ThreadRecorderStatistics,
};
#[cfg(test)]
use seismograph_protocol::monitor::InstanceId;
use seismograph_protocol::monitor::{MonitorDescriptor, MonitorEndpoint};
use seismograph_protocol::transport::{Connection, Listener};

use crate::Error;
use crate::recorder::SuppressionGuard;

const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(50);
const CLIENT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
// Abandoned interactive clients should release their worker and socket promptly.
const CLIENT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
// Bound detached worker and socket overhead per monitored process.
const MAX_CONCURRENT_CLIENTS: usize = 16;
static SNAPSHOT_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Running OS-authorized local monitor.
#[derive(derive_more::Debug)]
#[non_exhaustive]
pub struct Monitor {
    descriptor: MonitorDescriptor,
    descriptor_path: PathBuf,
    #[debug(skip)]
    io: MonitorIo,
    #[debug(skip)]
    stop: Arc<AtomicBool>,
    #[debug(skip)]
    active_clients: Arc<ActiveClients>,
    #[debug(skip)]
    last_error: Arc<Mutex<Option<String>>>,
    #[debug(skip)]
    thread: Option<ListenerThread>,
    #[debug(skip)]
    _directory: Directory,
    #[cfg(any(test, feature = "test-util"))]
    #[debug(skip)]
    _fixture: Option<seismograph_protocol::testing::Directory>,
}

enum ListenerThread {
    Native(JoinHandle<()>),
    #[cfg(test)]
    Injected(fn() -> thread::Result<()>),
}

impl ListenerThread {
    fn join(self) -> thread::Result<()> {
        match self {
            Self::Native(thread) => thread.join(),
            #[cfg(test)]
            Self::Injected(join) => join(),
        }
    }
}

impl Monitor {
    /// Creates a monitor builder.
    #[must_use]
    pub const fn builder() -> Builder {
        Builder {
            name: None,
            instance: None,
            io: None,
            #[cfg(any(test, feature = "test-util"))]
            isolated: false,
        }
    }

    /// Returns this process instance's published descriptor.
    #[must_use]
    pub const fn descriptor(&self) -> &MonitorDescriptor {
        &self.descriptor
    }

    /// Returns the most recent background connection error.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Returns clones of the registered server connections for testing.
    ///
    /// Use `seismograph_protocol::testing` to observe read progress and pending
    /// native reads. Retained clones keep the peer open until explicit shutdown.
    ///
    /// # Errors
    ///
    /// Returns an error if duplicating a connection fails.
    #[cfg(any(test, feature = "test-util"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "test-util")))]
    pub fn client_connections(&self) -> io::Result<Vec<Connection>> {
        self.active_clients
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .streams
            .values()
            .map(Connection::try_clone)
            .collect()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.active_clients.shutdown_all();
        finish_listener_thread(self.thread.take(), ListenerThread::join, || {
            eprintln!("seismograph: monitor listener thread panicked");
        });
        if let Err(error) = self.io.remove_descriptor(&self.descriptor_path) {
            eprintln!("seismograph: failed to remove monitor descriptor: {error}");
        }
    }
}

fn listener_join_failed(result: &thread::Result<()>) -> bool {
    result.is_err()
}

fn finish_listener_thread<T>(thread: Option<T>, join: impl FnOnce(T) -> thread::Result<()>, report: impl FnOnce()) {
    if let Some(thread) = thread
        && listener_join_failed(&join(thread))
    {
        report();
    }
}

/// Builder for an OS-authorized local monitor.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Builder {
    name: Option<String>,
    instance: Option<String>,
    io: Option<MonitorIo>,
    #[cfg(any(test, feature = "test-util"))]
    isolated: bool,
}

impl Builder {
    /// Creates a monitor builder with default settings.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "Self::default and Default::default invoke the same inferred Default implementation.")]
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects the I/O capability shared by this monitor and its workers.
    ///
    /// Omitting this uses native local I/O. Enable `seismograph_protocol`'s
    /// `test-util` feature on a dev-dependency to inject a mocked instance
    /// with deterministic errors and controlled deadlines.
    /// Replaces a previously selected isolated native fixture.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use seismograph::monitor::Monitor;
    /// use seismograph_protocol::io::MonitorIo;
    ///
    /// let monitor = Monitor::builder()
    ///     .name("worker")
    ///     .io(MonitorIo::new_native())
    ///     .start()?;
    /// # Ok::<(), seismograph::Error>(())
    /// ```
    #[must_use]
    pub fn io(mut self, io: MonitorIo) -> Self {
        self.io = Some(io);
        #[cfg(any(test, feature = "test-util"))]
        {
            self.isolated = false;
        }
        self
    }

    /// Sets the human-readable application name.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets an optional instance label used to distinguish similar processes.
    #[must_use]
    pub fn instance(mut self, instance: impl Into<String>) -> Self {
        self.instance = Some(instance.into());
        self
    }

    /// Starts the local listener and publishes its discovery descriptor.
    ///
    /// On Unix, if the OS denies a socket or descriptor write in the runtime
    /// directory, startup retries once in a private directory under `/tmp`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] when user storage is unavailable, ownership or
    /// permissions are unsafe, or identity generation, binding, discovery
    /// publication, or listener-thread creation fails.
    ///
    /// # Panics
    ///
    /// With `test-util`, panics if an explicitly selected isolated native test
    /// directory cannot be created or secured.
    pub fn start(self) -> Result<Monitor, Error> {
        self.start_with(spawn_listener_thread).map_err(Error::monitor)
    }

    /// Uses an isolated, correctly protected temporary registry for native tests.
    /// Replaces a previously selected I/O capability with native I/O.
    #[cfg(any(test, feature = "test-util"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "test-util")))]
    #[must_use]
    pub fn isolated(mut self) -> Self {
        self.isolated = true;
        self.io = None;
        self
    }

    fn start_with(
        self,
        spawn: impl FnOnce(
            MonitorIo,
            Listener,
            MonitorDescriptor,
            Arc<AtomicBool>,
            Arc<ActiveClients>,
            Arc<Mutex<Option<String>>>,
            &Path,
        ) -> Result<JoinHandle<()>, StartupFailure>,
    ) -> Result<Monitor, StartupFailure> {
        let io = self.io.unwrap_or_else(MonitorIo::new_native);
        let name = match self.name {
            Some(name) => name,
            None => default_application_name(&io)?,
        };
        if name.is_empty() || self.instance.as_ref().is_some_and(String::is_empty) {
            return Err(StartupFailure::InvalidIdentity);
        }

        let instance_id = io.instance_id().map_err(StartupFailure::Protocol)?;
        #[cfg(any(test, feature = "test-util"))]
        let fixture = self.isolated.then(seismograph_protocol::testing::Directory::new);
        let directory = monitor_directory(
            &io,
            #[cfg(any(test, feature = "test-util"))]
            fixture.as_ref(),
        )?;
        let process_id = io.process_id();
        let owner = directory.owner().clone();
        let descriptor = MonitorDescriptor {
            name,
            instance: self.instance,
            process_id,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
            owner,
        };
        let (directory, descriptor, listener, descriptor_path) = bind_and_publish(
            &io,
            directory,
            descriptor,
            #[cfg(unix)]
            Directory::temporary_fallback,
        )?;

        let stop = Arc::new(AtomicBool::new(false));
        let active_clients = Arc::new(ActiveClients::new());
        let last_error = Arc::new(Mutex::new(None));
        let thread = match spawn(
            io.clone(),
            listener,
            descriptor.clone(),
            Arc::clone(&stop),
            Arc::clone(&active_clients),
            Arc::clone(&last_error),
            &descriptor_path,
        ) {
            Ok(thread) => thread,
            Err(error) => {
                if let Err(cleanup) = io.remove_descriptor(&descriptor_path) {
                    eprintln!("seismograph: failed to clean up unpublished monitor: {cleanup}");
                }
                return Err(error);
            }
        };

        Ok(Monitor {
            descriptor,
            descriptor_path,
            io,
            stop,
            active_clients,
            last_error,
            thread: Some(ListenerThread::Native(thread)),
            _directory: directory,
            #[cfg(any(test, feature = "test-util"))]
            _fixture: fixture,
        })
    }
}

fn bind_and_publish(
    io: &MonitorIo,
    directory: Directory,
    descriptor: MonitorDescriptor,
    #[cfg(unix)] fallback: impl FnOnce(&Directory) -> Result<Option<Directory>, seismograph_protocol::Error>,
) -> Result<(Directory, MonitorDescriptor, Listener, PathBuf), StartupFailure> {
    // A failed publication drops its listener (and socket) before the retry.
    let attempt = |directory: &Directory, descriptor: &MonitorDescriptor| -> Result<_, StartupFailure> {
        let listener = Listener::bind(io, descriptor).map_err(StartupFailure::Bind)?;
        // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "Mutant 9967ccca96cd timed out: a blocking accept cannot observe shutdown without another client")]
        listener.set_nonblocking(true).map_err(StartupFailure::ConfigureListener)?;
        let path = io.publish_descriptor(directory, descriptor).map_err(StartupFailure::Protocol)?;
        Ok((listener, path))
    };
    match attempt(&directory, &descriptor) {
        Ok((listener, path)) => Ok((directory, descriptor, listener, path)),
        #[cfg(unix)]
        Err(error) if error.registry_write_denied() => {
            let temporary = match fallback(&directory) {
                Ok(Some(temporary)) => temporary,
                Ok(None) => return Err(error),
                Err(source) => return Err(error.with_fallback_failure(StartupFailure::Protocol(source))),
            };
            eprintln!(
                "seismograph: cannot use {}: {error}. Using private temporary registry {}",
                directory.path().display(),
                temporary.path().display()
            );
            let descriptor = MonitorDescriptor {
                endpoint: MonitorEndpoint::for_instance(temporary.path(), &descriptor.owner, descriptor.process_id, descriptor.instance_id),
                ..descriptor
            };
            let (listener, path) = attempt(&temporary, &descriptor).map_err(|failure| error.with_fallback_failure(failure))?;
            Ok((temporary, descriptor, listener, path))
        }
        Err(error) => Err(error),
    }
}

// #[gamma::skip(parameter.default_shadow, reason = "native fixture adapter: a present fixture owns a real protected directory and can only be constructed with filesystem I/O; mocked MonitorIo cannot represent this native fixture")]
fn monitor_directory(
    io: &MonitorIo,
    #[cfg(any(test, feature = "test-util"))] fixture: Option<&seismograph_protocol::testing::Directory>,
) -> Result<Directory, StartupFailure> {
    #[cfg(any(test, feature = "test-util"))]
    if let Some(fixture) = fixture {
        return Ok(fixture.open());
    }
    Directory::current(io).map_err(StartupFailure::Protocol)
}

fn default_application_name(io: &MonitorIo) -> Result<String, StartupFailure> {
    let path = io
        .current_exe()
        .map_err(|source| StartupFailure::Protocol(seismograph_protocol::Error::Io(source)))?;
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or(StartupFailure::InvalidIdentity)
}

struct ActiveClients {
    state: Mutex<ActiveClientsState>,
}

struct ActiveClientsState {
    accepting: bool,
    next_id: u64,
    streams: HashMap<u64, Connection>,
}

impl ActiveClients {
    fn new() -> Self {
        Self {
            state: Mutex::new(ActiveClientsState {
                accepting: true,
                next_id: 0,
                streams: HashMap::new(),
            }),
        }
    }

    fn register(self: &Arc<Self>, stream: &Connection) -> Result<Option<ActiveClient>, io::Error> {
        let tracked_stream = stream.try_clone()?;
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.accepting || state.streams.len() >= MAX_CONCURRENT_CLIENTS {
            return Ok(None);
        }
        let id = state.next_id;
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("monitor client identifier space exhausted"))?;
        state.streams.insert(id, tracked_stream);
        Ok(Some(ActiveClient {
            id,
            clients: Arc::clone(self),
        }))
    }

    fn shutdown_all(&self) {
        let streams = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.accepting = false;
            state.streams.drain().map(|(_id, stream)| stream).collect::<Vec<_>>()
        };
        for stream in streams {
            if let Err(error) = stream.close() {
                eprintln!("seismograph: failed to close monitor client: {error}");
            }
        }
    }
}

struct ActiveClient {
    id: u64,
    clients: Arc<ActiveClients>,
}

impl Drop for ActiveClient {
    fn drop(&mut self) {
        self.clients
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .streams
            .remove(&self.id);
    }
}

fn run_listener(
    io: &MonitorIo,
    listener: &Listener,
    descriptor: &MonitorDescriptor,
    stop: &Arc<AtomicBool>,
    active_clients: &Arc<ActiveClients>,
    last_error: &Arc<Mutex<Option<String>>>,
) {
    let _suppression = SuppressionGuard::enter();
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        match listener.accept() {
            Ok(stream) => {
                let registration = match active_clients.register(&stream) {
                    Ok(Some(registration)) => registration,
                    Ok(None) => {
                        close_rejected_client(&stream, last_error);
                        continue;
                    }
                    Err(error) => {
                        set_last_error(last_error, &error);
                        continue;
                    }
                };
                spawn_client_thread(io.clone(), stream, descriptor.clone(), Arc::clone(stop), registration, last_error);
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::PermissionDenied {
                    set_last_error(last_error, &error);
                } else if listener_accept_should_retry(error.kind()) {
                    io.wait(ACCEPT_RETRY_DELAY);
                } else {
                    set_last_error(last_error, &error);
                    break;
                }
            }
        }
    }
}

const fn listener_accept_should_retry(kind: io::ErrorKind) -> bool {
    matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}

fn close_rejected_client(stream: &Connection, last_error: &Mutex<Option<String>>) {
    if let Err(error) = stream.close() {
        set_last_error(last_error, &error);
    }
}

fn spawn_listener_thread(
    io: MonitorIo,
    listener: Listener,
    descriptor: MonitorDescriptor,
    stop: Arc<AtomicBool>,
    active_clients: Arc<ActiveClients>,
    last_error: Arc<Mutex<Option<String>>>,
    _descriptor_path: &Path,
) -> Result<JoinHandle<()>, StartupFailure> {
    thread::Builder::new()
        .name("seismograph-monitor".into())
        .spawn(move || run_listener(&io, &listener, &descriptor, &stop, &active_clients, &last_error))
        .map_err(StartupFailure::Spawn)
}

fn spawn_client_thread(
    io: MonitorIo,
    stream: Connection,
    descriptor: MonitorDescriptor,
    stop: Arc<AtomicBool>,
    registration: ActiveClient,
    last_error: &Arc<Mutex<Option<String>>>,
) {
    spawn_client_thread_with(io, stream, descriptor, stop, registration, last_error, |operation| {
        thread::Builder::new().name("seismograph-monitor-client".into()).spawn(operation)
    });
}

fn spawn_client_thread_with(
    io: MonitorIo,
    stream: Connection,
    descriptor: MonitorDescriptor,
    stop: Arc<AtomicBool>,
    registration: ActiveClient,
    last_error: &Arc<Mutex<Option<String>>>,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>>,
) {
    let worker_last_error = Arc::clone(last_error);
    let spawn_result = spawn(Box::new(move || {
        let _registration = registration;
        let _suppression = SuppressionGuard::enter();
        if let Err(error) = handle_client(&io, stream, &descriptor, &stop) {
            set_last_error(&worker_last_error, &error);
        }
    }));
    if let Err(error) = spawn_result {
        set_last_error(last_error, &error);
    }
}

fn set_last_error(last_error: &Mutex<Option<String>>, error: &impl fmt::Display) {
    *last_error.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error.to_string());
}

fn handle_client(io: &MonitorIo, stream: Connection, descriptor: &MonitorDescriptor, stop: &AtomicBool) -> Result<(), ClientError> {
    handle_client_with_timeouts(io, stream, descriptor, stop, CLIENT_HANDSHAKE_TIMEOUT, CLIENT_IDLE_TIMEOUT)
}

fn handle_client_with_timeouts(
    io: &MonitorIo,
    mut stream: Connection,
    descriptor: &MonitorDescriptor,
    stop: &AtomicBool,
    handshake_timeout: Duration,
    idle_timeout: Duration,
) -> Result<(), ClientError> {
    configure_client_stream(&stream)?;

    let (request_id, request) = read_request_with_timeout(io, &mut stream, stop, handshake_timeout, ReadTimeout::Handshake)?;
    let Request::Hello = request else {
        return Err(ClientError::HandshakeRequired);
    };
    let configuration = crate::recorder::configuration();
    seismograph_protocol::write_response(
        &mut stream,
        request_id,
        &Response::Hello {
            instance_id: descriptor.instance_id,
            recording: protocol_recording_configuration(
                configuration.policies.allocations,
                configuration.policies.general_events,
                configuration.policies.arc_dereferences,
                configuration.policies.runtime_tasks,
                configuration.policies.io,
                configuration.policies.cache,
                configuration.event_capacity_per_thread.get(),
            ),
        },
    )
    .map_err(ClientError::Protocol)?;

    loop {
        if stop.load(Ordering::Acquire) {
            // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            break;
        }
        let (request_id, request) = match read_request_with_timeout(io, &mut stream, stop, idle_timeout, ReadTimeout::Idle) {
            Ok(request) => request,
            Err(ClientError::Stopped | ClientError::Disconnected | ClientError::IdleTimedOut) => return Ok(()),
            Err(error) => return Err(error),
        };
        let response = connected_response_with_guard(&request);
        let mut writer = DeadlineWriter::new(io, &mut stream, CLIENT_WRITE_TIMEOUT);
        seismograph_protocol::write_response(&mut writer, request_id, &response.response).map_err(ClientError::Protocol)?;
    }
    Ok(())
}

// #[gamma::skip(fn_value.ok, tag = "timeout", reason = "November 4 SARIF mutant 4e1d496201c5 timed out after removing the client stream deadlines")]
fn configure_client_stream(stream: &Connection) -> Result<(), ClientError> {
    stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT)).map_err(ClientError::Io)
}

struct DeadlineWriter<'a> {
    io: MonitorIo,
    stream: &'a mut Connection,
    deadline: Instant,
}

impl<'a> DeadlineWriter<'a> {
    fn new(io: &MonitorIo, stream: &'a mut Connection, timeout: Duration) -> Self {
        Self {
            io: io.clone(),
            stream,
            deadline: io.instant() + timeout,
        }
    }

    fn apply_remaining_timeout(&self) -> io::Result<()> {
        let remaining = self
            .deadline
            .checked_duration_since(self.io.instant())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "Seismograph monitor response write timed out"))?;
        self.stream.set_write_timeout(Some(remaining))
    }
}

impl io::Write for DeadlineWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.apply_remaining_timeout()?;
        io::Write::write(self.stream, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.apply_remaining_timeout()?;
        io::Write::flush(self.stream)
    }
}

#[cfg(test)]
fn connected_response(request: &Request) -> Response {
    connected_response_with_guard(request).response
}

struct ConnectedResponse {
    response: Response,
    _snapshot_guard: Option<SnapshotRequestGuard>,
}

fn connected_response_with_guard(request: &Request) -> ConnectedResponse {
    match request {
        Request::ReadServerVersion => ConnectedResponse {
            response: Response::ServerVersion(env!("CARGO_PKG_VERSION").into()),
            _snapshot_guard: None,
        },
        Request::CaptureSnapshotAndStop => {
            let Ok(guard) = SnapshotRequestGuard::acquire() else {
                return ConnectedResponse {
                    response: Response::Error("a seismograph snapshot is already in progress".into()),
                    _snapshot_guard: None,
                };
            };
            ConnectedResponse {
                response: snapshot_response(crate::snapshot(
                    crate::snapshot::SnapshotOptions::new().event_buffers(crate::snapshot::EventBufferDisposition::Stop),
                )),
                _snapshot_guard: Some(guard),
            }
        }
        Request::ClearEventBuffers => {
            let Ok(_snapshot) = SnapshotRequestGuard::acquire() else {
                return ConnectedResponse {
                    response: Response::Error("a seismograph snapshot is already in progress".into()),
                    _snapshot_guard: None,
                };
            };
            ConnectedResponse {
                response: acknowledgement_response(crate::recorder::clear_buffers()),
                _snapshot_guard: None,
            }
        }
        Request::Hello => ConnectedResponse {
            response: Response::Error("handshake already completed".into()),
            _snapshot_guard: None,
        },
        Request::SetRecording(configuration) => ConnectedResponse {
            response: acknowledgement_response(apply_recording_configuration(*configuration)),
            _snapshot_guard: None,
        },
        Request::SetCacheRecording(policy) => {
            let configuration = crate::recorder::configuration();
            ConnectedResponse {
                response: crate::recorder::try_configure(configuration.cache(recorder_policy(*policy)))
                    .map_or_else(|error| Response::Error(error.to_string()), |()| Response::Acknowledged),
                _snapshot_guard: None,
            }
        }
        Request::CaptureSnapshot(options) => {
            let Ok(guard) = SnapshotRequestGuard::acquire() else {
                return ConnectedResponse {
                    response: Response::Error("a seismograph snapshot is already in progress".into()),
                    _snapshot_guard: None,
                };
            };
            let event_buffers = match options.event_buffers {
                EventBufferDisposition::Retain => crate::snapshot::EventBufferDisposition::Retain,
                EventBufferDisposition::Clear => crate::snapshot::EventBufferDisposition::Clear,
                EventBufferDisposition::Release => crate::snapshot::EventBufferDisposition::Release,
            };
            ConnectedResponse {
                response: snapshot_response(crate::snapshot(
                    crate::snapshot::SnapshotOptions::new().event_buffers(event_buffers),
                )),
                _snapshot_guard: Some(guard),
            }
        }
        Request::ReadRecorderStatistics => ConnectedResponse {
            response: recorder_statistics_response(),
            _snapshot_guard: None,
        },
        Request::ReadRecorderActivity => ConnectedResponse {
            response: recorder_activity_response(),
            _snapshot_guard: None,
        },
        Request::ReadCacheRecording => {
            let policy = protocol_recording_policy(crate::recorder::configuration().policies.cache);
            ConnectedResponse {
                response: Response::CacheRecording(policy),
                _snapshot_guard: None,
            }
        }
    }
}

fn apply_recording_configuration(configuration: RecordingConfiguration) -> Result<(), crate::Error> {
    let event_capacity_per_thread = crate::recorder::EventBufferCapacity::new(
        usize::try_from(configuration.event_capacity_per_thread).expect("Seismograph requires a target whose usize can represent u32"),
    );
    crate::recorder::try_configure(
        crate::recorder::Configuration::new()
            .allocations(recorder_policy(configuration.allocations))
            .general_events(recorder_policy(configuration.general_events))
            .arc_dereferences(recorder_policy(configuration.arc_dereferences))
            .runtime_tasks(recorder_policy(configuration.runtime_tasks))
            .io(recorder_policy(configuration.io))
            .cache(recorder_policy(configuration.cache))
            .event_capacity_per_thread(event_capacity_per_thread),
    )
}

fn acknowledgement_response(result: Result<(), crate::Error>) -> Response {
    result.map_or_else(|error| Response::Error(error.to_string()), |()| Response::Acknowledged)
}

fn recorder_statistics_response() -> Response {
    recorder_statistics_response_from(crate::recorder::try_statistics())
}

fn recorder_statistics_response_from(result: Result<crate::recorder::Statistics, crate::Error>) -> Response {
    let statistics = match result {
        Ok(statistics) => statistics,
        Err(error) => return Response::Error(error.to_string()),
    };
    Response::RecorderStatistics(protocol_recorder_statistics(statistics))
}

fn recorder_activity_response() -> Response {
    recorder_activity_response_from(crate::recorder::try_activity())
}

fn recorder_activity_response_from(result: Result<crate::recorder::Activity, crate::Error>) -> Response {
    let activity = match result {
        Ok(activity) => activity,
        Err(error) => return Response::Error(error.to_string()),
    };
    let [allocations, general_events, arc_dereferences, runtime_tasks, io, cache] = activity.class_events;
    let statistics = protocol_recorder_statistics(activity.statistics);
    Response::RecorderActivity(RecorderActivity {
        statistics,
        session_id: activity.session_id,
        class_events: EventClassCounts {
            allocations,
            general_events,
            arc_dereferences,
            runtime_tasks,
            io,
            cache,
        },
        threads: activity
            .threads
            .into_iter()
            .map(|thread| ThreadRecorderStatistics {
                thread_id: thread.thread_id.get(),
                name: thread.name,
                total_events: thread.total_events,
                retained_events: thread.retained_events,
                lost_events: thread.lost_events,
                event_capacity: thread.event_capacity,
                retired: thread.retired,
            })
            .collect(),
    })
}

fn protocol_recorder_statistics(statistics: crate::recorder::Statistics) -> RecorderStatistics {
    RecorderStatistics {
        thread_count: statistics.thread_count,
        total_events: statistics.total_events,
        retained_events: statistics.retained_events,
        lost_events: statistics.lost_events,
        event_capacity_per_thread: statistics.event_capacity_per_thread,
        allocated_bytes: statistics.allocated_bytes,
        recording: protocol_recording_configuration(
            statistics.recording.allocations,
            statistics.recording.general_events,
            statistics.recording.arc_dereferences,
            statistics.recording.runtime_tasks,
            statistics.recording.io,
            statistics.recording.cache,
            // #[gamma::skip(expr.decrement, reason = "recorder statistics derive capacity from EventBufferCapacity, whose maximum 1048576 fits every supported usize; the fallback is unreachable")]
            usize::try_from(statistics.event_capacity_per_thread).unwrap_or(usize::MAX),
        ),
    }
}

struct SnapshotRequestGuard;

impl SnapshotRequestGuard {
    fn acquire() -> Result<Self, ()> {
        SNAPSHOT_IN_PROGRESS
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_previous| Self)
            .map_err(|_active| ())
    }
}

impl Drop for SnapshotRequestGuard {
    fn drop(&mut self) {
        SNAPSHOT_IN_PROGRESS.store(false, Ordering::Release);
    }
}

fn protocol_recording_configuration(
    allocations: crate::recorder::Policy,
    general_events: crate::recorder::Policy,
    arc_dereferences: crate::recorder::Policy,
    runtime_tasks: crate::recorder::Policy,
    io: crate::recorder::Policy,
    cache: crate::recorder::Policy,
    event_capacity_per_thread: usize,
) -> RecordingConfiguration {
    RecordingConfiguration {
        allocations: protocol_recording_policy(allocations),
        general_events: protocol_recording_policy(general_events),
        arc_dereferences: protocol_recording_policy(arc_dereferences),
        runtime_tasks: protocol_recording_policy(runtime_tasks),
        io: protocol_recording_policy(io),
        cache: protocol_recording_policy(cache),
        event_capacity_per_thread: u32::try_from(event_capacity_per_thread).unwrap_or(u32::MAX),
    }
}

fn protocol_recording_policy(policy: crate::recorder::Policy) -> seismograph_protocol::message::RecordingPolicy {
    seismograph_protocol::message::RecordingPolicy {
        enabled: policy.enabled,
        capture_backtraces: policy.capture_backtraces,
        sampling_one_in: u32::try_from(policy.event_sampling.get()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "EventSampling bounds the denominator to 1048576, so conversion to u32 always succeeds and never uses this fallback")]
            u32::MAX,
        ),
    }
}

fn recorder_policy(policy: seismograph_protocol::message::RecordingPolicy) -> crate::recorder::Policy {
    crate::recorder::Policy {
        enabled: policy.enabled,
        capture_backtraces: policy.capture_backtraces,
        event_sampling: crate::recorder::EventSampling::one_in(
            usize::try_from(policy.sampling_one_in).expect("Seismograph requires a target whose usize can represent u32"),
        )
        .expect("the monitor protocol decoder validates event sampling"),
    }
}

fn snapshot_response(snapshot: Result<crate::snapshot::Snapshot, crate::Error>) -> Response {
    match snapshot {
        Ok(snapshot) => Response::Snapshot(snapshot.into_bytes()),
        Err(error) => Response::Error(error.to_string()),
    }
}

struct DeadlineReader<'a> {
    io: MonitorIo,
    stream: &'a mut Connection,
    deadline: Instant,
}

impl io::Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(self.io.instant());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "monitor frame read timed out"));
        }
        self.stream.set_read_timeout(
            // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            Some(remaining),
        )?;
        io::Read::read(self.stream, buf)
    }
}

fn read_request_with_timeout(
    io: &MonitorIo,
    stream: &mut Connection,
    stop: &AtomicBool,
    timeout: Duration,
    timeout_kind: ReadTimeout,
) -> Result<(u64, Request), ClientError> {
    let deadline = io
        .instant()
        .checked_add(timeout)
        .ok_or_else(|| ClientError::Io(io::Error::new(io::ErrorKind::InvalidInput, "monitor read timeout is too large")))?;
    let mut reader = DeadlineReader {
        io: io.clone(),
        stream,
        deadline,
    };
    seismograph_protocol::read_request(&mut reader).map_err(|error| classify_read_error(error, stop.load(Ordering::Acquire), timeout_kind))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReadTimeout {
    Handshake,
    Idle,
}

fn classify_read_error(error: seismograph_protocol::Error, stopped: bool, timeout: ReadTimeout) -> ClientError {
    let seismograph_protocol::Error::Io(io_error) = error else {
        return ClientError::Protocol(error);
    };
    let kind = io_error.kind();
    if matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) {
        if stopped {
            ClientError::Stopped
        } else {
            match timeout {
                ReadTimeout::Handshake => ClientError::HandshakeTimedOut,
                ReadTimeout::Idle => ClientError::IdleTimedOut,
            }
        }
    } else if matches!(
        kind,
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::NotConnected
    ) {
        ClientError::Disconnected
    } else if stopped {
        ClientError::Stopped
    } else {
        ClientError::Protocol(seismograph_protocol::Error::Io(io_error))
    }
}

#[derive(Debug)]
enum ClientError {
    Io(io::Error),
    Protocol(seismograph_protocol::Error),
    HandshakeRequired,
    HandshakeTimedOut,
    IdleTimedOut,
    Disconnected,
    Stopped,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Protocol(error) => write!(f, "{error}"),
            Self::HandshakeRequired => f.write_str("monitor handshake is required"),
            Self::HandshakeTimedOut => f.write_str("monitor handshake timed out"),
            Self::IdleTimedOut => f.write_str("monitor client idle timeout expired"),
            Self::Disconnected => f.write_str("monitor client disconnected"),
            Self::Stopped => f.write_str("monitor stopped"),
        }
    }
}

/// Monitor startup failure.
#[derive(Debug)]
pub(crate) enum StartupFailure {
    /// Application or instance name is empty.
    InvalidIdentity,
    /// Native local listener could not be bound.
    Bind(io::Error),
    /// Listener socket options could not be configured.
    ConfigureListener(io::Error),
    /// Protocol discovery operation failed.
    Protocol(seismograph_protocol::Error),
    /// Both the runtime registry and its temporary fallback failed.
    #[cfg(unix)]
    Fallback { runtime: Box<Self>, temporary: Box<Self> },
    /// Listener thread could not be created.
    Spawn(io::Error),
}

#[cfg(unix)]
impl StartupFailure {
    fn registry_write_denied(&self) -> bool {
        let source = match self {
            Self::Bind(source) => source,
            Self::Protocol(seismograph_protocol::Error::Registry { source, .. }) => {
                // If descriptor cleanup also failed, its source is the original publication error.
                let failure = source.get_ref().and_then(|details| details.source());
                match failure.and_then(|error| error.downcast_ref::<seismograph_protocol::Error>()) {
                    Some(seismograph_protocol::Error::Registry { source: write, .. }) => write,
                    _ => source,
                }
            }
            _ => return false,
        };
        // An owner or identity mismatch also reports PermissionDenied, but is not an OS write failure.
        source.raw_os_error().is_some() && matches!(source.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem)
    }

    fn with_fallback_failure(self, temporary: Self) -> Self {
        Self::Fallback {
            runtime: Box::new(self),
            temporary: Box::new(temporary),
        }
    }
}

impl fmt::Display for StartupFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentity => f.write_str("monitor application and instance names must not be empty"),
            Self::Bind(error) => write!(f, "failed to bind Seismograph local monitor: {error}"),
            Self::ConfigureListener(error) => write!(f, "failed to configure Seismograph monitor listener: {error}"),
            Self::Protocol(error) => write!(f, "Seismograph monitor protocol failed: {error}"),
            #[cfg(unix)]
            Self::Fallback { runtime, temporary } => {
                write!(f, "XDG monitor registry failed: {runtime}; temporary registry failed: {temporary}")
            }
            Self::Spawn(error) => write!(f, "failed to start Seismograph monitor thread: {error}"),
        }
    }
}

impl std::error::Error for StartupFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bind(error) | Self::ConfigureListener(error) | Self::Spawn(error) => Some(error),
            Self::Protocol(error) => Some(error),
            #[cfg(unix)]
            Self::Fallback { temporary, .. } => Some(temporary.as_ref()),
            Self::InvalidIdentity => None,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod io_tests;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    fn monitor_drop_joins_its_listener_once_before_removing_the_descriptor() {
        thread_local! {
            static JOINS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        let (io, control) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let instance_id = InstanceId::from_bytes([29; 16]);
        let owner = directory.owner().clone();
        let descriptor = MonitorDescriptor {
            name: "drop-without-thread".into(),
            instance: None,
            process_id: io.process_id(),
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, io.process_id(), instance_id),
            owner,
        };
        let descriptor_path = io.publish_descriptor(&directory, &descriptor).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        JOINS.set(0);
        drop(Monitor {
            descriptor,
            descriptor_path,
            io,
            stop: Arc::clone(&stop),
            active_clients: Arc::new(ActiveClients::new()),
            last_error: Arc::new(Mutex::new(None)),
            thread: Some(ListenerThread::Injected(|| {
                JOINS.set(JOINS.get() + 1);
                Ok(())
            })),
            _directory: directory,
            _fixture: None,
        });
        assert_eq!(JOINS.get(), 1);
        assert!(stop.load(Ordering::Acquire));
        assert!(
            control
                .operations()
                .contains(&seismograph_protocol::io::IoOperation::RemoveDescriptor)
        );
    }

    #[test]
    fn listener_join_policy_consumes_each_owner_once_and_reports_only_an_actual_join_failure_without_threads() {
        for failed in [false, true] {
            let events = std::cell::RefCell::new(Vec::new());
            finish_listener_thread(
                Some(17),
                |owner| {
                    assert_eq!(owner, 17);
                    events.borrow_mut().push("join");
                    if failed { Err(Box::new("listener panic")) } else { Ok(()) }
                },
                || events.borrow_mut().push("report"),
            );
            assert_eq!(*events.borrow(), if failed { vec!["join", "report"] } else { vec!["join"] });
        }
        finish_listener_thread(
            None::<()>,
            |()| panic!("no owner may be joined"),
            || panic!("no missing owner may be reported"),
        );
    }

    #[test]
    fn public_monitor_start_preserves_directory_failure_before_any_listener_or_thread_is_created() {
        let (io, control) = MonitorIo::new_mocked();
        control.fail_next(
            seismograph_protocol::io::IoOperation::CreateDirectory,
            std::io::Error::from_raw_os_error(5),
        );
        let error = Monitor::builder().name("deterministic").io(io).start().unwrap_err();
        let mut source: &(dyn std::error::Error + 'static) = &error;
        loop {
            if let Some(error) = source.downcast_ref::<std::io::Error>() {
                assert_eq!(error.raw_os_error(), Some(5));
                break;
            }
            source = source.source().expect("public startup error must preserve the injected I/O source");
        }
        assert!(!control.operations().contains(&seismograph_protocol::io::IoOperation::Bind));
    }

    use std::io::{Read as _, Write as _};

    use super::*;

    #[cfg_attr(coverage_nightly, coverage(off))] // Test assertion adapter; callers exercise only the expected protocol variant.
    fn recorder_activity(response: Response) -> RecorderActivity {
        let Response::RecorderActivity(activity) = response else {
            panic!("authenticated activity request must return live counters");
        };
        activity
    }

    #[cfg_attr(coverage_nightly, coverage(off))] // Test assertion adapter; callers exercise only the expected protocol variant.
    fn recorder_statistics(response: &Response) -> seismograph_protocol::message::RecorderStatistics {
        let Response::RecorderStatistics(statistics) = response else {
            panic!("expected recorder statistics");
        };
        *statistics
    }

    #[cfg_attr(coverage_nightly, coverage(off))] // Test assertion adapter; callers exercise only the expected protocol variant.
    fn snapshot_bytes(response: Response) -> Vec<u8> {
        let Response::Snapshot(bytes) = response else {
            panic!("stop must return a snapshot");
        };
        bytes
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn connected_activity_reports_live_threads_without_snapshot_capture() {
        use crate::recorder::event::{EventClass, EventKind, ObjectId, Record};
        use crate::recorder::{Configuration, EventBufferCapacity, Policy};

        let _test = crate::recorder::TEST_LOCK.lock().unwrap();
        crate::recorder::configure(
            Configuration::new()
                .general_events(Policy::enabled())
                .cache(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(64)),
        );
        crate::recorder::clear_buffers().unwrap();
        crate::record(EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        crate::record(EventClass::Cache, || Some(Record::object(EventKind::CacheHit, ObjectId::new(1))));
        let thread_id = crate::recorder::thread_id().get();
        let before = crate::recorder::try_activity().unwrap();
        let _snapshot = SnapshotRequestGuard::acquire().unwrap();
        let (mut client, server) = connected_pair();
        let descriptor = test_descriptor();

        let worker = thread::spawn(move || handle_client(&MonitorIo::new_mocked().0, server, &descriptor, &AtomicBool::new(false)));
        seismograph_protocol::write_request(&mut client, 1, &Request::Hello).unwrap();
        assert!(matches!(
            seismograph_protocol::read_response(&mut client).unwrap(),
            (1, Response::Hello { .. })
        ));
        seismograph_protocol::write_request(&mut client, 2, &Request::ReadRecorderActivity).unwrap();
        let (request_id, response) = seismograph_protocol::read_response(&mut client).unwrap();
        let activity = recorder_activity(response);
        assert_eq!(
            (
                request_id,
                activity.session_id,
                activity.statistics.total_events,
                activity.statistics.recording.cache.enabled,
                activity.class_events,
                activity.threads,
            ),
            (
                2,
                before.session_id,
                2,
                true,
                EventClassCounts {
                    general_events: 1,
                    cache: 1,
                    ..Default::default()
                },
                vec![ThreadRecorderStatistics {
                    thread_id,
                    name: before.threads[0].name.clone(),
                    total_events: 2,
                    retained_events: 2,
                    lost_events: 0,
                    event_capacity: 64,
                    retired: false,
                }],
            )
        );
        let after = crate::recorder::try_activity().unwrap();
        assert_eq!((after.statistics, after.threads), (before.statistics, before.threads));
        client.close().unwrap();
        worker.join().unwrap().unwrap();
        crate::recorder::configure(Configuration::default());
        crate::recorder::clear_buffers().unwrap();
    }

    #[test]
    fn stopped_runtime_recording_retains_session_policies_and_events() {
        use crate::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
        use crate::recorder::runtime::{RuntimeEvent, RuntimeId};

        let _test = crate::recorder::TEST_LOCK.lock().unwrap();
        let mut default_configuration = RecordingConfiguration::default();
        if cfg!(miri) {
            default_configuration.event_capacity_per_thread = 64;
        }
        let configuration = RecordingConfiguration {
            runtime_tasks: seismograph_protocol::message::RecordingPolicy {
                enabled: true,
                ..Default::default()
            },
            ..default_configuration
        };
        assert_eq!(connected_response(&Request::SetRecording(configuration)), Response::Acknowledged);
        crate::record(EventClass::RuntimeTask, || {
            Some(Record::runtime(
                EventTimestamp::now(),
                EventKind::TaskPollStarted,
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(1),
                BacktraceCapture::Never,
            ))
        });
        assert_eq!(
            connected_response(&Request::SetRecording(default_configuration)),
            Response::Acknowledged
        );
        let statistics = recorder_statistics(&connected_response(&Request::ReadRecorderStatistics));
        let snapshot = crate::snapshot(crate::snapshot::SnapshotOptions::default()).unwrap();
        let decoded = crate::snapshot::decode(snapshot.as_bytes()).unwrap();
        assert_eq!(
            (
                statistics.recording,
                statistics.retained_events,
                decoded.events.recording.runtime_tasks.enabled,
                decoded.events.events.len(),
                crate::recorder::configuration().policies.runtime_tasks.enabled,
            ),
            (configuration, 1, true, 1, false)
        );
        crate::recorder::configure(crate::recorder::Configuration::default());
        crate::recorder::clear_buffers().unwrap();
    }

    #[test]
    fn concurrent_snapshot_is_rejected_until_the_current_request_finishes() {
        let _test = crate::recorder::TEST_LOCK.lock().unwrap();
        let active = connected_response_with_guard(&Request::CaptureSnapshot(SnapshotOptions::default()));
        assert!(matches!(active.response, Response::Snapshot(_)));
        let rejected = [
            connected_response(&Request::CaptureSnapshot(SnapshotOptions::default())),
            connected_response(&Request::CaptureSnapshotAndStop),
            connected_response(&Request::ClearEventBuffers),
        ];
        drop(active);
        let resumed = connected_response(&Request::CaptureSnapshot(SnapshotOptions::default()));
        assert_eq!(
            (rejected, matches!(resumed, Response::Snapshot(_))),
            (
                [
                    Response::Error("a seismograph snapshot is already in progress".into()),
                    Response::Error("a seismograph snapshot is already in progress".into()),
                    Response::Error("a seismograph snapshot is already in progress".into()),
                ],
                true,
            )
        );
    }

    #[test]
    fn recorder_statistics_failures_are_returned_to_the_client() {
        let response = recorder_statistics_response_from(Err(crate::Error::new("statistics unavailable")));

        assert_eq!(response, Response::Error("statistics unavailable".into()));
    }

    #[test]
    fn recorder_activity_failures_are_returned_to_the_client() {
        let response = recorder_activity_response_from(Err(crate::Error::new("activity unavailable")));

        assert_eq!(response, Response::Error("activity unavailable".into()));
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn expired_frame_deadline_does_not_consume_a_buffered_request() {
        let (io, _control, mut client, mut server) = controlled_connected_pair();
        seismograph_protocol::write_request(&mut client, 1, &Request::ReadRecorderStatistics).unwrap();
        let error = DeadlineReader {
            io: io.clone(),
            stream: &mut server,
            deadline: io.instant(),
        }
        .read(&mut [0; 1])
        .unwrap_err();
        let request =
            read_request_with_timeout(&io, &mut server, &AtomicBool::new(false), Duration::from_secs(1), ReadTimeout::Idle).unwrap();
        assert_eq!(
            (error.kind(), request),
            (io::ErrorKind::TimedOut, (1, Request::ReadRecorderStatistics))
        );
    }

    #[test]
    fn unclassified_io_failure_preserves_the_protocol_error() {
        let error = classify_read_error(
            seismograph_protocol::Error::Io(io::Error::new(io::ErrorKind::PermissionDenied, "socket denied")),
            false,
            ReadTimeout::Idle,
        );
        assert!(matches!(
            error,
            ClientError::Protocol(seismograph_protocol::Error::Io(error))
                if error.kind() == io::ErrorKind::PermissionDenied && error.to_string() == "socket denied"
        ));
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn client_spawn_failure_releases_registration_and_reports_error() {
        let clients = Arc::new(ActiveClients::new());
        let (mut peer, stream) = connected_pair();
        let registration = clients.register(&stream).unwrap().unwrap();
        let last_error = Arc::new(Mutex::new(None));
        spawn_client_thread_with(
            MonitorIo::new_mocked().0,
            stream,
            test_descriptor(),
            Arc::new(AtomicBool::new(false)),
            registration,
            &last_error,
            |_operation| Err(io::Error::other("worker unavailable")),
        );
        assert_eq!(
            (
                last_error.lock().unwrap().clone(),
                clients.state.lock().unwrap().streams.len(),
                connection_is_closed(&mut peer)
            ),
            (Some("worker unavailable".into()), 0, true)
        );
    }

    fn connected_pair() -> (Connection, Connection) {
        let (_, _, client, server) = controlled_connected_pair();
        (client, server)
    }

    fn controlled_connected_pair() -> (MonitorIo, seismograph_protocol::io::MonitorIoControl, Connection, Connection) {
        let (io, control) = MonitorIo::new_mocked();
        let (client, server) = control.connected_pair();
        (io, control, client, server)
    }

    fn advance_after_wait(control: &seismograph_protocol::io::MonitorIoControl, duration: Duration, is_finished: impl Fn() -> bool) {
        // Wait until the mocked transport records its single expected timeout wait,
        // then advance the mocked clock exactly once so regressions that lengthen
        // deadlines cannot silently pass.
        while !control.operations().contains(&seismograph_protocol::io::IoOperation::Wait) {
            if is_finished() {
                // The worker can finish immediately after recording the operation.
                if control.operations().contains(&seismograph_protocol::io::IoOperation::Wait) {
                    break;
                }
                panic!("worker exited before recording expected wait");
            }
            thread::yield_now();
        }
        control.advance_time(duration);
    }

    #[cfg_attr(miri, ignore = "requires native local IPC")]
    #[test]
    fn connected_connection_reports_the_seismograph_crate_version_before_capture() {
        let descriptor = test_descriptor();
        let (mut client, server) = connected_pair();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let worker_descriptor = descriptor.clone();
        let worker = thread::spawn(move || handle_client(&MonitorIo::new_mocked().0, server, &worker_descriptor, &AtomicBool::new(false)));
        seismograph_protocol::write_request(&mut client, 1, &Request::Hello).unwrap();
        assert!(matches!(
            seismograph_protocol::read_response(&mut client).unwrap(),
            (1, Response::Hello { instance_id, .. }) if instance_id == descriptor.instance_id
        ));
        seismograph_protocol::write_request(&mut client, 2, &Request::ReadServerVersion).unwrap();
        assert_eq!(
            seismograph_protocol::read_response(&mut client).unwrap(),
            (2, Response::ServerVersion(env!("CARGO_PKG_VERSION").into()))
        );
        client.close().unwrap();
        worker.join().unwrap().unwrap();
    }

    fn test_descriptor() -> MonitorDescriptor {
        MonitorDescriptor {
            name: "test".into(),
            instance: None,
            process_id: 1,
            instance_id: InstanceId::from_bytes([1; 16]),

            owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

            endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                &std::env::temp_dir(),
                &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                1,
                InstanceId::from_bytes([1; 16]),
            ),
        }
    }

    fn connection_is_closed(stream: &mut Connection) -> bool {
        stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut byte = [0];
        match stream.read(&mut byte) {
            Ok(count) => count == 0,
            Err(error) => matches!(
                classify_read_error(seismograph_protocol::Error::Io(error), false, ReadTimeout::Idle),
                ClientError::Disconnected
            ),
        }
    }

    #[cfg_attr(coverage_nightly, coverage(off))] // OS scheduling makes the number of polling iterations nondeterministic.
    fn wait_for_active_clients(monitor: &Monitor, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let active_count = monitor
                .active_clients
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .streams
                .len();
            if active_count == expected {
                break;
            }
            assert!(Instant::now() < deadline, "listener did not accept the expected clients");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn connection_check_does_not_mistake_pending_data_or_would_block_for_disconnect() {
        let (_io, control, mut client, mut server) = controlled_connected_pair();
        server.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
        control.fail_next(
            seismograph_protocol::io::IoOperation::Read,
            io::Error::from(io::ErrorKind::WouldBlock),
        );
        let idle_is_closed = connection_is_closed(&mut server);
        client.write_all(&[1]).unwrap();

        let readable_is_closed = connection_is_closed(&mut server);
        assert_eq!((idle_is_closed, readable_is_closed), (false, false));
    }

    fn cache_recording_configuration(
        stream: &mut Connection,
        policy: seismograph_protocol::message::RecordingPolicy,
    ) -> (crate::recorder::Configuration, crate::recorder::Configuration) {
        let current = crate::recorder::configuration();
        let previous = current.cache(crate::recorder::Policy::default());
        crate::recorder::configure(previous);
        seismograph_protocol::write_request(stream, 2, &Request::SetCacheRecording(policy)).unwrap();
        assert_eq!(seismograph_protocol::read_response(stream).unwrap(), (2, Response::Acknowledged));
        (crate::recorder::configuration(), previous)
    }

    #[test]
    #[cfg_attr(miri, ignore = "uses native monitor IPC; recorder unit tests cover configuration under Miri")]
    #[expect(
        clippy::useless_let_if_seq,
        reason = "default initialization keeps impossible response-shape branches out of line coverage"
    )]
    fn monitor_configures_recording_and_returns_snapshot() {
        let test_lock = crate::recorder::TEST_LOCK.lock().unwrap();
        let (io, control) = MonitorIo::new_mocked();
        let monitor = Monitor::builder()
            .io(io.clone())
            .name("monitor-test")
            .instance("one")
            .start()
            .unwrap();
        let descriptor = monitor.descriptor().clone();
        assert!(control.file_bytes(&monitor.descriptor_path).is_some());

        let mut stream = Connection::connect(&io, &descriptor, Duration::from_secs(2)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        seismograph_protocol::write_request(&mut stream, 1, &Request::Hello).unwrap();
        let response = seismograph_protocol::read_response(&mut stream)
            .unwrap_or_else(|error| panic!("{error}; server error: {:?}", monitor.last_error()));
        assert!(matches!(response, (1, Response::Hello { .. })));

        let cache_policy = seismograph_protocol::message::RecordingPolicy {
            enabled: true,
            sampling_one_in: 4,
            ..Default::default()
        };
        let (actual_cache_configuration, previous_configuration) = cache_recording_configuration(&mut stream, cache_policy);
        let expected_cache_configuration = previous_configuration
            .cache(crate::recorder::Policy::enabled().event_sampling(crate::recorder::EventSampling::one_in(4).unwrap()));

        seismograph_protocol::write_request(
            &mut stream,
            3,
            &Request::SetRecording(RecordingConfiguration {
                arc_dereferences: seismograph_protocol::message::RecordingPolicy {
                    enabled: true,
                    ..Default::default()
                },
                cache: cache_policy,
                event_capacity_per_thread: 64,
                ..Default::default()
            }),
        )
        .unwrap();
        let response = seismograph_protocol::read_response(&mut stream)
            .unwrap_or_else(|error| panic!("{error}; server error: {:?}", monitor.last_error()));
        assert_eq!(response, (3, Response::Acknowledged));

        seismograph_protocol::write_request(&mut stream, 4, &Request::ReadCacheRecording).unwrap();
        assert_eq!(
            seismograph_protocol::read_response(&mut stream).unwrap(),
            (4, Response::CacheRecording(cache_policy))
        );
        crate::record(crate::recorder::event::EventClass::ArcDereference, || {
            Some(crate::recorder::event::Record::object(
                crate::recorder::event::EventKind::ArcDeref,
                crate::recorder::event::ObjectId::new(42),
            ))
        });

        seismograph_protocol::write_request(&mut stream, 5, &Request::ReadRecorderStatistics).unwrap();
        let (request_id, response) = seismograph_protocol::read_response(&mut stream).unwrap();
        assert_eq!(request_id, 5);
        let before = recorder_statistics(&response);

        seismograph_protocol::write_request(
            &mut stream,
            6,
            &Request::CaptureSnapshot(SnapshotOptions {
                event_buffers: EventBufferDisposition::Release,
            }),
        )
        .unwrap();
        let (request_id, response) = seismograph_protocol::read_response(&mut stream).unwrap();
        assert_eq!(request_id, 6);
        assert!(matches!(response, Response::Snapshot(_)));
        let mut bytes = Vec::new();
        if let Response::Snapshot(snapshot) = response {
            bytes = snapshot;
        }
        let decoded = crate::snapshot::decode(&bytes).unwrap();

        seismograph_protocol::write_request(&mut stream, 7, &Request::ReadRecorderStatistics).unwrap();
        let response = seismograph_protocol::read_response(&mut stream).unwrap();
        assert!(matches!(response, (7, Response::RecorderStatistics(_))));
        let mut after = RecorderStatistics::default();
        if let (7, Response::RecorderStatistics(statistics)) = response {
            after = statistics;
        }
        assert_eq!(
            (
                decoded
                    .events
                    .events
                    .iter()
                    .any(|event| event.object_id().is_some_and(|object_id| object_id.get() == 42)),
                after.retained_events,
                after.allocated_bytes < before.allocated_bytes,
            ),
            (true, 0, true)
        );

        crate::recorder(crate::recorder::Configuration::default());
        let path = monitor.descriptor_path.clone();
        drop(monitor);
        assert!(control.file_bytes(&path).is_none());
        drop(test_lock);
        assert_eq!(actual_cache_configuration, expected_cache_configuration);
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn builder_identity_debug_and_last_error_are_exposed() {
        const BUILDER: Builder = Monitor::builder();
        let default = Builder::default();
        let new = Builder::new();
        assert_eq!((&BUILDER.name, &BUILDER.instance), (&default.name, &default.instance));
        assert_eq!((&new.name, &new.instance), (&default.name, &default.instance));
        assert_eq!((new.io.is_none(), default.io.is_none()), (true, true));

        for builder in [
            Monitor::builder().io(MonitorIo::new_mocked().0).name(""),
            Monitor::builder().io(MonitorIo::new_mocked().0).name("valid").instance(""),
        ] {
            let error: crate::Error = builder.start().unwrap_err();
            assert_eq!(error.to_string(), "monitor application and instance names must not be empty");
            assert!(std::error::Error::source(&error).is_none());
        }
        assert_eq!(default_application_name(&MonitorIo::new_mocked().0).unwrap(), "worker");

        let io = MonitorIo::new_mocked().0;
        let monitor = Monitor::builder().io(io.clone()).name("monitor-debug").start().unwrap();
        assert_eq!(monitor.last_error(), None);
        let debug = format!("{monitor:?}");
        assert!(debug.contains("Monitor"));
        assert!(debug.contains("descriptor_path"));

        let mut stream = Connection::connect(&io, monitor.descriptor(), Duration::from_secs(2)).unwrap();
        seismograph_protocol::write_request(&mut stream, 1, &Request::ReadRecorderStatistics).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(error) = monitor.last_error() {
                assert_eq!(error, "monitor handshake is required");
                break;
            }
            assert!(Instant::now() < deadline, "listener did not publish its client error");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn handshakes_require_no_authentication_secret() {
        use crate::recorder::{Configuration, EventBufferCapacity, EventSampling, Policy};

        let _test = crate::recorder::TEST_LOCK.lock().unwrap();
        let descriptor = test_descriptor();

        let (mut client, server) = connected_pair();
        seismograph_protocol::write_request(&mut client, 1, &Request::ReadRecorderStatistics).unwrap();
        assert!(matches!(
            handle_client(&MonitorIo::new_mocked().0, server, &descriptor, &AtomicBool::new(false)),
            Err(ClientError::HandshakeRequired)
        ));

        let (mut client, server) = connected_pair();
        seismograph_protocol::write_request(&mut client, 2, &Request::Hello).unwrap();
        let previous = crate::recorder::configuration();
        crate::recorder::configure(
            Configuration::default()
                .io(Policy::enabled()
                    .capture_backtraces(true)
                    .event_sampling(EventSampling::one_in(7).unwrap()))
                .event_capacity_per_thread(EventBufferCapacity::new(128)),
        );
        let result = handle_client(&MonitorIo::new_mocked().0, server, &descriptor, &AtomicBool::new(true));
        crate::recorder::configure(previous);
        result.unwrap();
        assert_eq!(
            seismograph_protocol::read_response(&mut client).unwrap(),
            (
                2,
                Response::Hello {
                    instance_id: descriptor.instance_id,
                    recording: RecordingConfiguration {
                        io: seismograph_protocol::message::RecordingPolicy {
                            enabled: true,
                            capture_backtraces: true,
                            sampling_one_in: 7,
                        },
                        event_capacity_per_thread: 128,
                        ..Default::default()
                    },
                }
            )
        );
    }

    #[test]
    fn a_failed_hello_response_write_preserves_the_protocol_error() {
        use seismograph_protocol::io::IoOperation;

        let (io, control) = MonitorIo::new_mocked();
        let owner = io.current_owner().unwrap();
        let process_id = io.process_id();
        let instance_id = io.instance_id().unwrap();
        let descriptor = MonitorDescriptor {
            name: "test".into(),
            instance: None,
            process_id,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(Path::new("mock-registry"), &owner, process_id, instance_id),
            owner,
        };
        let (mut client, server) = control.connected_pair();
        seismograph_protocol::write_request(&mut client, 1, &Request::Hello).unwrap();
        control.fail_next(
            IoOperation::Write,
            io::Error::new(io::ErrorKind::PermissionDenied, "scripted hello write failure"),
        );

        let result = handle_client(&io, server, &descriptor, &AtomicBool::new(true));

        assert!(matches!(
            result,
            Err(ClientError::Protocol(seismograph_protocol::Error::Io(error)))
                if error.kind() == io::ErrorKind::PermissionDenied && error.to_string() == "scripted hello write failure"
        ));
    }

    #[test]
    fn connected_requests_handle_repeat_hello_and_all_snapshot_modes() {
        let _test = crate::recorder::TEST_LOCK.lock().unwrap();
        assert_eq!(
            connected_response(&Request::Hello),
            Response::Error("handshake already completed".into())
        );

        for event_buffers in [
            EventBufferDisposition::Retain,
            EventBufferDisposition::Clear,
            EventBufferDisposition::Release,
        ] {
            assert!(matches!(
                connected_response(&Request::CaptureSnapshot(SnapshotOptions { event_buffers })),
                Response::Snapshot(_)
            ));
        }

        let snapshot = crate::snapshot(crate::snapshot::SnapshotOptions::default()).unwrap();
        let address = snapshot.as_bytes().as_ptr();
        assert!(matches!(
            snapshot_response(Ok(snapshot)),
            Response::Snapshot(bytes) if std::ptr::eq(bytes.as_ptr(), address)
        ));
    }

    #[cfg_attr(
        miri,
        ignore = "native tests cover the local IPC handshake path; Miri retains the socket-free lifecycle tests"
    )]
    #[test]
    fn lifecycle_commands_require_a_completed_handshake() {
        for request in [
            Request::CaptureSnapshotAndStop,
            Request::ClearEventBuffers,
            Request::ReadRecorderActivity,
        ] {
            let (mut client, server) = connected_pair();
            seismograph_protocol::write_request(&mut client, 1, &request).unwrap();
            let descriptor = test_descriptor();
            assert!(matches!(
                handle_client(&MonitorIo::new_mocked().0, server, &descriptor, &AtomicBool::new(false)),
                Err(ClientError::HandshakeRequired)
            ));
        }
    }

    #[test]
    fn lifecycle_commands_preserve_capture_and_do_not_restart_recording() {
        use crate::recorder::event::{EventKind, ObjectId, Record};
        use crate::recorder::{Configuration, EventBufferCapacity, Policy};
        let _test = crate::recorder::TEST_LOCK.lock().unwrap();
        let configuration = Configuration::new()
            .general_events(Policy::enabled())
            .cache(Policy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(64));
        crate::recorder::configure(configuration);
        crate::record(crate::recorder::event::EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
        });
        assert_eq!(connected_response(&Request::ClearEventBuffers), Response::Acknowledged);
        assert_eq!(crate::recorder::configuration(), configuration);
        crate::record(crate::recorder::event::EventClass::General, || {
            Some(Record::object(EventKind::MutexAccess, ObjectId::new(2)))
        });
        let bytes = snapshot_bytes(connected_response(&Request::CaptureSnapshotAndStop));
        let decoded = crate::snapshot::decode(&bytes).unwrap();
        assert_eq!(decoded.events.events.len(), 1);
        assert_eq!(
            crate::recorder::configuration(),
            configuration.general_events(Policy::default()).cache(Policy::default())
        );
        crate::recorder::configure(Configuration::default());
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn stopped_client_and_protocol_failures_are_reported() {
        let (io, control, mut client, mut server) = controlled_connected_pair();
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                read_request_with_timeout(
                    &io,
                    &mut server,
                    &AtomicBool::new(true),
                    Duration::from_millis(1),
                    ReadTimeout::Idle,
                )
            });
            advance_after_wait(&control, Duration::from_millis(1), || worker.is_finished());
            worker.join().unwrap()
        });
        assert!(matches!(result, Err(ClientError::Stopped)));

        client.write_all(b"not a protocol frame").unwrap();
        client.close().unwrap();
        assert!(matches!(
            read_request_with_timeout(&io, &mut server, &AtomicBool::new(false), Duration::from_secs(1), ReadTimeout::Idle),
            Err(ClientError::Protocol(_))
        ));
    }

    #[cfg_attr(miri, ignore = "requires native local IPC; native and careful suites cover response deadlines")]
    #[test]
    fn response_write_deadline_is_absolute() {
        let (io, _control, _client, mut server) = controlled_connected_pair();
        let writer = DeadlineWriter {
            io: io.clone(),
            stream: &mut server,
            deadline: io.instant(),
        };

        assert_eq!(writer.apply_remaining_timeout().unwrap_err().kind(), io::ErrorKind::TimedOut);

        let (client, mut server) = connected_pair();
        drop(client);
        assert!(matches!(
            read_request_with_timeout(
                &MonitorIo::new_mocked().0,
                &mut server,
                &AtomicBool::new(false),
                Duration::from_secs(1),
                ReadTimeout::Idle
            ),
            Err(ClientError::Disconnected)
        ));

        let (io, control, _client, mut server) = controlled_connected_pair();
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                read_request_with_timeout(
                    &io,
                    &mut server,
                    &AtomicBool::new(false),
                    Duration::from_millis(1),
                    ReadTimeout::Idle,
                )
            });
            advance_after_wait(&control, Duration::from_millis(1), || worker.is_finished());
            worker.join().unwrap()
        });
        assert!(matches!(result, Err(ClientError::IdleTimedOut)));

        let (client, mut server) = connected_pair();
        server.close().unwrap();
        drop(client);
        assert!(matches!(
            read_request_with_timeout(
                &MonitorIo::new_mocked().0,
                &mut server,
                &AtomicBool::new(true),
                Duration::from_secs(1),
                ReadTimeout::Idle
            ),
            Err(ClientError::Stopped | ClientError::Disconnected)
        ));
    }

    #[cfg_attr(miri, ignore = "requires native local IPC; native and careful suites cover response deadlines")]
    #[test]
    fn response_flush_respects_the_absolute_deadline() {
        let (io, _control, _client, mut server) = controlled_connected_pair();
        let mut writer = DeadlineWriter::new(&io, &mut server, Duration::from_secs(1));
        writer.flush().unwrap();
        writer.deadline = io.instant();

        assert_eq!(writer.flush().unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn partial_handshake_frame_timeout_closes_connection() {
        let descriptor = test_descriptor();
        let (io, control, mut client, server) = controlled_connected_pair();
        // Queue the partial frame before spawning so the worker waits for the remainder.
        client.write_all(b"SGMP").unwrap();
        let worker = thread::spawn(move || {
            handle_client_with_timeouts(
                &io,
                server,
                &descriptor,
                &AtomicBool::new(false),
                Duration::from_millis(50),
                Duration::from_secs(1),
            )
        });

        advance_after_wait(&control, Duration::from_millis(50), || worker.is_finished());
        let result = worker.join().unwrap();
        assert_eq!(
            (
                matches!(result, Err(ClientError::HandshakeTimedOut)),
                connection_is_closed(&mut client),
            ),
            (true, true)
        );
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn connected_idle_timeout_closes_connection() {
        let descriptor = test_descriptor();

        let (io, control, mut client, server) = controlled_connected_pair();
        // Queue the complete handshake before spawning so no handshake wait is recorded.
        seismograph_protocol::write_request(&mut client, 1, &Request::Hello).unwrap();
        let flushes_before_worker = control
            .operations()
            .iter()
            .filter(|operation| **operation == seismograph_protocol::io::IoOperation::Flush)
            .count();
        let worker = thread::spawn(move || {
            handle_client_with_timeouts(
                &io,
                server,
                &descriptor,
                &AtomicBool::new(false),
                Duration::from_secs(1),
                Duration::from_millis(50),
            )
        });

        // Consume the response only after it is queued, so the client cannot
        // add a wait that would be mistaken for the idle-timeout wait.
        while control
            .operations()
            .iter()
            .filter(|operation| **operation == seismograph_protocol::io::IoOperation::Flush)
            .count()
            == flushes_before_worker
        {
            if worker.is_finished() {
                // The worker can finish immediately after recording the flush.
                if control
                    .operations()
                    .iter()
                    .filter(|operation| **operation == seismograph_protocol::io::IoOperation::Flush)
                    .count()
                    > flushes_before_worker
                {
                    break;
                }
                panic!("worker exited before flushing response");
            }
            thread::yield_now();
        }
        let hello = seismograph_protocol::read_response(&mut client).unwrap();
        advance_after_wait(&control, Duration::from_millis(50), || worker.is_finished());
        let result = worker.join().unwrap();
        assert_eq!(
            (
                matches!(hello, (1, Response::Hello { .. })),
                result.is_ok(),
                connection_is_closed(&mut client),
            ),
            (true, true, true)
        );
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn blocked_client_does_not_block_another_client() {
        let io = MonitorIo::new_mocked().0;
        let monitor = Monitor::builder()
            .io(io.clone())
            .name("monitor-concurrent-clients")
            .start()
            .unwrap();
        let descriptor = monitor.descriptor().clone();
        let mut blocked = Connection::connect(&io, &descriptor, Duration::from_secs(2)).unwrap();
        blocked.write_all(b"SGMP").unwrap();
        wait_for_active_clients(&monitor, 1);

        let mut responsive = Connection::connect(&io, &descriptor, Duration::from_secs(2)).unwrap();
        responsive.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        responsive.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        seismograph_protocol::write_request(&mut responsive, 1, &Request::Hello).unwrap();

        let response_received = matches!(
            seismograph_protocol::read_response(&mut responsive),
            Ok((1, Response::Hello { .. }))
        );
        drop(monitor);
        assert_eq!((response_received, connection_is_closed(&mut blocked)), (true, true));
    }

    #[test]
    fn exhausted_client_identifiers_reject_registration() {
        let (_io, control) = MonitorIo::new_mocked();
        let (_peer, stream) = control.connected_pair();
        let clients = Arc::new(ActiveClients::new());
        clients.state.lock().unwrap().next_id = u64::MAX;

        let error = clients.register(&stream).err().unwrap();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("identifier"));
        assert!(clients.state.lock().unwrap().streams.is_empty());
    }

    #[test]
    fn rejected_client_close_failure_is_reported() {
        let (_io, control) = MonitorIo::new_mocked();
        let (_peer, stream) = control.connected_pair();
        control.fail_next(
            seismograph_protocol::io::IoOperation::Close,
            io::Error::new(io::ErrorKind::PermissionDenied, "close denied"),
        );
        let last_error = Mutex::new(None);

        close_rejected_client(&stream, &last_error);

        assert_eq!(last_error.lock().unwrap().as_deref(), Some("close denied"));
    }

    #[test]
    fn rejected_client_close_preserves_previous_error() {
        let (_io, control) = MonitorIo::new_mocked();
        let (mut peer, stream) = control.connected_pair();
        let last_error = Mutex::new(Some("previous error".to_owned()));

        close_rejected_client(&stream, &last_error);

        assert_eq!(peer.write(b"rejected").unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(last_error.lock().unwrap().as_deref(), Some("previous error"));
    }

    #[test]
    fn unrepresentable_read_timeout_is_rejected() {
        let (io, control) = MonitorIo::new_mocked();
        let (_peer, mut stream) = control.connected_pair();

        let error = read_request_with_timeout(&io, &mut stream, &AtomicBool::new(false), Duration::MAX, ReadTimeout::Idle).unwrap_err();

        assert!(matches!(
            error,
            ClientError::Io(error) if error.kind() == io::ErrorKind::InvalidInput
        ));
    }

    #[test]
    #[cfg_attr(miri, ignore = "requires native local IPC")]
    fn active_client_limit_rejects_excess_connections() {
        let clients = Arc::new(ActiveClients::new());
        let mut registrations = Vec::new();
        let mut peers = Vec::new();
        for _ in 0..MAX_CONCURRENT_CLIENTS {
            let (peer, stream) = connected_pair();
            peers.push(peer);
            registrations.push(clients.register(&stream).unwrap());
        }
        let (_peer, excess) = connected_pair();

        assert_eq!(
            (
                peers.len(),
                registrations.iter().all(Option::is_some),
                clients.register(&excess).unwrap().is_none(),
            ),
            (MAX_CONCURRENT_CLIENTS, true, true)
        );
    }

    #[test]
    fn conversion_helpers_preserve_policies_and_errors() {
        let policy = crate::recorder::Policy::enabled()
            .capture_backtraces(true)
            .event_sampling(crate::recorder::EventSampling::one_in(7).unwrap());
        let configuration = protocol_recording_configuration(policy, policy, policy, policy, policy, policy, usize::MAX);
        assert_eq!(configuration.event_capacity_per_thread, u32::MAX);
        assert_eq!(configuration.allocations.sampling_one_in, 7);
        assert_eq!(recorder_policy(configuration.allocations), policy);
        assert_eq!(
            snapshot_response(Err(crate::Error::new("capture failed"))),
            Response::Error("capture failed".into())
        );
        assert!(listener_accept_should_retry(io::ErrorKind::WouldBlock));
        assert!(!listener_accept_should_retry(io::ErrorKind::Other));

        assert!(matches!(
            classify_read_error(
                seismograph_protocol::Error::Io(io::Error::new(io::ErrorKind::TimedOut, "timeout")),
                false,
                ReadTimeout::Handshake
            ),
            ClientError::HandshakeTimedOut
        ));
        assert!(matches!(
            classify_read_error(
                seismograph_protocol::Error::Io(io::Error::new(io::ErrorKind::WouldBlock, "timeout")),
                false,
                ReadTimeout::Idle
            ),
            ClientError::IdleTimedOut
        ));
        assert!(matches!(
            classify_read_error(
                seismograph_protocol::Error::Io(io::Error::other("protocol")),
                true,
                ReadTimeout::Idle
            ),
            ClientError::Stopped
        ));
    }

    #[test]
    fn client_and_startup_errors_have_descriptive_sources() {
        let io_error = || io::Error::other("socket failed");
        let protocol_error = || seismograph_protocol::Error::InvalidMessage;
        let client_cases = [
            ClientError::Io(io_error()),
            ClientError::Protocol(protocol_error()),
            ClientError::HandshakeRequired,
            ClientError::HandshakeTimedOut,
            ClientError::IdleTimedOut,
            ClientError::Disconnected,
            ClientError::Stopped,
        ];
        let messages: Vec<_> = client_cases.iter().map(ToString::to_string).collect();
        assert_eq!(
            messages,
            [
                io_error().to_string(),
                protocol_error().to_string(),
                "monitor handshake is required".to_owned(),
                "monitor handshake timed out".to_owned(),
                "monitor client idle timeout expired".to_owned(),
                "monitor client disconnected".to_owned(),
                "monitor stopped".to_owned(),
            ]
        );

        let startup_cases = [
            StartupFailure::InvalidIdentity,
            StartupFailure::Bind(io_error()),
            StartupFailure::ConfigureListener(io_error()),
            StartupFailure::Protocol(protocol_error()),
            StartupFailure::Spawn(io_error()),
        ];
        let expected = [
            "monitor application and instance names must not be empty".to_owned(),
            "failed to bind Seismograph local monitor: socket failed".to_owned(),
            "failed to configure Seismograph monitor listener: socket failed".to_owned(),
            "Seismograph monitor protocol failed: invalid Seismograph monitor message".to_owned(),
            "failed to start Seismograph monitor thread: socket failed".to_owned(),
        ];
        let expected_sources = [
            None,
            Some("socket failed"),
            Some("socket failed"),
            Some("invalid Seismograph monitor message"),
            Some("socket failed"),
        ];
        for ((failure, expected), expected_source) in startup_cases.into_iter().zip(expected).zip(expected_sources) {
            let error = Error::monitor(failure);
            assert_eq!(error.to_string(), expected);
            assert_eq!(format!("{error:?}"), format!("Error({expected})"));
            assert_eq!(
                std::error::Error::source(&error).map(ToString::to_string).as_deref(),
                expected_source
            );
        }
    }

    #[test]
    fn builder_cleans_up_after_listener_spawn_failure() {
        let (io, control) = MonitorIo::new_mocked();
        let observed = control.clone();
        let error = Monitor::builder()
            .io(io.clone())
            .name("spawn-failure")
            .start_with(|_io, _listener, _descriptor, _stop, _client, _last_error, descriptor_path| {
                assert!(observed.file_bytes(descriptor_path).is_some());
                Err(StartupFailure::Spawn(io::Error::other("injected")))
            })
            .map_err(Error::monitor)
            .unwrap_err();
        assert_eq!(error.to_string(), "failed to start Seismograph monitor thread: injected");
        assert_eq!(
            std::error::Error::source(&error)
                .unwrap()
                .downcast_ref::<io::Error>()
                .unwrap()
                .kind(),
            io::ErrorKind::Other
        );
        assert_eq!(Directory::current(&io).unwrap().descriptors().unwrap().count(), 0);
        assert!(
            control
                .operations()
                .contains(&seismograph_protocol::io::IoOperation::RemoveDescriptor)
        );
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn connected_client_stops_after_handshake_and_propagates_bad_frames() {
        let descriptor = MonitorDescriptor {
            name: "test".into(),
            instance: None,
            process_id: 1,
            instance_id: InstanceId::from_bytes([1; 16]),

            owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

            endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                &std::env::temp_dir(),
                &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                1,
                InstanceId::from_bytes([1; 16]),
            ),
        };

        let (mut client, server) = connected_pair();
        seismograph_protocol::write_request(&mut client, 1, &Request::Hello).unwrap();
        handle_client(&MonitorIo::new_mocked().0, server, &descriptor, &AtomicBool::new(true)).unwrap();
        assert!(matches!(
            seismograph_protocol::read_response(&mut client).unwrap(),
            (1, Response::Hello { .. })
        ));

        let (mut client, server) = connected_pair();
        let server_descriptor = descriptor;
        let server_thread =
            thread::spawn(move || handle_client(&MonitorIo::new_mocked().0, server, &server_descriptor, &AtomicBool::new(false)));
        seismograph_protocol::write_request(&mut client, 2, &Request::Hello).unwrap();
        let _hello = seismograph_protocol::read_response(&mut client).unwrap();
        client.write_all(&[0; 20]).unwrap();
        assert!(matches!(server_thread.join().unwrap(), Err(ClientError::Protocol(_))));
    }
}
