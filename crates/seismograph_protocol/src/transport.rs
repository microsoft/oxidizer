// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Synchronous local byte streams with OS authorization and cancellable I/O.

use std::io::{self, Read, Write};
use std::time::Duration;

use crate::io::{IoOperation, MonitorIo};
use crate::monitor::MonitorDescriptor;
mod native;

use self::native::{Connection as NativeConnection, Listener as NativeListener};

/// Local monitor listener. Dropping it removes its own Unix socket, or closes
/// the pending Windows pipe instance.
#[derive(Debug)]
pub struct Listener {
    inner: ListenerInner,
    io: MonitorIo,
    descriptor: MonitorDescriptor,
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fixture: Option<crate::testing::Directory>,
}

#[derive(Debug)]
enum ListenerInner {
    Native(NativeListener),
    #[cfg(any(test, feature = "test-util"))]
    Mocked(crate::io::mock::Listener),
}

// The all-features configuration covers both listener backends.
#[cfg_attr(all(coverage_nightly, not(feature = "test-util")), coverage(off))]
impl Listener {
    /// Returns native Unix socket flags for native I/O unit tests.
    #[cfg(all(test, unix))]
    pub(crate) fn socket_status_flags(&self) -> io::Result<libc::c_int> {
        match &self.inner {
            ListenerInner::Native(inner) => inner.socket_status_flags(),
            #[cfg(test)]
            ListenerInner::Mocked(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "mock listeners do not expose native socket flags",
            )),
        }
    }

    /// Binds a new endpoint owned by the current user.
    ///
    /// # Errors
    ///
    /// Fails for an unsupported endpoint, invalid owner, occupied name, or
    /// native listener/access-control failure.
    pub fn bind(io: &MonitorIo, descriptor: &MonitorDescriptor) -> io::Result<Self> {
        if descriptor.owner != io.current_owner()? || !descriptor.endpoint_matches_identity() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "monitor endpoint owner or identity does not match",
            ));
        }
        io.checkpoint(IoOperation::Bind)?;
        let inner = select_listener(io, descriptor)?;
        Ok(Self {
            inner,
            io: io.clone(),
            descriptor: descriptor.clone(),
            #[cfg(any(test, feature = "test-util"))]
            fixture: None,
        })
    }

    /// Returns the descriptor for this listener.
    #[must_use]
    pub const fn descriptor(&self) -> &MonitorDescriptor {
        &self.descriptor
    }

    // #[gamma::skip(parameter.default_shadow, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Controls whether accepting waits for a client.
    ///
    /// # Errors
    ///
    /// Returns an error if the native listener cannot be configured.
    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.io.checkpoint(IoOperation::ConfigureListener)?;
        match &self.inner {
            ListenerInner::Native(inner) => inner.set_nonblocking(nonblocking),
            #[cfg(any(test, feature = "test-util"))]
            ListenerInner::Mocked(inner) => inner.set_nonblocking(nonblocking),
        }
    }

    /// Accepts an OS-authorized connection.
    ///
    /// # Errors
    ///
    /// Returns `WouldBlock` for an idle nonblocking listener, `PermissionDenied`
    /// for an unauthorized Unix peer, or the native I/O error.
    pub fn accept(&self) -> io::Result<Connection> {
        self.io.checkpoint(IoOperation::Accept)?;
        let inner = match &self.inner {
            ListenerInner::Native(inner) => ConnectionInner::Native(inner.accept()?),
            #[cfg(any(test, feature = "test-util"))]
            ListenerInner::Mocked(inner) => ConnectionInner::Mocked(inner.accept()?),
        };
        Ok(Connection {
            inner,
            io: self.io.clone(),
            #[cfg(any(test, feature = "test-util"))]
            observations: std::sync::Arc::default(),
        })
    }
}

/// An OS-authorized local byte stream. Clones share the underlying connection;
/// [`close`](Self::close) cancels pending I/O on all clones.
#[derive(Debug)]
pub struct Connection {
    inner: ConnectionInner,
    io: MonitorIo,
    #[cfg(any(test, feature = "test-util"))]
    observations: std::sync::Arc<ConnectionObservations>,
}

#[cfg(any(test, feature = "test-util"))]
#[derive(Debug, Default)]
struct ConnectionObservations {
    bytes_read: std::sync::atomic::AtomicUsize,
    close_calls: std::sync::atomic::AtomicUsize,
}

#[derive(Debug)]
enum ConnectionInner {
    Native(NativeConnection),
    #[cfg(any(test, feature = "test-util"))]
    Mocked(crate::io::mock::Connection),
}

// The all-features configuration covers both connection backends.
#[cfg_attr(all(coverage_nightly, not(feature = "test-util")), coverage(off))]
impl Connection {
    /// Returns native Unix socket flags for native I/O unit tests.
    #[cfg(all(test, unix))]
    pub(crate) fn socket_status_flags(&self) -> io::Result<libc::c_int> {
        match &self.inner {
            ConnectionInner::Native(inner) => inner.socket_status_flags(),
            #[cfg(test)]
            ConnectionInner::Mocked(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "mock connections do not expose native socket flags",
            )),
        }
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn bytes_read(&self) -> usize {
        self.observations.bytes_read.load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn close_calls(&self) -> usize {
        self.observations.close_calls.load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn read_is_pending(&self) -> io::Result<bool> {
        match &self.inner {
            ConnectionInner::Native(inner) => Ok(inner.read_is_pending()),
            ConnectionInner::Mocked(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "pending native reads require a native connection",
            )),
        }
    }

    /// Connects and checks the server's OS identity against its descriptor.
    ///
    /// Unix kernels without atomic socket close-on-exec, including Apple
    /// platforms, require callers using raw fork/exec to serialize process
    /// spawning with connection creation.
    ///
    /// # Errors
    ///
    /// Fails when access is denied, the server identity differs, the connection
    /// deadline expires, or the native connection fails.
    pub fn connect(io: &MonitorIo, descriptor: &MonitorDescriptor, timeout: Duration) -> io::Result<Self> {
        if !descriptor.endpoint_matches_identity() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "monitor endpoint does not match its identity",
            ));
        }
        if timeout.is_zero() || io.instant().checked_add(timeout).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "connection timeout must be positive and bounded",
            ));
        }
        io.checkpoint(IoOperation::Connect)?;
        let inner = select_connection(io, descriptor, timeout)?;
        Ok(Self {
            inner,
            io: io.clone(),
            #[cfg(any(test, feature = "test-util"))]
            observations: std::sync::Arc::default(),
        })
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn from_mocked(io: MonitorIo, connection: crate::io::mock::Connection) -> Self {
        Self {
            io,
            inner: ConnectionInner::Mocked(connection),
            observations: std::sync::Arc::new(ConnectionObservations::default()),
        }
    }

    /// Duplicates the connection for cancellation tracking.
    ///
    /// Timeout sharing between clones is platform-dependent. Configure
    /// deadlines on the clone that will perform I/O.
    ///
    /// # Errors
    ///
    /// Returns the native handle-duplication error.
    pub fn try_clone(&self) -> io::Result<Self> {
        self.io.checkpoint(IoOperation::Duplicate)?;
        let inner = match &self.inner {
            ConnectionInner::Native(inner) => ConnectionInner::Native(inner.try_clone()?),
            #[cfg(any(test, feature = "test-util"))]
            ConnectionInner::Mocked(inner) => ConnectionInner::Mocked(inner.try_clone()?),
        };
        Ok(Self {
            inner,
            io: self.io.clone(),
            #[cfg(any(test, feature = "test-util"))]
            observations: std::sync::Arc::clone(&self.observations),
        })
    }

    /// Sets a deadline for each subsequent read or peek.
    ///
    /// # Errors
    ///
    /// Fails for a zero timeout or native configuration error.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.io.checkpoint(IoOperation::ReadTimeout)?;
        match &self.inner {
            ConnectionInner::Native(inner) => inner.set_read_timeout(timeout),
            #[cfg(any(test, feature = "test-util"))]
            ConnectionInner::Mocked(inner) => inner.set_read_timeout(timeout),
        }
    }

    /// Sets a deadline for each subsequent write.
    ///
    /// # Errors
    ///
    /// Fails for a zero timeout or native configuration error.
    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.io.checkpoint(IoOperation::WriteTimeout)?;
        match &self.inner {
            ConnectionInner::Native(inner) => inner.set_write_timeout(timeout),
            #[cfg(any(test, feature = "test-util"))]
            ConnectionInner::Mocked(inner) => inner.set_write_timeout(timeout),
        }
    }

    /// Reads without consuming bytes. Zero means the peer closed cleanly.
    ///
    /// # Errors
    ///
    /// Returns the read timeout, cancellation, or native I/O error.
    pub fn peek(&self, bytes: &mut [u8]) -> io::Result<usize> {
        self.io.checkpoint(IoOperation::Peek)?;
        match &self.inner {
            ConnectionInner::Native(inner) => inner.peek(bytes),
            #[cfg(any(test, feature = "test-util"))]
            ConnectionInner::Mocked(inner) => inner.peek(bytes),
        }
    }

    /// Closes both directions and cancels pending I/O.
    ///
    /// Named pipes do not support socket-style half-closes.
    ///
    /// # Errors
    ///
    /// Returns a native cancellation or shutdown error.
    pub fn close(&self) -> io::Result<()> {
        #[cfg(any(test, feature = "test-util"))]
        self.observations.close_calls.fetch_add(1, std::sync::atomic::Ordering::Release);
        let injected = self.io.checkpoint(IoOperation::Close);
        let closed = match &self.inner {
            ConnectionInner::Native(inner) => inner.close(),
            #[cfg(any(test, feature = "test-util"))]
            ConnectionInner::Mocked(inner) => {
                inner.close();
                Ok(())
            }
        };
        injected.and(closed)
    }
}

// The all-features configuration covers both connection read backends.
#[cfg_attr(all(coverage_nightly, not(feature = "test-util")), coverage(off))]
impl Read for Connection {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.io.checkpoint(IoOperation::Read)?;
        let result = match &mut self.inner {
            ConnectionInner::Native(inner) => inner.read(buf),
            #[cfg(any(test, feature = "test-util"))]
            ConnectionInner::Mocked(inner) => inner.read(buf),
        };
        #[cfg(any(test, feature = "test-util"))]
        if let Ok(count) = result {
            self.observations.bytes_read.fetch_add(count, std::sync::atomic::Ordering::Release);
        }
        result
    }
}

// The all-features configuration covers both connection write backends.
#[cfg_attr(all(coverage_nightly, not(feature = "test-util")), coverage(off))]
impl Write for Connection {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.io.checkpoint(IoOperation::Write)?;
        match &mut self.inner {
            ConnectionInner::Native(inner) => inner.write(buf),
            #[cfg(any(test, feature = "test-util"))]
            ConnectionInner::Mocked(inner) => inner.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.io.checkpoint(IoOperation::Flush)?;
        match &mut self.inner {
            ConnectionInner::Native(inner) => inner.flush(),
            #[cfg(any(test, feature = "test-util"))]
            ConnectionInner::Mocked(inner) => inner.flush(),
        }
    }
}

fn select_listener(io: &MonitorIo, descriptor: &MonitorDescriptor) -> io::Result<ListenerInner> {
    let _ = io;
    #[cfg(any(test, feature = "test-util"))]
    if let Some(runtime) = io.mocked()
        && native::use_mocked_io()
    {
        return crate::io::mock::Listener::bind(runtime, descriptor).map(ListenerInner::Mocked);
    }
    bind_native(descriptor)
}

fn select_connection(io: &MonitorIo, descriptor: &MonitorDescriptor, timeout: Duration) -> io::Result<ConnectionInner> {
    let _ = io;
    #[cfg(any(test, feature = "test-util"))]
    if let Some(runtime) = io.mocked()
        && native::use_mocked_io()
    {
        return crate::io::mock::Connection::connect(runtime, descriptor).map(ConnectionInner::Mocked);
    }
    connect_native(descriptor, timeout)
}

fn bind_native(descriptor: &MonitorDescriptor) -> io::Result<ListenerInner> {
    Ok(ListenerInner::Native(NativeListener::bind(descriptor)?))
}

fn connect_native(descriptor: &MonitorDescriptor, timeout: Duration) -> io::Result<ConnectionInner> {
    Ok(ConnectionInner::Native(NativeConnection::connect(descriptor, timeout)?))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn native_transport_forwards_configuration_peek_and_closed_flush_without_native_io() {
        let (io, _) = MonitorIo::new_mocked();
        let directory = crate::discovery::Directory::current(&io).unwrap();
        let instance_id = crate::monitor::InstanceId::from_bytes([27; 16]);
        let owner = directory.owner().clone();
        let descriptor = MonitorDescriptor {
            name: "native-forwarding".into(),
            instance: None,
            process_id: io.process_id(),
            instance_id,
            endpoint: crate::monitor::MonitorEndpoint::for_instance(directory.path(), &owner, io.process_id(), instance_id),
            owner,
        };
        native::with_in_memory_native_backend(io.mocked().unwrap(), || {
            let listener = native::Listener::bind(&descriptor).unwrap();
            let native::Listener::Injected(inner) = &listener else {
                panic!("this test must not open a native listener");
            };
            for enabled in [true, false] {
                listener.set_nonblocking(enabled).unwrap();
                assert_eq!(inner.is_nonblocking(), enabled);
            }
            let mut client = native::Connection::connect(&descriptor, Duration::from_secs(2)).unwrap();
            let mut server = listener.accept().unwrap();
            assert_eq!(client.write(b"\x12\x34\x56").unwrap(), 3);
            let mut bytes = [0; 5];
            assert_eq!(server.peek(&mut bytes).unwrap(), 3);
            assert_eq!(bytes, [0x12, 0x34, 0x56, 0, 0]);
            assert_eq!(server.peek(&mut bytes).unwrap(), 3);
            server.read_exact(&mut bytes[..3]).unwrap();
            assert_eq!(&bytes[..3], b"\x12\x34\x56");
            client.flush().unwrap();
            client.close().unwrap();
            assert_eq!(client.flush().unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        });
    }

    #[test]
    fn public_native_transport_branches_preserve_each_backend_error_and_connection_ownership_without_native_resources() {
        let (outer_io, _) = MonitorIo::new_mocked();
        let (backend_io, backend_control) = MonitorIo::new_mocked();
        let directory = crate::discovery::Directory::current(&backend_io).unwrap();
        let owner = directory.owner().clone();
        let process_id = backend_io.process_id();
        let instance_id = crate::monitor::InstanceId::from_bytes([17; 16]);
        let descriptor = MonitorDescriptor {
            name: "in-memory-native".into(),
            instance: None,
            process_id,
            instance_id,
            endpoint: crate::monitor::MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
            owner,
        };
        native::with_in_memory_native_backend(backend_io.mocked().unwrap(), || {
            backend_control.fail_next(IoOperation::Bind, io::Error::from_raw_os_error(5));
            assert_eq!(Listener::bind(&outer_io, &descriptor).unwrap_err().raw_os_error(), Some(5));
            let listener = Listener::bind(&outer_io, &descriptor).unwrap();
            let ListenerInner::Native(owner @ native::Listener::Injected(inner)) = &listener.inner else {
                panic!("the native branch must own the injected listener");
            };
            assert_eq!(
                format!("{owner:?}"),
                format!("{inner:?}"),
                "the private native owner must keep existing Debug output"
            );
            backend_control.fail_next(IoOperation::Accept, io::Error::from_raw_os_error(6));
            assert_eq!(listener.accept().unwrap_err().raw_os_error(), Some(6));
            backend_control.fail_next(IoOperation::Connect, io::Error::from_raw_os_error(7));
            assert_eq!(
                Connection::connect(&outer_io, &descriptor, Duration::from_secs(2))
                    .unwrap_err()
                    .raw_os_error(),
                Some(7),
            );
            let client = Connection::connect(&outer_io, &descriptor, Duration::from_secs(2)).unwrap();
            let mut server = listener.accept().unwrap();
            assert!(matches!(server.inner, ConnectionInner::Native(_)));
            let ConnectionInner::Native(owner @ native::Connection::Injected(inner)) = &client.inner else {
                panic!("the native branch must own the injected connection");
            };
            assert_eq!(
                format!("{owner:?}"),
                format!("{inner:?}"),
                "the private native owner must keep existing Debug output"
            );
            backend_control.fail_next(IoOperation::Duplicate, io::Error::from_raw_os_error(8));
            assert_eq!(client.try_clone().unwrap_err().raw_os_error(), Some(8));
            let mut clone = client.try_clone().unwrap();
            clone.write_all(b"native-memory").unwrap();
            let mut bytes = [0; 13];
            server.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"native-memory");
            clone.close().unwrap();
            assert_eq!(server.read(&mut bytes).unwrap(), 0);
        });
    }

    #[test]
    fn mocked_connection_pending_read_error_is_explicit() {
        let (_io, control) = MonitorIo::new_mocked();
        let (connection, _peer) = control.connected_pair();
        let error = connection.read_is_pending().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(error.to_string(), "pending native reads require a native connection");
    }

    #[test]
    fn configuration_and_write_calls_preserve_injected_failures() {
        let (io, control) = MonitorIo::new_mocked();
        let directory = crate::discovery::Directory::current(&io).unwrap();
        let owner = directory.owner().clone();
        let instance_id = crate::monitor::InstanceId::from_bytes([2; 16]);
        let descriptor = MonitorDescriptor {
            name: "worker".into(),
            instance: None,
            process_id: io.process_id(),
            endpoint: crate::monitor::MonitorEndpoint::for_instance(directory.path(), &owner, io.process_id(), instance_id),
            instance_id,
            owner,
        };
        let listener = Listener::bind(&io, &descriptor).unwrap();
        control.fail_next(IoOperation::ConfigureListener, io::ErrorKind::PermissionDenied.into());
        assert_eq!(listener.set_nonblocking(true).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        let (mut connection, _peer) = control.connected_pair();
        control.fail_next(IoOperation::ReadTimeout, io::ErrorKind::PermissionDenied.into());
        assert_eq!(
            connection.set_read_timeout(Some(Duration::from_secs(1))).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        control.fail_next(IoOperation::WriteTimeout, io::ErrorKind::PermissionDenied.into());
        assert_eq!(
            connection.set_write_timeout(Some(Duration::from_secs(1))).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        control.fail_next(IoOperation::Write, io::ErrorKind::PermissionDenied.into());
        assert_eq!(connection.write(b"bytes").unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn connections_reject_zero_and_overflowing_deadlines_before_opening() {
        let (io, _) = MonitorIo::new_mocked();
        let directory = crate::discovery::Directory::current(&io).unwrap();
        let owner = directory.owner().clone();
        let instance_id = crate::monitor::InstanceId::from_bytes([1; 16]);
        let descriptor = MonitorDescriptor {
            name: "worker".into(),
            instance: None,
            process_id: 42,
            endpoint: crate::monitor::MonitorEndpoint::for_instance(directory.path(), &owner, 42, instance_id),
            instance_id,
            owner,
        };
        for timeout in [Duration::ZERO, Duration::MAX] {
            assert_eq!(
                Connection::connect(&io, &descriptor, timeout).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }
}
