// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Isolated native IPC fixtures; never touch ordinary users' registries.
//!
//! Available with **`test-util`**. These helpers create real temporary files
//! and OS-protected local endpoints for native integration tests. For tests
//! without host I/O, use [`crate::io::MonitorIo::new_mocked`] instead.

#![cfg_attr(coverage_nightly, coverage(off))]
#![expect(
    clippy::unwrap_used,
    reason = "native test fixtures intentionally panic when test setup or assertions fail"
)]

use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint, MonitorOwner};
use crate::transport::{Connection, Listener};
use crate::{discovery, platform};

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(unix)]
const FIXTURE_ROOT_MODE: u32 = 0o700;

/// Temporary directory protected like production user entries.
#[derive(Debug)]
pub struct Directory {
    directory: discovery::Directory,
    _temporary: tempfile::TempDir,
}

impl Default for Directory {
    fn default() -> Self {
        Self::new()
    }
}

impl Directory {
    /// Creates an isolated, correctly owned native directory.
    ///
    /// # Panics
    ///
    /// Panics when creating, securing, or opening the native test directory fails.
    #[must_use]
    pub fn new() -> Self {
        // macOS's per-user TMPDIR can exceed sockaddr_un's pathname limit
        // after appending the registry and monitor identity.
        #[cfg(unix)]
        let temporary = {
            let permissions = std::fs::Permissions::from_mode(FIXTURE_ROOT_MODE);
            tempfile::Builder::new()
                .permissions(permissions.clone())
                .tempdir_in("/tmp")
                .and_then(|directory| secure_fixture_root(directory, permissions))
                .unwrap()
        };
        #[cfg(windows)]
        let temporary = tempfile::tempdir().unwrap();
        let path = fixture_directory_path(temporary.path());
        let owner = MonitorOwner::current().unwrap();
        platform::create_directory(&path, &owner).unwrap();
        let directory = discovery::Directory::open(&crate::io::MonitorIo::new_native(), &path, &owner).unwrap();
        Self {
            directory,
            _temporary: temporary,
        }
    }

    /// Returns the directory path.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.directory.path()
    }

    /// Returns an independently opened native directory guard.
    ///
    /// # Panics
    ///
    /// Panics when the fixture directory can no longer be opened or validated.
    #[must_use]
    pub fn open(&self) -> discovery::Directory {
        discovery::Directory::open(&crate::io::MonitorIo::new_native(), self.path(), self.directory.owner()).unwrap()
    }

    /// Creates fresh non-secret instance metadata for a fixture.
    ///
    /// # Panics
    ///
    /// Panics when the OS cannot provide the current user identity.
    #[must_use]
    pub fn descriptor(&self) -> MonitorDescriptor {
        fixture_descriptor(self.path(), &NEXT_INSTANCE, || MonitorOwner::current().unwrap(), std::process::id)
    }
}

#[cfg(unix)]
fn secure_fixture_root(directory: tempfile::TempDir, permissions: std::fs::Permissions) -> io::Result<tempfile::TempDir> {
    // The creation mode is filtered by the process umask.
    std::fs::set_permissions(directory.path(), permissions).map(|()| directory)
}

fn fixture_directory_path(root: &Path) -> PathBuf {
    root.join("monitor")
}

fn retain_fixture<D>(slot: &mut Option<D>, directory: D) {
    *slot = Some(directory);
}

fn fixture_descriptor(
    path: &Path,
    sequence: &AtomicU64,
    owner: impl FnOnce() -> MonitorOwner,
    process_id: impl FnOnce() -> u32,
) -> MonitorDescriptor {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&sequence.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let instance_id = InstanceId::from_bytes(bytes);
    let owner = owner();
    let process_id = process_id();
    MonitorDescriptor {
        name: "worker".into(),
        instance: None,
        process_id,
        instance_id,
        endpoint: MonitorEndpoint::for_instance(path, &owner, process_id, instance_id),
        owner,
    }
}

/// Binds a native fixture whose temporary directory lives with the listener.
///
/// # Panics
///
/// Panics when native fixture setup or endpoint binding fails.
#[must_use]
pub fn listener() -> Listener {
    listener_with(
        Directory::new,
        |directory| Listener::bind(&crate::io::MonitorIo::new_native(), &directory.descriptor()),
        |listener| &mut listener.fixture,
    )
    .unwrap()
}

fn listener_with<D, L>(
    directory: impl FnOnce() -> D,
    bind: impl FnOnce(&D) -> io::Result<L>,
    fixture: impl FnOnce(&mut L) -> &mut Option<D>,
) -> io::Result<L> {
    let directory = directory();
    let mut listener = bind(&directory)?;
    retain_fixture(fixture(&mut listener), directory);
    Ok(listener)
}

/// Creates a connected native client/server pair, without a TCP fallback.
///
/// # Panics
///
/// Panics when native fixture setup, connection, or acceptance fails.
#[must_use]
pub fn connected_pair() -> (Connection, Connection) {
    let listener = listener();
    let client = Connection::connect(&crate::io::MonitorIo::new_native(), listener.descriptor(), CONNECT_TIMEOUT).unwrap();
    let server = listener.accept().unwrap();
    (client, server)
}

/// Reports whether a native read is waiting for data on this connection or a clone.
///
/// Windows reports an operation registered as pending with the kernel. Unix
/// reports a receive that would block and has entered its readiness wait.
///
/// # Errors
///
/// Returns `Unsupported` for mocked connections.
pub fn read_is_pending(connection: &Connection) -> std::io::Result<bool> {
    connection.read_is_pending()
}

/// Returns the total bytes consumed by reads on this connection and its clones.
///
/// Peeking does not contribute to this count.
#[must_use]
pub fn bytes_read(connection: &Connection) -> usize {
    connection.bytes_read()
}

/// Returns the number of explicit close requests on this connection and its clones.
///
/// Dropping a handle or reaching a read deadline does not count as a close.
#[must_use]
pub fn close_calls(connection: &Connection) -> usize {
    connection.close_calls()
}

/// Gives integration tests narrow access to private native adapters.
///
/// The functions in this module exist only to preserve native coverage without
/// moving filesystem, socket, or process behavior into in-process unit tests.
#[cfg(any(test, feature = "private-test-util"))]
#[doc(hidden)]
pub mod internal {
    use std::path::Path;
    use std::{fs, io};

    use crate::io::TemporaryDirectory;

    /// Runs the native explicit-close path for an isolated temporary directory.
    ///
    /// When `replace_with_file` is true, cleanup fails because a regular file
    /// occupies the directory path. This exercises the native diagnostic path.
    ///
    /// # Errors
    ///
    /// Returns an error if fixture setup or replacement fails.
    pub fn close_native_temporary_directory(root: &Path, replace_with_file: bool) -> io::Result<()> {
        let temporary = tempfile::Builder::new().prefix("seismograph-cleanup-").tempdir_in(root)?;
        let path = temporary.path().to_owned();
        if replace_with_file {
            fs::remove_dir(&path)?;
            fs::write(&path, b"replacement")?;
        }
        drop(TemporaryDirectory::from_owned(temporary));
        if replace_with_file {
            assert_eq!(fs::read(&path)?, b"replacement");
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Exposes only fixture-oriented Windows security operations to integration tests.
    #[cfg(windows)]
    #[doc(hidden)]
    pub mod windows {
        use std::fs::File;
        use std::io;
        use std::path::Path;

        use crate::monitor::MonitorOwner;
        use crate::platform::private_test_util as platform;

        /// Restores the process identity when a restricted-token fixture ends.
        #[derive(Debug)]
        pub struct RestrictedIdentity {
            _identity: platform::RestrictedIdentity,
        }

        /// Creates a directory with the production native security policy.
        ///
        /// # Errors
        ///
        /// Returns native creation or security-validation failures.
        pub fn create_directory(path: &Path, owner: &MonitorOwner) -> io::Result<()> {
            platform::create_directory(path, owner)
        }

        /// Creates a directory that grants read access to unauthenticated users.
        ///
        /// # Errors
        ///
        /// Returns native creation or security-validation failures.
        pub fn create_untrusted_directory(path: &Path, owner: &MonitorOwner) -> io::Result<()> {
            platform::create_untrusted_directory(path, owner)
        }

        /// Opens and validates a directory with the production security policy.
        ///
        /// # Errors
        ///
        /// Returns native open, ownership, or access-control failures.
        pub fn open_directory(path: &Path, owner: &MonitorOwner) -> io::Result<File> {
            platform::open_directory(path, owner)
        }

        /// Restricts the current thread to a token without allowed registry identities.
        ///
        /// # Errors
        ///
        /// Returns token creation or impersonation failures.
        pub fn impersonate_without_allowed_identities(owner: &MonitorOwner) -> io::Result<RestrictedIdentity> {
            platform::impersonate_without_allowed_identities(owner).map(|identity| RestrictedIdentity { _identity: identity })
        }
    }

    /// Exposes only fixture-oriented Unix operations to integration tests.
    #[cfg(unix)]
    #[doc(hidden)]
    pub mod unix {
        use std::collections::BTreeMap;
        use std::fs::File;
        use std::io;
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;
        use std::path::{Path, PathBuf};
        use std::time::{Duration, Instant};

        use crate::monitor::{MonitorDescriptor, MonitorOwner};
        use crate::platform::RegistryDirectory;
        use crate::platform::unix::discovery::private_test_util as discovery;
        use crate::platform::unix::private_test_util as platform;

        /// Retains a native registry directory and its cleanup owner.
        #[derive(Debug)]
        pub struct NativeRegistryDirectory {
            directory: RegistryDirectory,
        }

        impl NativeRegistryDirectory {
            /// Returns the isolated registry path.
            #[must_use]
            pub fn path(&self) -> &Path {
                &self.directory.path
            }

            /// Reports whether dropping the handle removes the registry.
            #[must_use]
            pub fn is_temporary(&self) -> bool {
                self.directory.temporary.is_some()
            }
        }

        /// Stores the observable results of native Unix discovery.
        #[derive(Debug, Default)]
        pub struct NativeDiscovery {
            scan: discovery::Scan,
        }

        impl NativeDiscovery {
            /// Adds one path through native metadata validation.
            pub fn add_directory(&mut self, path: PathBuf, caller: u32) {
                self.scan.add_directory(path, caller);
            }

            /// Returns discovered directories and native scan errors.
            #[must_use]
            pub fn into_parts(self) -> (BTreeMap<PathBuf, MonitorOwner>, Vec<io::Error>) {
                self.scan.into_parts()
            }

            /// Scans fixture runtime-user directories.
            pub fn runtime_users(&mut self, root: &Path, caller: u32) {
                self.scan.runtime_users(root, caller);
            }

            /// Scans fixture temporary registries.
            pub fn temporary(&mut self, root: &Path, caller: u32) {
                self.scan.temporary(root, caller);
            }

            #[cfg(target_os = "linux")]
            /// Scans a fixture representing the Linux Unix socket table.
            pub fn socket_table(&mut self, table: &Path, caller: u32) {
                self.scan.socket_table(table, caller);
            }
        }

        /// Creates or opens a runtime registry beneath a fixture root.
        ///
        /// # Errors
        ///
        /// Returns native validation or creation failures.
        pub fn runtime_directory(runtime: &Path, owner: &MonitorOwner) -> io::Result<NativeRegistryDirectory> {
            discovery::runtime_directory(runtime, owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Selects a fixture runtime registry or temporary fallback.
        ///
        /// # Errors
        ///
        /// Returns native validation or creation failures.
        pub fn current_directory(
            runtime: Option<&Path>,
            temporary_root: &Path,
            owner: &MonitorOwner,
        ) -> io::Result<NativeRegistryDirectory> {
            discovery::current_directory_in(runtime, temporary_root, owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Selects an isolated fallback through the environment-selection path.
        ///
        /// # Errors
        ///
        /// Returns native validation or creation failures.
        pub fn current_directory_without_runtime(owner: &MonitorOwner) -> io::Result<NativeRegistryDirectory> {
            discovery::current_directory_without_runtime(owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Creates an isolated fallback registry beneath the host temporary root.
        ///
        /// # Errors
        ///
        /// Returns native root validation or creation failures.
        pub fn fallback_directory(owner: &MonitorOwner) -> io::Result<NativeRegistryDirectory> {
            discovery::fallback_directory(owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Creates a temporary registry beneath an explicit shared root.
        ///
        /// # Errors
        ///
        /// Returns native root validation or creation failures.
        pub fn temporary_directory(root: &Path, owner: &MonitorOwner) -> io::Result<NativeRegistryDirectory> {
            discovery::temporary_directory(root, owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Exercises temporary-registry setup with controlled native effects.
        ///
        /// # Errors
        ///
        /// Returns the injected or native setup failure.
        pub fn temporary_directory_with(
            root: &Path,
            owner: &MonitorOwner,
            root_metadata: impl FnOnce(&Path) -> io::Result<(u32, u32)>,
            create: impl FnOnce(&Path, u32) -> io::Result<tempfile::TempDir>,
        ) -> io::Result<NativeRegistryDirectory> {
            discovery::temporary_directory_with(root, owner, root_metadata, create).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Enumerates registries through explicit fixture roots.
        #[must_use]
        pub fn registries(
            caller: u32,
            runtime: Option<&Path>,
            runtime_users: &Path,
            temporary: &Path,
            #[cfg(target_os = "linux")] socket_table: &Path,
        ) -> Vec<io::Result<(PathBuf, MonitorOwner)>> {
            discovery::registries(
                caller,
                runtime,
                runtime_users,
                temporary,
                #[cfg(target_os = "linux")]
                socket_table,
            )
        }

        /// Verifies native discovery root selection without scanning host state.
        pub fn select_registry_roots(runtime: Option<&Path>) {
            discovery::select_registry_roots(runtime);
        }

        /// Secures a native directory for one Unix owner.
        ///
        /// # Errors
        ///
        /// Returns a native open, ownership, or permission failure.
        pub fn secure_directory(path: &Path, uid: u32) -> io::Result<()> {
            platform::secure_directory(path, uid)
        }

        /// Secures an already opened native directory descriptor.
        ///
        /// # Errors
        ///
        /// Returns a native ownership or permission failure.
        pub fn secure_open_directory(directory: &File, uid: u32) -> io::Result<()> {
            platform::secure_open_directory(directory, uid)
        }

        /// Creates one native descriptor beneath a verified fixture directory.
        ///
        /// # Errors
        ///
        /// Returns a native path, ownership, or creation failure.
        pub fn create_descriptor(path: &Path, owner: &MonitorOwner) -> io::Result<File> {
            platform::create_descriptor(path, owner)
        }

        /// Creates a configured native connecting socket.
        ///
        /// # Errors
        ///
        /// Returns a native socket or configuration failure.
        pub fn connecting_socket() -> io::Result<OwnedFd> {
            platform::connecting_socket()
        }

        /// Connects with a test-controlled wait operation.
        ///
        /// # Errors
        ///
        /// Returns native connection, timeout, or validation failures.
        pub fn connect_timeout_with(path: &Path, timeout: Duration, wait: impl FnMut(Duration)) -> io::Result<UnixStream> {
            platform::connect_timeout_with(path, timeout, wait)
        }

        /// Waits for one connected native socket.
        ///
        /// # Errors
        ///
        /// Returns a native readiness, expiry, or polling failure.
        pub fn wait_connected(stream: &UnixStream, deadline: Instant) -> io::Result<()> {
            platform::wait_connected(stream, deadline)
        }

        /// Polls a connected native socket.
        ///
        /// # Errors
        ///
        /// Returns a native polling failure.
        pub fn poll_ready(stream: &UnixStream, events: libc::c_short, timeout: libc::c_int) -> io::Result<bool> {
            platform::poll_ready(stream, events, timeout)
        }

        /// Exercises native listener cleanup after identity lookup failure.
        #[must_use]
        pub fn bind_identity_failure(descriptor: &MonitorDescriptor) -> io::Error {
            platform::bind_identity_failure(descriptor)
        }

        /// Returns a native bind error for a controlled descriptor.
        #[must_use]
        pub fn bind_error(descriptor: &MonitorDescriptor) -> io::Error {
            platform::bind_error(descriptor)
        }

        /// Returns a native connection error for a controlled descriptor.
        #[must_use]
        pub fn connect_error(descriptor: &MonitorDescriptor, timeout: Duration) -> io::Error {
            platform::connect_error(descriptor, timeout)
        }

        /// Exercises native listener cleanup after permission setup failure.
        #[must_use]
        pub fn bind_permission_failure(descriptor: &MonitorDescriptor) -> io::Error {
            platform::bind_permission_failure(descriptor)
        }
    }
}

#[cfg(test)]
mod fixture_lifecycle_tests {
    use super::*;

    #[derive(Debug)]
    struct DirectoryProbe {
        identity: u32,
        drops: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Drop for DirectoryProbe {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    #[derive(Debug)]
    struct ListenerProbe {
        bound_directory: u32,
        fixture: Option<DirectoryProbe>,
    }

    #[test]
    fn actual_fixture_orchestration_retains_the_bound_directory_until_listener_drop() {
        let drops = std::rc::Rc::new(std::cell::Cell::new(0));
        let calls = std::cell::RefCell::new(Vec::new());
        let listener = listener_with(
            || {
                calls.borrow_mut().push("directory");
                DirectoryProbe {
                    identity: 37,
                    drops: std::rc::Rc::clone(&drops),
                }
            },
            |directory| {
                assert_eq!(*calls.borrow(), ["directory"]);
                assert_eq!(directory.identity, 37);
                assert_eq!(drops.get(), 0);
                calls.borrow_mut().push("bind");
                Ok(ListenerProbe {
                    bound_directory: directory.identity,
                    fixture: None,
                })
            },
            |listener| {
                assert_eq!(*calls.borrow(), ["directory", "bind"]);
                calls.borrow_mut().push("retention");
                &mut listener.fixture
            },
        )
        .unwrap();
        assert_eq!(*calls.borrow(), ["directory", "bind", "retention"]);
        assert_eq!(listener.bound_directory, 37);
        assert_eq!(listener.fixture.as_ref().unwrap().identity, 37);
        assert_eq!(drops.get(), 0);
        drop(listener);
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn actual_fixture_orchestration_drops_the_directory_once_after_binding_failure() {
        let drops = std::rc::Rc::new(std::cell::Cell::new(0));
        let error = listener_with(
            || DirectoryProbe {
                identity: 37,
                drops: std::rc::Rc::clone(&drops),
            },
            |directory| {
                assert_eq!(directory.identity, 37);
                assert_eq!(drops.get(), 0);
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "injected fixture bind failure"))
            },
            |_listener: &mut ListenerProbe| panic!("failed binding must not access a listener's storage"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "injected fixture bind failure");
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn native_fixture_policies_retain_the_directory_until_listener_drop_and_preserve_exact_namespace_and_timeout() {
        struct Owned(std::rc::Rc<std::cell::Cell<usize>>);
        impl Drop for Owned {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let drops = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut fixture = None;
        retain_fixture(&mut fixture, Owned(std::rc::Rc::clone(&drops)));
        assert!(fixture.is_some());
        assert_eq!(drops.get(), 0, "a bound listener must retain its directory owner");
        drop(fixture);
        assert_eq!(drops.get(), 1);
        assert_eq!(
            fixture_directory_path(Path::new("owned-root")),
            Path::new("owned-root").join("monitor")
        );
        assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(2));
    }

    #[test]
    fn fixture_metadata_uses_exact_sequence_bytes_without_native_fixture_setup() {
        let (io, _) = crate::io::MonitorIo::new_mocked();
        let owner = io.current_owner().unwrap();
        let path = Path::new("in-memory-registry");
        let sequence = AtomicU64::new(17);
        let calls = std::cell::RefCell::new(Vec::new());
        for expected in [17, 18] {
            let descriptor = fixture_descriptor(
                path,
                &sequence,
                || {
                    calls.borrow_mut().push("owner");
                    owner.clone()
                },
                || {
                    calls.borrow_mut().push("pid");
                    31_337
                },
            );
            assert_eq!(descriptor.name, "worker");
            assert_eq!(descriptor.instance, None);
            assert_eq!(descriptor.owner, owner);
            assert_eq!(descriptor.process_id, 31_337);
            let bytes = descriptor.instance_id.as_bytes();
            assert_eq!(bytes[0], expected);
            assert_eq!(&bytes[1..], &[0; 15]);
            assert_eq!(
                descriptor.endpoint,
                MonitorEndpoint::for_instance(path, &owner, 31_337, descriptor.instance_id)
            );
        }
        assert_eq!(sequence.load(Ordering::Relaxed), 19);
        assert_eq!(calls.into_inner(), ["owner", "pid", "owner", "pid"]);
    }
}
