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

/// Gives unit tests narrow access to private native adapters.
///
/// The functions in this module preserve native coverage in unit tests.
#[cfg(test)]
mod integration_support {
    /// Exposes only fixture-oriented Unix operations to unit tests.
    #[cfg(unix)]
    #[doc(hidden)]
    pub(crate) mod unix {
        use std::collections::BTreeMap;
        use std::fs::File;
        use std::io;
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;
        use std::path::{Path, PathBuf};
        use std::time::{Duration, Instant};

        use crate::monitor::{MonitorDescriptor, MonitorOwner};
        use crate::platform::RegistryDirectory;
        use crate::platform::unix::discovery::test_support as discovery;
        use crate::platform::unix::test_support as platform;

        /// Retains a native registry directory and its cleanup owner.
        #[derive(Debug)]
        pub(crate) struct NativeRegistryDirectory {
            directory: RegistryDirectory,
        }

        impl NativeRegistryDirectory {
            /// Returns the isolated registry path.
            #[must_use]
            pub(crate) fn path(&self) -> &Path {
                &self.directory.path
            }

            /// Reports whether dropping the handle removes the registry.
            #[must_use]
            pub(crate) fn is_temporary(&self) -> bool {
                self.directory.temporary.is_some()
            }
        }

        /// Stores the observable results of native Unix discovery.
        #[derive(Debug, Default)]
        pub(crate) struct NativeDiscovery {
            scan: discovery::Scan,
        }

        impl NativeDiscovery {
            /// Adds one path through native metadata validation.
            pub(crate) fn add_directory(&mut self, path: PathBuf, caller: u32) {
                self.scan.add_directory(path, caller);
            }

            /// Returns discovered directories and native scan errors.
            #[must_use]
            pub(crate) fn into_parts(self) -> (BTreeMap<PathBuf, MonitorOwner>, Vec<io::Error>) {
                self.scan.into_parts()
            }

            /// Scans fixture runtime-user directories.
            pub(crate) fn runtime_users(&mut self, root: &Path, caller: u32) {
                self.scan.runtime_users(root, caller);
            }

            /// Scans fixture temporary registries.
            pub(crate) fn temporary(&mut self, root: &Path, caller: u32) {
                self.scan.temporary(root, caller);
            }

            #[cfg(target_os = "linux")]
            /// Scans a fixture representing the Linux Unix socket table.
            pub(crate) fn socket_table(&mut self, table: &Path, caller: u32) {
                self.scan.socket_table(table, caller);
            }
        }

        /// Creates or opens a runtime registry beneath a fixture root.
        ///
        /// # Errors
        ///
        /// Returns native validation or creation failures.
        pub(crate) fn runtime_directory(runtime: &Path, owner: &MonitorOwner) -> io::Result<NativeRegistryDirectory> {
            discovery::runtime_directory(runtime, owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Selects a fixture runtime registry or temporary fallback.
        ///
        /// # Errors
        ///
        /// Returns native validation or creation failures.
        pub(crate) fn current_directory(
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
        pub(crate) fn current_directory_without_runtime(owner: &MonitorOwner) -> io::Result<NativeRegistryDirectory> {
            discovery::current_directory_without_runtime(owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Creates an isolated fallback registry beneath the host temporary root.
        ///
        /// # Errors
        ///
        /// Returns native root validation or creation failures.
        pub(crate) fn fallback_directory(owner: &MonitorOwner) -> io::Result<NativeRegistryDirectory> {
            discovery::fallback_directory(owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Creates a temporary registry beneath an explicit shared root.
        ///
        /// # Errors
        ///
        /// Returns native root validation or creation failures.
        pub(crate) fn temporary_directory(root: &Path, owner: &MonitorOwner) -> io::Result<NativeRegistryDirectory> {
            discovery::temporary_directory(root, owner).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Exercises temporary-registry setup with controlled native effects.
        ///
        /// # Errors
        ///
        /// Returns the injected or native setup failure.
        pub(crate) fn temporary_directory_with(
            root: &Path,
            owner: &MonitorOwner,
            root_metadata: impl FnOnce(&Path) -> io::Result<(u32, u32)>,
            create: impl FnOnce(&Path, u32) -> io::Result<tempfile::TempDir>,
        ) -> io::Result<NativeRegistryDirectory> {
            discovery::temporary_directory_with(root, owner, root_metadata, create).map(|directory| NativeRegistryDirectory { directory })
        }

        /// Enumerates registries through explicit fixture roots.
        #[must_use]
        pub(crate) fn registries(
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
        pub(crate) fn select_registry_roots(runtime: Option<&Path>) {
            discovery::select_registry_roots(runtime);
        }

        /// Secures a native directory for one Unix owner.
        ///
        /// # Errors
        ///
        /// Returns a native open, ownership, or permission failure.
        pub(crate) fn secure_directory(path: &Path, uid: u32) -> io::Result<()> {
            platform::secure_directory(path, uid)
        }

        /// Secures an already opened native directory descriptor.
        ///
        /// # Errors
        ///
        /// Returns a native ownership or permission failure.
        pub(crate) fn secure_open_directory(directory: &File, uid: u32) -> io::Result<()> {
            platform::secure_open_directory(directory, uid)
        }

        /// Creates one native descriptor beneath a verified fixture directory.
        ///
        /// # Errors
        ///
        /// Returns a native path, ownership, or creation failure.
        pub(crate) fn create_descriptor(path: &Path, owner: &MonitorOwner) -> io::Result<File> {
            platform::create_descriptor(path, owner)
        }

        /// Creates a configured native connecting socket.
        ///
        /// # Errors
        ///
        /// Returns a native socket or configuration failure.
        pub(crate) fn connecting_socket() -> io::Result<OwnedFd> {
            platform::connecting_socket()
        }

        /// Connects with a test-controlled wait operation.
        ///
        /// # Errors
        ///
        /// Returns native connection, timeout, or validation failures.
        pub(crate) fn connect_timeout_with(path: &Path, timeout: Duration, wait: impl FnMut(Duration)) -> io::Result<UnixStream> {
            platform::connect_timeout_with(path, timeout, wait)
        }

        /// Waits for one connected native socket.
        ///
        /// # Errors
        ///
        /// Returns a native readiness, expiry, or polling failure.
        pub(crate) fn wait_connected(stream: &UnixStream, deadline: Instant) -> io::Result<()> {
            platform::wait_connected(stream, deadline)
        }

        /// Polls a connected native socket.
        ///
        /// # Errors
        ///
        /// Returns a native polling failure.
        pub(crate) fn poll_ready(stream: &UnixStream, events: libc::c_short, timeout: libc::c_int) -> io::Result<bool> {
            platform::poll_ready(stream, events, timeout)
        }

        /// Exercises native listener cleanup after identity lookup failure.
        #[must_use]
        pub(crate) fn bind_identity_failure(descriptor: &MonitorDescriptor) -> io::Error {
            platform::bind_identity_failure(descriptor)
        }

        /// Returns a native bind error for a controlled descriptor.
        #[must_use]
        pub(crate) fn bind_error(descriptor: &MonitorDescriptor) -> io::Error {
            platform::bind_error(descriptor)
        }

        /// Returns a native connection error for a controlled descriptor.
        #[must_use]
        pub(crate) fn connect_error(descriptor: &MonitorDescriptor, timeout: Duration) -> io::Error {
            platform::connect_error(descriptor, timeout)
        }

        /// Exercises native listener cleanup after permission setup failure.
        #[must_use]
        pub(crate) fn bind_permission_failure(descriptor: &MonitorDescriptor) -> io::Error {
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

#[cfg(all(test, unix))]
#[cfg_attr(coverage_nightly, coverage(off))]
mod unix_native_security_tests {
    /// Creates an isolated temporary root with owner-only access.
    fn secure_tempdir_in_tmp() -> tempfile::TempDir {
        let permissions = fs::Permissions::from_mode(0o700);
        let temporary = tempfile::Builder::new()
            .permissions(permissions.clone())
            .tempdir_in("/tmp")
            .unwrap();
        fs::set_permissions(temporary.path(), permissions).unwrap();
        temporary
    }

    /// Gives a fixture directory owner-only access after permission-mask filtering.
    fn secure_directory(path: &Path) {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// Creates each missing fixture directory and secures it before creating a child.
    fn create_secure_dir_all(path: &Path) -> io::Result<()> {
        let mut directory = fs::DirBuilder::new();
        directory.mode(0o700);

        match directory.create(path) {
            Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o700)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) else {
                    return Err(error);
                };
                create_secure_dir_all(parent)?;
                create_secure_dir_all(path)
            }
            Err(error) => Err(error),
        }
    }

    /// Gives a fixture file owner read-write access after permission-mask filtering.
    fn secure_file(path: &Path) {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    use std::collections::BTreeMap;
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use std::{fs, io};

    use super::integration_support::unix;
    use crate::Error;
    use crate::io::MonitorIo;
    use crate::monitor::{MonitorDescriptor, MonitorOwner};
    use crate::transport::{Connection, Listener};

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn scoped_native_registry_uses_secure_creation_and_exact_discovery() {
        use std::os::unix::fs::PermissionsExt as _;

        let permissions = fs::Permissions::from_mode(0o700);
        let temporary = tempfile::Builder::new()
            .permissions(permissions.clone())
            .tempdir_in("/tmp")
            .unwrap();
        fs::set_permissions(temporary.path(), permissions).unwrap();
        let io = MonitorIo::new_native_in(temporary.path().to_owned());
        unix::select_registry_roots(Some(temporary.path()));
        unix::select_registry_roots(None);
        let directory = crate::discovery::Directory::current(&io).unwrap();
        assert!(directory.path().starts_with(temporary.path()));
        assert_eq!(fs::metadata(directory.path()).unwrap().permissions().mode() & 0o777, 0o700);
        let discovered = crate::discovery::directories(&io).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].path(), directory.path());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_registry_and_socket_permissions_are_private() {
        let directory = crate::testing::Directory::new();
        assert_eq!(fs::metadata(directory.path()).unwrap().permissions().mode() & 0o777, 0o700);
        let listener = Listener::bind(&MonitorIo::new_native(), &directory.descriptor()).unwrap();
        assert_eq!(
            fs::metadata(listener.descriptor().endpoint.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_listener_nonblocking_mode_round_trips() {
        let directory = crate::testing::Directory::new();
        let listener = Listener::bind(&MonitorIo::new_native(), &directory.descriptor()).unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_ne!(listener.socket_status_flags().unwrap() & libc::O_NONBLOCK, 0);
        assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        listener.set_nonblocking(false).unwrap();
        assert_eq!(listener.socket_status_flags().unwrap() & libc::O_NONBLOCK, 0);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_descriptor_redirection_and_permissions_are_rejected() {
        let directory = crate::testing::Directory::new();
        let io = MonitorIo::new_native();
        let descriptor = directory.descriptor();
        let target = directory.path().join(descriptor.file_name());
        descriptor.write_file(&io, &target).unwrap();
        assert_eq!(MonitorDescriptor::read_file(&io, &target).unwrap(), descriptor);

        let link = directory.path().join("link.monitor");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let Err(Error::Registry { path, source }) = MonitorDescriptor::read_file(&io, &link) else {
            panic!("a descriptor symlink must be rejected as an OS registry error");
        };
        assert_eq!(path, link);
        assert_eq!(source.raw_os_error(), Some(libc::ELOOP));

        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let Err(Error::Registry { path, source }) = MonitorDescriptor::read_file(&io, &target) else {
            panic!("a group-readable descriptor must be rejected as a permission error");
        };
        assert_eq!(path, target);
        assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            source.to_string(),
            "monitor descriptor is not a private regular file owned by its directory's user"
        );

        let fifo = directory.path().join("fifo.monitor");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: the terminated path is valid for the fixture.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        secure_file(&fifo);
        let Err(Error::Registry { path, source }) = MonitorDescriptor::read_file(&io, &fifo) else {
            panic!("a descriptor FIFO must be rejected as a file type error");
        };
        assert_eq!(path, fifo);
        assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            source.to_string(),
            "monitor descriptor is not a private regular file owned by its directory's user"
        );
        assert!(matches!(descriptor.owner, MonitorOwner::UnixUser(_)));
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_directory_open_rejects_symlinks_and_regular_files() {
        let directory = crate::testing::Directory::new();
        let owner = directory.descriptor().owner;
        let io = MonitorIo::new_native();
        crate::discovery::Directory::open(&io, directory.path(), &owner).unwrap();
        let parent = directory.path().parent().unwrap();
        let link = parent.join("directory-link");
        std::os::unix::fs::symlink(directory.path(), &link).unwrap();
        let Err(Error::Registry { path, source }) = crate::discovery::Directory::open(&io, &link, &owner) else {
            panic!("a directory symlink must be rejected as a registry error");
        };
        assert_eq!(path, link);
        assert!(
            source.raw_os_error() == Some(libc::ELOOP) || source.kind() == io::ErrorKind::NotADirectory,
            "expected symlink rejection (ELOOP or NotADirectory), got {source:?}"
        );
        let file = parent.join("file");
        fs::write(&file, []).unwrap();
        secure_file(&file);
        let Err(Error::Registry { path, source }) = crate::discovery::Directory::open(&io, &file, &owner) else {
            panic!("a regular file must be rejected as a registry error");
        };
        assert_eq!(path, file);
        assert_eq!(source.kind(), io::ErrorKind::NotADirectory);
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_directory_securing_sets_private_permissions_and_reports_bad_descriptors() {
        use std::os::unix::fs::OpenOptionsExt as _;

        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let owner = MonitorIo::new_native().current_owner().unwrap();
        let MonitorOwner::UnixUser(uid) = owner else {
            panic!("Unix native I/O must return a Unix owner");
        };

        unix::secure_directory(temporary.path(), uid).unwrap();
        assert_eq!(fs::metadata(temporary.path()).unwrap().permissions().mode() & 0o777, 0o700);

        let path_only = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(temporary.path())
            .unwrap();
        assert_eq!(
            unix::secure_open_directory(&path_only, uid)
                .expect_err("O_PATH directories cannot be secured")
                .raw_os_error(),
            Some(libc::EBADF)
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_inputs_and_server_identity_are_checked_before_use() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let io = MonitorIo::new_native();
        let unsupported_owner = MonitorOwner::WindowsSid("S-1-5-18".into());
        let Error::Registry { source, .. } = crate::discovery::Directory::open(&io, directory.path(), &unsupported_owner).unwrap_err()
        else {
            panic!("wrong owner type must produce a registry error");
        };
        assert_eq!(source.to_string(), "a Unix monitor directory requires a Unix user ID");

        let untrusted = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        fs::set_permissions(untrusted.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let untrusted_descriptor = MonitorDescriptor {
            endpoint: crate::monitor::MonitorEndpoint::UnixSocket(untrusted.path().join("untrusted.sock")),
            ..descriptor.clone()
        };
        assert_eq!(unix::bind_error(&untrusted_descriptor).kind(), io::ErrorKind::PermissionDenied);

        let mut unsupported = descriptor.clone();
        unsupported.endpoint = crate::monitor::MonitorEndpoint::NamedPipe("unsupported".into());
        assert_eq!(unix::bind_error(&unsupported).kind(), io::ErrorKind::Unsupported);
        assert_eq!(
            unix::connect_error(&unsupported, Duration::from_secs(1)).kind(),
            io::ErrorKind::Unsupported
        );

        let listener = Listener::bind(&io, &descriptor).unwrap();
        let mut wrong = descriptor.clone();
        wrong.owner = MonitorOwner::UnixUser(!0);
        assert_eq!(
            Connection::connect(&io, &wrong, Duration::from_secs(1)).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        #[cfg(target_os = "linux")]
        {
            let mut wrong_pid = descriptor.clone();
            wrong_pid.process_id = descriptor.process_id.wrapping_add(1);
            assert_eq!(
                Connection::connect(&io, &wrong_pid, Duration::from_secs(1)).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        drop(listener);

        let listener = Listener::bind(&io, &descriptor).unwrap();
        let mut connection = Connection::connect(&io, &descriptor, Duration::from_secs(1)).unwrap();
        let mut server = listener.accept().unwrap();
        assert_eq!(connection.socket_status_flags().unwrap() & libc::O_NONBLOCK, 0);
        assert_eq!(server.socket_status_flags().unwrap() & libc::O_NONBLOCK, 0);
        server.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(connection.write(b"ok").unwrap(), 2);
        let mut bytes = [0; 2];
        assert_eq!(server.peek(&mut bytes).unwrap(), 2);
        assert_eq!(&bytes, b"ok");
        assert_eq!(server.read(&mut bytes).unwrap(), 2);
        assert_eq!(&bytes, b"ok");
        assert_eq!(
            connection.set_write_timeout(Some(Duration::ZERO)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        for timeout in [Duration::ZERO, Duration::MAX] {
            let error = connection.set_read_timeout(Some(timeout)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "monitor read timeout must be positive and bounded");
            let error = unix::connect_timeout_with(descriptor.endpoint.path(), timeout, |_| {}).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "connection timeout must be positive and bounded");
        }
        for path in [PathBuf::from("/".repeat(200)), PathBuf::from("bad\0socket")] {
            assert_eq!(
                unix::connect_timeout_with(&path, Duration::from_secs(1), |_| {})
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_connection_wait_returns_when_a_socket_is_ready() {
        let (ready, _peer) = UnixStream::pair().unwrap();
        unix::wait_connected(&ready, Instant::now() + Duration::from_secs(1)).unwrap();
        assert!(!unix::poll_ready(&ready, libc::POLLIN, 0).unwrap());
        let expired = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        assert_eq!(unix::wait_connected(&ready, expired).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn saturated_native_backlog_waits_without_busy_spinning() {
        let temporary = secure_tempdir_in_tmp();
        let path = temporary.path().join("saturated.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // SAFETY: the listener owns a live socket and listen does not retain pointers.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let _queued = UnixStream::connect(&path).unwrap();
        let mut waits = Vec::new();
        let connection = unix::connect_timeout_with(&path, Duration::from_secs(1), |delay| {
            waits.push(delay);
            drop(listener.accept().unwrap());
        })
        .unwrap();
        assert!(!waits.is_empty(), "full-backlog retries must wait instead of spinning");
        assert!(waits.iter().all(|wait| *wait <= Duration::from_millis(2)));
        drop(connection);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_connecting_socket_and_listener_permissions_are_private() {
        let socket = unix::connecting_socket().unwrap();
        // SAFETY: the fresh socket owns a live descriptor and these fcntl queries take no pointer.
        let descriptor_flags = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFD) };
        // SAFETY: the same live descriptor remains owned by `socket`.
        let status_flags = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFL) };
        assert!(descriptor_flags >= 0 && status_flags >= 0);
        assert_eq!(descriptor_flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        assert_ne!(status_flags & libc::O_NONBLOCK, 0);

        let listener = crate::testing::listener();
        let socket = listener.descriptor().endpoint.path();
        let directory = socket.parent().unwrap();
        assert_eq!(fs::metadata(socket).unwrap().mode() & 0o777, 0o600);
        for path in [directory, directory.parent().unwrap()] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o700);
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn dropping_native_listener_preserves_a_replacement_socket() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let io = MonitorIo::new_native();
        let path = descriptor.endpoint.path();
        let original = Listener::bind(&io, &descriptor).unwrap();
        let moved = directory.path().join("original.sock");
        fs::rename(path, &moved).unwrap();
        let replacement = Listener::bind(&io, &descriptor).unwrap();

        drop(original);
        assert!(path.exists());
        drop(replacement);
        assert!(!path.exists());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn dropping_native_listener_preserves_socket_when_parent_is_replaced() {
        let fixture_root = secure_tempdir_in_tmp();
        let registry = fixture_root.path().join("monitor");
        let owner = MonitorIo::new_native().current_owner().unwrap();
        fs::DirBuilder::new().mode(0o700).create(&registry).unwrap();
        secure_directory(&registry);
        let directory = crate::discovery::Directory::open(&MonitorIo::new_native(), &registry, &owner).unwrap();
        let descriptor = crate::testing::Directory::new().descriptor();
        let mut descriptor = descriptor;
        descriptor.endpoint =
            crate::monitor::MonitorEndpoint::for_instance(directory.path(), &owner, descriptor.process_id, descriptor.instance_id);
        descriptor.owner = owner;
        let io = MonitorIo::new_native();
        let listener = Listener::bind(&io, &descriptor).unwrap();
        let path = descriptor.endpoint.path();
        let moved = registry.with_extension("moved");
        fs::rename(&registry, &moved).unwrap();
        let _replacement = UnixListener::bind(&registry).unwrap();
        assert_eq!(fs::symlink_metadata(path).unwrap_err().kind(), io::ErrorKind::NotADirectory);

        drop(listener);
        assert!(registry.exists());
        assert!(moved.join(path.file_name().unwrap()).exists());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_descriptor_and_socket_setup_preserve_bad_path_causes() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let io = MonitorIo::new_native();
        let missing = directory.path().join("missing");
        let path = missing.join("monitor");
        assert!(matches!(
            descriptor.write_file(&io, &path),
            Err(Error::Registry { source, .. }) if source.kind() == io::ErrorKind::NotFound
        ));
        assert!(matches!(
            MonitorDescriptor::read_file(&io, &path),
            Err(Error::Registry { source, .. }) if source.kind() == io::ErrorKind::NotFound
        ));
        let wrong_owner = MonitorOwner::UnixUser(!0);
        let Error::Registry { source, .. } = crate::discovery::Directory::open(&io, directory.path(), &wrong_owner).unwrap_err() else {
            panic!("wrong directory owner must produce a registry error");
        };
        assert_eq!(source.to_string(), "monitor directory must be owned by its user with mode 0700");

        let mut bad = descriptor.clone();
        bad.endpoint = crate::monitor::MonitorEndpoint::UnixSocket(PathBuf::from("/"));
        assert_eq!(unix::bind_error(&bad).to_string(), "socket needs a directory");
        bad.endpoint = crate::monitor::MonitorEndpoint::UnixSocket(path);
        assert_eq!(unix::bind_error(&bad).kind(), io::ErrorKind::NotFound);
        let listener = Listener::bind(&io, &descriptor).unwrap();
        assert_eq!(Listener::bind(&io, &descriptor).unwrap_err().kind(), io::ErrorKind::AddrInUse);
        drop(listener);
        assert_eq!(
            Connection::connect(&io, &descriptor, Duration::from_secs(1)).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_listener_bind_propagates_identity_and_permission_failures() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let error = unix::bind_identity_failure(&descriptor);
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        fs::remove_file(descriptor.endpoint.path()).unwrap();

        let descriptor = directory.descriptor();
        let error = unix::bind_permission_failure(&descriptor);
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!descriptor.endpoint.path().exists());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_directory_open_rejects_redirection_and_descriptor_inheritance() {
        let directory = crate::testing::Directory::new();
        let owner = directory.descriptor().owner;
        let io = MonitorIo::new_native();
        let parent = directory.path().parent().unwrap();
        let link = parent.join("directory-link-2");
        std::os::unix::fs::symlink(directory.path(), &link).unwrap();
        let Error::Registry { path, source } = crate::discovery::Directory::open(&io, &link, &owner).unwrap_err() else {
            panic!("directory symlink must produce a registry error");
        };
        assert_eq!(path, link);
        assert!(
            source.raw_os_error() == Some(libc::ELOOP) || source.kind() == io::ErrorKind::NotADirectory,
            "expected symlink rejection (ELOOP or NotADirectory), got {source:?}"
        );
        let file = parent.join("file-2");
        fs::write(&file, []).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        crate::discovery::Directory::open(&io, &file, &owner).unwrap_err();

        let file = unix::create_descriptor(&directory.path().join("flags.monitor"), &owner).unwrap();
        // SAFETY: the open descriptor is live and F_GETFD has no pointer argument.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0);
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_descriptors_reject_wrong_parent_permissions() {
        let directory = crate::testing::Directory::new();
        let descriptor = directory.descriptor();
        let path = directory.path().join("parent-check.monitor");
        descriptor.write_file(&MonitorIo::new_native(), &path).unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let error = MonitorDescriptor::read_file(&MonitorIo::new_native(), &path).unwrap_err();
        let Error::Registry { source, .. } = error else {
            panic!("descriptor parent permission failure must retain registry context");
        };
        assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_runtime_and_temporary_directories_keep_security_boundaries() {
        let owner = MonitorIo::new_native().current_owner().unwrap();
        let runtime = secure_tempdir_in_tmp();
        let temporary_root = fs::canonicalize("/tmp").unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        for use_runtime in [true, false] {
            let directory = unix::current_directory(use_runtime.then_some(runtime.path()), Path::new("/tmp"), &owner).unwrap();
            if use_runtime {
                assert_eq!(directory.path(), runtime.path().join("seismograph"));
                assert!(!directory.is_temporary());
                let path = directory.path().to_owned();
                drop(directory);
                assert!(path.exists());
            } else {
                assert!(directory.is_temporary());
                let path = directory.path().to_owned();
                assert_eq!(path.parent(), Some(temporary_root.as_path()));
                drop(directory);
                assert!(!path.exists());
            }
        }

        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o777)).unwrap();
        let fallback = unix::current_directory(Some(runtime.path()), Path::new("/tmp"), &owner).unwrap();
        assert!(fallback.is_temporary());
        assert_ne!(fallback.path(), runtime.path().join("seismograph"));
        assert_eq!(runtime.path().metadata().unwrap().mode() & 0o777, 0o777);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn missing_runtime_gets_distinct_private_temporary_registries() {
        let owner = MonitorIo::new_native().current_owner().unwrap();
        let first = unix::current_directory(None, Path::new("/tmp"), &owner).unwrap();
        let second = unix::current_directory(Some(Path::new("relative")), Path::new("/tmp"), &owner).unwrap();
        assert_ne!(first.path(), second.path());
        assert_eq!(first.path().metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(second.path().metadata().unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn fallback_registry_paths_are_temporary_and_self_cleaning() {
        let owner = MonitorIo::new_native().current_owner().unwrap();

        let direct = unix::fallback_directory(&owner).unwrap();
        let direct_path = direct.path().to_owned();
        assert!(direct.is_temporary());
        assert!(direct_path.exists());
        drop(direct);
        assert!(!direct_path.exists());

        let selected = unix::current_directory_without_runtime(&owner).unwrap();
        let selected_path = selected.path().to_owned();
        assert!(selected.is_temporary());
        assert!(selected_path.exists());
        drop(selected);
        assert!(!selected_path.exists());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn unusable_runtime_paths_fall_back_without_weakening_permissions() {
        let parent = secure_tempdir_in_tmp();
        let runtime = parent.path().join("long-runtime-name-".repeat(8));
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let owner = MonitorIo::new_native().current_owner().unwrap();
        let directory = unix::current_directory(Some(&runtime), Path::new("/tmp"), &owner).unwrap();
        assert!(directory.is_temporary());
        assert_eq!(runtime.metadata().unwrap().mode() & 0o777, 0o700);
        assert!(!runtime.join("seismograph").exists());

        let runtime = parent.path().join(std::ffi::OsString::from_vec(b"runtime-\xff".to_vec()));
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let error = unix::runtime_directory(&runtime, &owner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "runtime directory cannot be represented in a monitor descriptor");
        let directory = unix::current_directory(Some(&runtime), Path::new("/tmp"), &owner).unwrap();
        assert!(directory.is_temporary());
        assert!(!runtime.join("seismograph").exists());
        assert_eq!(runtime.metadata().unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_discovery_rejects_untrusted_temporary_roots() {
        let temporary = secure_tempdir_in_tmp();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let error = unix::current_directory(None, temporary.path(), &MonitorIo::new_native().current_owner().unwrap()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "shared temporary directory must be root-owned and sticky");
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn temporary_registry_reports_setup_errors_without_using_the_directory() {
        let fixture = secure_tempdir_in_tmp();
        let owner = MonitorIo::new_native().current_owner().unwrap();
        let root = fixture.path();
        let error = unix::temporary_directory(&root.join("missing"), &owner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let file = tempfile::NamedTempFile::new_in(root).unwrap();
        let error = unix::temporary_directory(file.path(), &owner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
        let error = unix::temporary_directory_with(
            root,
            &owner,
            |_| Err(io::ErrorKind::PermissionDenied.into()),
            |_, _| panic!("unavailable root metadata must stop directory creation"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let error =
            unix::temporary_directory_with(root, &owner, |_| Ok((0, 0o1777)), |_, _| Err(io::ErrorKind::StorageFull.into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        let error = unix::temporary_directory_with(
            root,
            &MonitorOwner::UnixUser(!0),
            |_| Ok((0, 0o1777)),
            |root, _| tempfile::tempdir_in(root),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn native_socket_table_open_and_read_errors_are_reported() {
        let temporary = secure_tempdir_in_tmp();
        let mut scan = unix::NativeDiscovery::default();
        scan.socket_table(&temporary.path().join("missing"), 0);
        let invalid = temporary.path().join("invalid");
        fs::write(&invalid, b"\xff\n").unwrap();
        secure_file(&invalid);
        scan.socket_table(&invalid, 0);
        let (_, errors) = scan.into_parts();
        assert_eq!(
            errors.into_iter().map(|error| error.kind()).collect::<Vec<_>>(),
            [io::ErrorKind::NotFound, io::ErrorKind::InvalidData]
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn runtime_and_temporary_scans_keep_valid_users_and_report_broken_roots() {
        let temporary = secure_tempdir_in_tmp();
        let root = temporary.path().join("runtime");
        let owner = MonitorIo::new_native().current_owner().unwrap();
        let MonitorOwner::UnixUser(uid) = owner else {
            panic!("Unix native I/O must return a Unix owner");
        };
        let registry = root.join(uid.to_string()).join("seismograph");
        create_secure_dir_all(&registry).unwrap();
        create_secure_dir_all(&root.join("unrelated").join("seismograph")).unwrap();
        let mut scan = unix::NativeDiscovery::default();
        scan.runtime_users(&root, uid);
        let (paths, errors) = scan.into_parts();
        assert_eq!(paths, BTreeMap::from([(registry.clone(), MonitorOwner::UnixUser(uid))]));
        assert!(errors.is_empty());

        let mut scan = unix::NativeDiscovery::default();
        scan.runtime_users(&root, 0);
        assert!(scan.into_parts().0.contains_key(&registry));
        let foreign = uid.wrapping_add(1);
        let mut scan = unix::NativeDiscovery::default();
        scan.runtime_users(&root, foreign);
        assert!(scan.into_parts().0.is_empty());

        let mut scan = unix::NativeDiscovery::default();
        scan.add_directory(registry, foreign);
        assert!(scan.into_parts().0.is_empty());
        let mut scan = unix::NativeDiscovery::default();
        scan.add_directory(root.join("missing"), uid);
        assert!(scan.into_parts().1.is_empty());

        let private = temporary.path().join(format!("seismograph-{uid}-fixture"));
        fs::create_dir(&private).unwrap();
        secure_directory(&private);
        let private = fs::canonicalize(private).unwrap();
        fs::create_dir(temporary.path().join("seismograph-no-user-fixture")).unwrap();
        secure_directory(&temporary.path().join("seismograph-no-user-fixture"));
        fs::create_dir(temporary.path().join(format!("seismograph-{uid}-"))).unwrap();
        secure_directory(&temporary.path().join(format!("seismograph-{uid}-")));
        fs::write(temporary.path().join(format!("seismograph-{uid}-not-a-directory")), []).unwrap();
        secure_file(&temporary.path().join(format!("seismograph-{uid}-not-a-directory")));
        let mut scan = unix::NativeDiscovery::default();
        scan.temporary(temporary.path(), uid);
        let (paths, errors) = scan.into_parts();
        assert_eq!(paths, BTreeMap::from([(private, MonitorOwner::UnixUser(uid))]));
        assert!(errors.is_empty());
        let mut scan = unix::NativeDiscovery::default();
        scan.temporary(temporary.path(), foreign);
        assert!(scan.into_parts().0.is_empty());

        let mut scan = unix::NativeDiscovery::default();
        scan.runtime_users(&root.join("missing"), uid);
        assert!(scan.into_parts().1.is_empty());
        let file = temporary.path().join("file");
        fs::write(&file, []).unwrap();
        secure_file(&file);
        let mut scan = unix::NativeDiscovery::default();
        scan.runtime_users(&file, uid);
        scan.temporary(&file, uid);
        scan.add_directory(file.join("child"), uid);
        let (_, errors) = scan.into_parts();
        assert_eq!(errors.len(), 3);
        assert!(errors.into_iter().all(|error| error.kind() == io::ErrorKind::NotADirectory));
    }

    #[test]
    #[cfg_attr(miri, ignore = "native filesystem and sockets require unsupported OS access under Miri")]
    fn discovery_combines_fixture_roots_and_preserves_scan_errors() {
        let fixture = secure_tempdir_in_tmp();
        let owner = MonitorIo::new_native().current_owner().unwrap();
        let MonitorOwner::UnixUser(uid) = owner else {
            panic!("Unix native I/O must return a Unix owner");
        };
        let runtime = fixture.path().join("xdg-runtime");
        let runtime_users = fixture.path().join("runtime-users");
        let temporary = fixture.path().join("temporary");
        let explicit = runtime.join("seismograph");
        let conventional = runtime_users.join(uid.to_string()).join("seismograph");
        let fallback = temporary.join(format!("seismograph-{uid}-fixture"));

        for path in [&explicit, &conventional, &fallback] {
            create_secure_dir_all(path).unwrap();
        }
        let fallback = fs::canonicalize(fallback).unwrap();
        let unrelated = runtime_users.join(uid.wrapping_add(1).to_string());
        fs::write(&unrelated, []).unwrap();
        secure_file(&unrelated);

        #[cfg(target_os = "linux")]
        let (socket_table, socket_registry) = {
            let socket_table = fixture.path().join("socket-table");
            let socket_registry = fixture.path().join("custom").join("seismograph");
            create_secure_dir_all(&socket_registry).unwrap();
            let line = format!(
                "0000: 2 0 10000 1 01 1234 {}/42-01010101010101010101010101010101.sock\n",
                socket_registry.display()
            );
            let mut rows = b"\xff\n".to_vec();
            rows.extend_from_slice(line.as_bytes());
            fs::write(&socket_table, rows).unwrap();
            secure_file(&socket_table);
            (socket_table, socket_registry)
        };

        for (caller, runtime_root) in [(uid, Some(runtime.as_path())), (0, Some(runtime.as_path())), (uid, None)] {
            let entries = unix::registries(
                caller,
                runtime_root,
                &runtime_users,
                &temporary,
                #[cfg(target_os = "linux")]
                &socket_table,
            );
            let (directories, errors): (Vec<_>, Vec<_>) = entries.into_iter().partition(Result::is_ok);
            let directories = directories.into_iter().map(|entry| entry.unwrap()).collect::<BTreeMap<_, _>>();
            let mut expected = BTreeMap::from([
                (conventional.clone(), MonitorOwner::UnixUser(uid)),
                (fallback.clone(), MonitorOwner::UnixUser(uid)),
                #[cfg(target_os = "linux")]
                (socket_registry.clone(), MonitorOwner::UnixUser(uid)),
            ]);
            if runtime_root.is_some() {
                expected.insert(explicit.clone(), MonitorOwner::UnixUser(uid));
            }
            assert_eq!(directories, expected);
            let mut expected_errors = Vec::new();
            if caller == 0 {
                expected_errors.push(io::ErrorKind::NotADirectory);
            }
            #[cfg(target_os = "linux")]
            expected_errors.push(io::ErrorKind::InvalidData);
            assert_eq!(
                errors.into_iter().map(|error| error.unwrap_err().kind()).collect::<Vec<_>>(),
                expected_errors
            );
        }
        #[cfg(target_os = "linux")]
        {
            let mut scan = unix::NativeDiscovery::default();
            scan.socket_table(&socket_table, uid.wrapping_add(1));
            let (paths, errors) = scan.into_parts();
            assert!(paths.is_empty());
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].kind(), io::ErrorKind::InvalidData);
        }
    }
}
