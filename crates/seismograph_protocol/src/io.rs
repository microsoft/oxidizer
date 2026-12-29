// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Instance-scoped monitor I/O, including identity, time, and persistence.
//!
//! [`MonitorIo::new_native`] uses the host OS. With `test-util`,
//! `MonitorIo::new_mocked` returns an isolated in-memory implementation and its
//! controller. Clones share that instance, never process-global test overrides.
//! Mocked capabilities cannot be constructed without test support.
//!
//! Pass the same capability to discovery and transport operations. Returned
//! directories, listeners, and connections retain a clone; methods on those
//! objects do not need another I/O argument.
//!
//! ```
//! # fn main() {
//! # #[cfg(feature = "test-util")] {
//! # (|| {
//! use seismograph_protocol::discovery::Directory;
//! use seismograph_protocol::io::MonitorIo;
//!
//! // A fresh mocked registry starts empty until a monitor registers through the same `io`.
//! let (io, _) = MonitorIo::new_mocked();
//! let directory = Directory::current(&io)?;
//! for descriptor in directory.descriptors()? {
//!     let descriptor = descriptor?;
//!     println!("{}: {}", descriptor.owner, descriptor.endpoint);
//! }
//! # Ok::<(), seismograph_protocol::Error>(())
//! # })().unwrap();
//! # }
//! # }
//! ```
//!
//! # Mocked I/O
//!
//! Enable the public `test-util` feature on a dev-dependency:
//!
//! ```toml
//! [dev-dependencies]
//! seismograph_protocol = { version = "0.2", features = ["test-util"] }
//! ```
//!
//! With `test-util`, identity, entropy, files, byte streams, and both
//! clocks are isolated from the host. Native tests are still needed to verify
//! actual operating-system permissions.
//!
//! ```
//! # #[cfg(feature = "test-util")]
//! # {
//! use seismograph_protocol::io::{IoOperation, MonitorIo};
//!
//! let (io, control) = MonitorIo::new_mocked();
//! control.fail_next(
//!     IoOperation::CurrentExe,
//!     std::io::ErrorKind::PermissionDenied.into(),
//! );
//! assert_eq!(
//!     io.current_exe().unwrap_err().kind(),
//!     std::io::ErrorKind::PermissionDenied
//! );
//! control.advance_time(std::time::Duration::from_secs(3));
//! assert_eq!(
//!     io.system_time(),
//!     std::time::UNIX_EPOCH + std::time::Duration::from_secs(3)
//! );
//! # }
//! ```

#[cfg(any(test, feature = "test-util"))]
pub(crate) mod mock;
mod operation;

use std::fs::{self, File};
use std::io::{self as std_io, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[cfg(any(test, feature = "test-util"))]
#[doc(inline)]
pub use mock::MonitorIoControl;
#[cfg(not(any(test, feature = "test-util")))]
pub(crate) use operation::IoOperation;
#[cfg(any(test, feature = "test-util"))]
#[doc(inline)]
pub use operation::IoOperation;

use crate::discovery::Directory;
use crate::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint, MonitorOwner};
use crate::{Error, platform};

#[cfg_attr(all(coverage_nightly, windows), coverage(off))] // Windows OS entropy depends on the native platform source.
// #[gamma::skip(fn_value.ok, reason = "thin OS entropy adapter; asserting on uncontrolled random bytes is disallowed, and instance_id_with deterministically tests byte filling and error forwarding")]
fn native_entropy(bytes: &mut [u8]) -> std_io::Result<()> {
    getrandom::fill(bytes).map_err(std_io::Error::other)
}

fn instance_id_with(fill: impl FnOnce(&mut [u8]) -> std_io::Result<()>) -> Result<InstanceId, Error> {
    let mut bytes = [0; 16];
    fill(&mut bytes).map_err(Error::Io)?;
    Ok(InstanceId::from_bytes(bytes))
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn native_registry_directory(owner: &MonitorOwner, root: Option<&Path>) -> std_io::Result<platform::RegistryDirectory> {
    native_registry_directory_with(owner, root, platform::current_directory)
}

fn native_registry_directory_with(
    owner: &MonitorOwner,
    root: Option<&Path>,
    current: impl FnOnce(&MonitorOwner) -> std_io::Result<platform::RegistryDirectory>,
) -> std_io::Result<platform::RegistryDirectory> {
    match scoped_root(root)? {
        Some(root) => platform::current_directory_in(root, owner),
        None => current(owner),
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn native_registry_directories(root: Option<&Path>) -> std_io::Result<platform::DirectoryEntries> {
    native_registry_directories_with(root, platform::current_owner, platform::registry_directories)
}

fn native_registry_directories_with(
    root: Option<&Path>,
    owner: impl FnOnce() -> std_io::Result<MonitorOwner>,
    discover: impl FnOnce() -> std_io::Result<platform::DirectoryEntries>,
) -> std_io::Result<platform::DirectoryEntries> {
    if let Some(root) = scoped_root(root)? {
        return platform::registry_directories_in(root, &owner()?);
    }
    discover()
}

/// Rejects relative scoped roots before either native registry path is accessed.
fn scoped_root(root: Option<&Path>) -> std_io::Result<Option<&Path>> {
    if root.is_some_and(|root| !root.is_absolute()) {
        return Err(std_io::Error::new(
            std_io::ErrorKind::InvalidInput,
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "Relative scoped roots are rejected with InvalidInput; the exact diagnostic wording is not part of the API contract.")]
            "scoped registry root must be absolute",
        ));
    }
    Ok(root)
}

/// Cloneable monitor I/O capability. Construction performs no registry setup.
///
/// This concrete type supplies built-in native and mocked implementations,
/// not a trait for implementing custom backends. The public `test-util` feature
/// enables `new_mocked` and its controller; native I/O is always available.
#[derive(Clone, Debug)]
pub struct MonitorIo {
    core: Core,
}

#[derive(Clone, Debug)]
enum Core {
    Native(Option<PathBuf>),
    #[cfg(any(test, feature = "test-util"))]
    Mocked(mock::Runtime),
}

// The all-features configuration covers these native and mocked operations.
// Suppress duplicate native counters when test-util is disabled.
#[cfg_attr(all(coverage_nightly, not(feature = "test-util")), coverage(off))]
impl MonitorIo {
    /// Creates an I/O capability backed by the host operating system.
    #[must_use]
    pub const fn new_native() -> Self {
        Self { core: Core::Native(None) }
    }

    /// Creates native I/O scoped to an owned registry root.
    ///
    /// This test capability never changes process environment. Registry creation
    /// and validation use the same platform security checks as host-native I/O.
    /// `root` must be an existing, writable, absolute base directory that remains
    /// alive for the capability's lifetime. Registry setup creates platform
    /// child directories beneath the base and never falls back to a host registry.
    ///
    /// On Unix, the caller must own the base directory, keep it private (for
    /// example, mode `0700`), and choose a path short enough for the generated
    /// socket pathname.
    #[cfg(any(test, feature = "test-util"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "test-util")))]
    #[must_use]
    pub fn new_native_in(root: PathBuf) -> Self {
        Self {
            core: Core::Native(Some(root)),
        }
    }

    /// Reports whether native discovery is constrained to a caller-supplied root.
    #[cfg(unix)]
    pub(crate) fn is_scoped_native(&self) -> bool {
        matches!(&self.core, Core::Native(Some(_)))
    }

    /// Creates an isolated in-memory registry, transport, and controlled clock.
    ///
    /// The fixture starts as an ordinary user with a writable virtual current
    /// directory. Monitor startup creates its private registry automatically.
    /// Nothing is created
    /// on the host filesystem.
    ///
    /// Available with the **`test-util`** feature. Clones of the returned
    /// capability share the controller; separate calls create independent
    /// instances. Wall-clock time starts at [`std::time::UNIX_EPOCH`] and only
    /// [`MonitorIoControl::advance_time`] advances either mocked clock.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "test-util")]
    /// # {
    /// use seismograph_protocol::io::{IoOperation, MonitorIo};
    ///
    /// let (io, control) = MonitorIo::new_mocked();
    /// control.fail_next(
    ///     IoOperation::CurrentExe,
    ///     std::io::ErrorKind::PermissionDenied.into(),
    /// );
    /// assert_eq!(
    ///     io.current_exe().unwrap_err().kind(),
    ///     std::io::ErrorKind::PermissionDenied
    /// );
    /// assert!(!io.current_exe()?.as_os_str().is_empty());
    /// # }
    /// # Ok::<(), std::io::Error>(())
    /// ```
    #[cfg(any(test, feature = "test-util"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "test-util")))]
    #[must_use]
    pub fn new_mocked() -> (Self, MonitorIoControl) {
        let runtime = mock::Runtime::new();
        let control = MonitorIoControl::new(runtime.clone());
        (
            Self {
                core: Core::Mocked(runtime),
            },
            control,
        )
    }

    /// Returns the current OS user, or the identity of the mocked instance.
    ///
    /// # Errors
    ///
    /// Returns an identity-query failure.
    pub fn current_owner(&self) -> std_io::Result<MonitorOwner> {
        self.checkpoint(IoOperation::CurrentOwner)?;
        match &self.core {
            Core::Native(_) => platform::current_owner(),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => Ok(runtime.owner()),
        }
    }

    /// Returns the current process identifier.
    #[must_use]
    pub fn process_id(&self) -> u32 {
        self.record(IoOperation::ProcessId);
        match &self.core {
            Core::Native(_) => std::process::id(),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.process_id(),
        }
    }

    /// Returns the executable path used for the default application name.
    ///
    /// # Errors
    ///
    /// Returns an executable-path lookup failure.
    pub fn current_exe(&self) -> std_io::Result<PathBuf> {
        self.checkpoint(IoOperation::CurrentExe)?;
        match &self.core {
            Core::Native(_) => std::env::current_exe(),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => Ok(runtime.executable()),
        }
    }

    /// Generates a process-instance identity. This is not an access credential.
    ///
    /// # Errors
    ///
    /// Returns an entropy-source failure.
    pub fn instance_id(&self) -> Result<InstanceId, Error> {
        self.checkpoint(IoOperation::InstanceId).map_err(Error::Io)?;
        match &self.core {
            Core::Native(_) => {
                // #[gamma::skip(literal.int_increment, reason = "getrandom fills all sixteen bytes or returns an error before the instance ID is constructed")]
                instance_id_with(native_entropy)
            }
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => Ok(runtime.instance_id()),
        }
    }

    /// Reads monotonic time from this I/O instance.
    #[must_use]
    pub fn instant(&self) -> Instant {
        self.record(IoOperation::Instant);
        match &self.core {
            Core::Native(_) => Instant::now(),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.instant(),
        }
    }

    /// Reads wall-clock time from this I/O instance.
    #[must_use]
    pub fn system_time(&self) -> SystemTime {
        self.record(IoOperation::SystemTime);
        match &self.core {
            Core::Native(_) => SystemTime::now(),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.system_time(),
        }
    }

    /// Waits before retrying. Mocked waits yield execution without advancing the
    /// clock; only the controller advances mocked time.
    pub fn wait(&self, duration: Duration) {
        self.wait_with(duration, |duration| match &self.core {
            Core::Native(_) => std::thread::sleep(duration),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.wait(),
        });
    }

    fn wait_with(&self, duration: Duration, handoff: impl FnOnce(Duration)) {
        self.record(IoOperation::Wait);
        handoff(duration);
    }

    /// Publishes a descriptor by writing an exclusive temporary file and
    /// atomically renaming it inside the verified directory.
    ///
    /// # Errors
    ///
    /// Returns a descriptor, filesystem, or cleanup failure. A directory from a
    /// different I/O instance is rejected.
    pub fn publish_descriptor(&self, directory: &Directory, descriptor: &MonitorDescriptor) -> Result<PathBuf, Error> {
        if !self.same_instance(directory.io()) || directory.owner() != &descriptor.owner {
            return Err(registry_error(
                directory.path(),
                std_io::Error::new(
                    std_io::ErrorKind::PermissionDenied,
                    "descriptor and directory must belong to the same I/O instance and owner",
                ),
            ));
        }
        if descriptor.endpoint
            != MonitorEndpoint::for_instance(directory.path(), &descriptor.owner, descriptor.process_id, descriptor.instance_id)
        {
            return Err(Error::InvalidDescriptor);
        }
        let path = directory.path().join(descriptor.file_name());
        let temporary = path.with_extension("monitor.tmp");
        descriptor.write_file(self, &temporary)?;
        if let Err(source) = self.rename_descriptor(&temporary, &path) {
            return Err(self.cleanup_descriptor(&temporary, registry_error(&path, source)));
        }
        Ok(path)
    }

    pub(crate) fn cleanup_descriptor(&self, path: &Path, failure: Error) -> Error {
        match self.remove_descriptor(path) {
            Ok(()) => failure,
            Err(Error::Registry { source, .. }) if source.kind() == std_io::ErrorKind::NotFound => failure,
            Err(cleanup) => registry_error(path, std_io::Error::other(DescriptorCleanup { failure, cleanup })),
        }
    }

    /// Removes one descriptor without recursively removing its directory.
    ///
    /// # Errors
    ///
    /// Returns a removal failure, including `NotFound` for a missing entry.
    pub fn remove_descriptor(&self, path: &Path) -> Result<(), Error> {
        self.checkpoint(IoOperation::RemoveDescriptor)
            .map_err(|source| registry_error(path, source))?;
        match &self.core {
            Core::Native(_) => fs::remove_file(path),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.remove_file(path),
        }
        .map_err(|source| registry_error(path, source))
    }

    /// Saves encoded snapshot bytes.
    ///
    /// # Errors
    ///
    /// Returns an opening or writing failure.
    pub fn write_snapshot(&self, path: &Path, bytes: &[u8]) -> std_io::Result<()> {
        self.checkpoint(IoOperation::WriteSnapshot)?;
        match &self.core {
            Core::Native(_) => fs::write(path, bytes),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.write_snapshot(path, bytes),
        }
    }

    #[cfg_attr(
        not(any(test, feature = "test-util")),
        expect(
            clippy::unnecessary_wraps,
            reason = "native checkpoints are no-ops; mocked checkpoints inject I/O errors"
        )
    )]
    pub(crate) fn checkpoint(&self, operation: IoOperation) -> std_io::Result<()> {
        match (&self.core, operation) {
            (Core::Native(_), _) => Ok(()),
            #[cfg(any(test, feature = "test-util"))]
            (Core::Mocked(runtime), operation) => runtime.checkpoint(operation),
        }
    }

    fn record(&self, operation: IoOperation) {
        match (&self.core, operation) {
            (Core::Native(_), _) => {}
            #[cfg(any(test, feature = "test-util"))]
            (Core::Mocked(runtime), operation) => runtime.record(operation),
        }
    }

    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        match (&self.core, &other.core) {
            (Core::Native(left), Core::Native(right)) => left == right,
            #[cfg(any(test, feature = "test-util"))]
            (Core::Mocked(left), Core::Mocked(right)) => left.same_instance(right),
            #[cfg(any(test, feature = "test-util"))]
            _ => false,
        }
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn mocked(&self) -> Option<&mock::Runtime> {
        match &self.core {
            Core::Native(_) => None,
            Core::Mocked(runtime) => Some(runtime),
        }
    }

    pub(crate) fn current_directory(&self, owner: &MonitorOwner) -> std_io::Result<(PathBuf, DirectoryGuard)> {
        let root = match &self.core {
            Core::Native(root) => root.as_deref(),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(_) => None,
        };
        self.create_registry(owner, |owner| native_registry_directory(owner, root))
    }

    pub(crate) fn create_registry(
        &self,
        owner: &MonitorOwner,
        native: impl FnOnce(&MonitorOwner) -> std_io::Result<platform::RegistryDirectory>,
    ) -> std_io::Result<(PathBuf, DirectoryGuard)> {
        self.checkpoint(IoOperation::CreateDirectory)?;
        match &self.core {
            Core::Native(_) => native(owner).map(DirectoryGuard::current),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.current_directory(owner).map(|path| (path, DirectoryGuard::Mocked)),
        }
    }

    pub(crate) fn registry_directories(&self) -> std_io::Result<platform::DirectoryEntries> {
        self.checkpoint(IoOperation::DiscoverDirectories)?;
        match &self.core {
            Core::Native(root) => native_registry_directories(root.as_deref()),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => Ok(runtime.registry_directories()),
        }
    }

    pub(crate) fn open_directory(&self, path: &Path, owner: &MonitorOwner) -> std_io::Result<DirectoryGuard> {
        self.checkpoint(IoOperation::OpenDirectory)?;
        match &self.core {
            Core::Native(_) => platform::open_directory(path, owner).map(|file| DirectoryGuard::Native {
                _file: file,
                _temporary: TemporaryDirectory(None),
            }),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.open_directory(path, Some(owner)).map(|()| DirectoryGuard::Mocked),
        }
    }

    pub(crate) fn entries(&self, path: &Path) -> std_io::Result<Vec<std_io::Result<PathBuf>>> {
        self.checkpoint(IoOperation::Enumerate)?;
        match &self.core {
            Core::Native(_) => {
                #[cfg(windows)]
                {
                    platform::directory_entries(path)
                }
                #[cfg(unix)]
                {
                    Ok(fs::read_dir(path)?.map(|entry| entry.map(|entry| entry.path())).collect())
                }
            }
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.entries(path),
        }
    }

    pub(crate) fn create_descriptor(&self, path: &Path, owner: &MonitorOwner) -> std_io::Result<DescriptorFile> {
        self.checkpoint(IoOperation::CreateDescriptor)?;
        match &self.core {
            Core::Native(_) => platform::create_descriptor(path, owner).map(DescriptorFile::Native),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.create_file(path, owner).map(DescriptorFile::Mocked),
        }
    }

    pub(crate) fn read_descriptor(&self, path: &Path) -> std_io::Result<(DescriptorFile, MonitorOwner)> {
        self.checkpoint(IoOperation::ReadDescriptor)?;
        match &self.core {
            Core::Native(_) => platform::read_descriptor(path).map(|(file, owner)| (DescriptorFile::Native(file), owner)),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.read_file(path).map(|(file, owner)| (DescriptorFile::Mocked(file), owner)),
        }
    }

    fn rename_descriptor(&self, from: &Path, to: &Path) -> std_io::Result<()> {
        self.checkpoint(IoOperation::PublishDescriptor)?;
        match &self.core {
            Core::Native(_) => fs::rename(from, to),
            #[cfg(any(test, feature = "test-util"))]
            Core::Mocked(runtime) => runtime.rename_file(from, to),
        }
    }
}

#[derive(Debug)]
pub(crate) enum DirectoryGuard {
    Native {
        _file: File,
        _temporary: TemporaryDirectory,
    },
    #[cfg(any(test, feature = "test-util"))]
    Mocked,
}

impl DirectoryGuard {
    pub(crate) fn current(directory: platform::RegistryDirectory) -> (PathBuf, Self) {
        let guard = Self::Native {
            _file: directory.file,
            _temporary: TemporaryDirectory(directory.temporary),
        };
        (directory.path, guard)
    }

    #[cfg(unix)]
    pub(crate) fn is_native_persistent(&self) -> bool {
        matches!(
            self,
            Self::Native {
                _temporary: TemporaryDirectory(None),
                ..
            }
        )
    }
}

#[derive(Debug)]
pub(crate) struct TemporaryDirectory<D: DirectoryCleanup = tempfile::TempDir>(Option<D>);

impl<D: DirectoryCleanup> TemporaryDirectory<D> {
    /// Retains a native directory owner for cleanup by its guard.
    #[cfg(test)]
    pub(crate) const fn from_owned(directory: D) -> Self {
        Self(Some(directory))
    }
}

pub(crate) trait DirectoryCleanup {
    fn close(self) -> std_io::Result<()>;
    fn report_failure(error: std_io::Error);
}

impl DirectoryCleanup for tempfile::TempDir {
    // #[gamma::skip(fn_value.ok, reason = "native adapter: a valid TempDir and an observable explicit-close failure require filesystem resources; DirectoryCleanup ownership, close ordering, and error reporting are tested with injected directory owners, not claimed as coverage of this OS leaf")]
    fn close(self) -> std_io::Result<()> {
        self.close()
    }

    fn report_failure(error: std_io::Error) {
        let report: fn(&std_io::Error) = report_directory_cleanup_failure;
        #[cfg(test)]
        let report = TEST_CLEANUP_REPORT.get().unwrap_or(report);
        report(&error);
    }
}

// #[gamma::skip(fn_value.unit, reason = "native diagnostic sink: this leaf writes to process stderr; injected DirectoryCleanup reporters test failure routing without redirecting process-wide stderr or spawning a process")]
fn report_directory_cleanup_failure(error: &std_io::Error) {
    eprintln!("seismograph: failed to remove temporary monitor registry: {error}");
}

#[cfg(test)]
thread_local! {
    static TEST_CLEANUP_REPORT: std::cell::Cell<Option<fn(&std_io::Error)>> = const { std::cell::Cell::new(None) };
}

impl<D: DirectoryCleanup> Drop for TemporaryDirectory<D> {
    fn drop(&mut self) {
        if let Some(directory) = self.0.take()
            && let Err(error) = directory.close()
        {
            D::report_failure(error);
        }
    }
}

pub(crate) enum DescriptorFile {
    Native(File),
    #[cfg(any(test, feature = "test-util"))]
    Mocked(mock::DescriptorFile),
}

// The all-features configuration covers both descriptor-file backends.
#[cfg_attr(all(coverage_nightly, not(feature = "test-util")), coverage(off))]
impl Read for DescriptorFile {
    fn read(&mut self, buf: &mut [u8]) -> std_io::Result<usize> {
        match self {
            Self::Native(file) => file.read(buf),
            #[cfg(any(test, feature = "test-util"))]
            Self::Mocked(file) => file.read(buf),
        }
    }
}

// The all-features configuration covers both descriptor-file backends.
#[cfg_attr(all(coverage_nightly, not(feature = "test-util")), coverage(off))]
impl Write for DescriptorFile {
    fn write(&mut self, buf: &[u8]) -> std_io::Result<usize> {
        match self {
            Self::Native(file) => file.write(buf),
            #[cfg(any(test, feature = "test-util"))]
            Self::Mocked(file) => file.write(buf),
        }
    }

    // #[gamma::skip(fn_value.ok, reason = "std File::flush is an unbuffered no-op returning Ok, and mock::DescriptorFile::flush also unconditionally returns Ok; durability is a separate sync operation")]
    fn flush(&mut self) -> std_io::Result<()> {
        match self {
            Self::Native(file) => file.flush(),
            #[cfg(any(test, feature = "test-util"))]
            Self::Mocked(file) => file.flush(),
        }
    }
}

pub(crate) fn registry_error(path: &Path, source: std_io::Error) -> Error {
    Error::Registry {
        path: path.to_owned(),
        source,
    }
}

#[derive(Debug)]
struct DescriptorCleanup {
    failure: Error,
    cleanup: Error,
}

impl std::fmt::Display for DescriptorCleanup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}; descriptor cleanup failed: {}", self.failure, self.cleanup)
    }
}

impl std::error::Error for DescriptorCleanup {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.failure)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    #[cfg_attr(miri, ignore = "native temporary-directory cleanup requires unsupported filesystem I/O under Miri")]
    fn native_temporary_cleanup_removes_directory() {
        #[cfg(unix)]
        let temporary = {
            use std::os::unix::fs::PermissionsExt as _;

            let permissions = std::fs::Permissions::from_mode(0o700);
            let temporary = tempfile::Builder::new()
                .permissions(permissions.clone())
                .tempdir_in("/tmp")
                .unwrap();
            std::fs::set_permissions(temporary.path(), permissions).unwrap();
            temporary
        };
        #[cfg(windows)]
        let temporary = tempfile::tempdir().unwrap();

        let cleanup = tempfile::Builder::new()
            .prefix("seismograph-cleanup-")
            .tempdir_in(temporary.path())
            .unwrap();
        let path = cleanup.path().to_owned();

        drop(TemporaryDirectory::from_owned(cleanup));

        assert!(!path.exists());
    }

    #[test]
    #[cfg_attr(miri, ignore = "native temporary-directory cleanup requires unsupported filesystem I/O under Miri")]
    fn native_temporary_cleanup_preserves_replacement_files() {
        #[cfg(unix)]
        let temporary = {
            use std::os::unix::fs::PermissionsExt as _;

            let permissions = std::fs::Permissions::from_mode(0o700);
            let temporary = tempfile::Builder::new()
                .permissions(permissions.clone())
                .tempdir_in("/tmp")
                .unwrap();
            std::fs::set_permissions(temporary.path(), permissions).unwrap();
            temporary
        };
        #[cfg(windows)]
        let temporary = tempfile::tempdir().unwrap();

        let cleanup = tempfile::Builder::new()
            .prefix("seismograph-cleanup-")
            .tempdir_in(temporary.path())
            .unwrap();
        let path = cleanup.path().to_owned();
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();

        drop(TemporaryDirectory::from_owned(cleanup));

        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_directory_cleanup_report_preserves_the_error_without_stderr_io() {
        thread_local! {
            static ERRORS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        struct Restore(Option<fn(&std_io::Error)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_CLEANUP_REPORT.set(self.0);
            }
        }
        ERRORS.with_borrow_mut(Vec::clear);
        let _restore = Restore(TEST_CLEANUP_REPORT.replace(Some(|error| {
            ERRORS.with_borrow_mut(|errors| errors.push(error.to_string()));
        })));
        <tempfile::TempDir as DirectoryCleanup>::report_failure(std_io::Error::other("cleanup refused"));
        assert_eq!(ERRORS.with_borrow(Clone::clone), ["cleanup refused"]);
    }

    use super::*;

    #[test]
    fn instance_id_with_preserves_entropy_errors_and_bytes() {
        const BYTES: [u8; 16] = [3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59];
        let Error::Io(error) = instance_id_with(|bytes| {
            assert_eq!(bytes, &[0; 16]);
            Err(std_io::Error::from_raw_os_error(5))
        })
        .unwrap_err() else {
            panic!("native entropy failures must remain I/O errors");
        };
        assert_eq!(error.raw_os_error(), Some(5));

        assert_eq!(
            instance_id_with(|bytes| {
                assert_eq!(bytes, &[0; 16]);
                bytes.copy_from_slice(&BYTES);
                Ok(())
            })
            .unwrap(),
            InstanceId::from_bytes(BYTES)
        );
    }

    #[test]
    fn native_registry_directory_with_preserves_errors() {
        let error = native_registry_directory_with(&MonitorOwner::WindowsSid("in-memory-owner".into()), None, |owner| {
            assert_eq!(owner, &MonitorOwner::WindowsSid("in-memory-owner".into()));
            Err(std_io::Error::from_raw_os_error(6))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(6));
    }

    #[test]
    fn native_registry_directories_with_preserves_errors() {
        let error = native_registry_directories_with(None, || unreachable!(), || Err(std_io::Error::from_raw_os_error(7))).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(7));
    }

    #[test]
    fn scoped_native_dispatch_rejects_relative_roots_before_filesystem_access() {
        let root = Path::new("relative-scoped-root-must-not-be-created");

        let owner = MonitorOwner::WindowsSid("in-memory-owner".into());
        let creation = native_registry_directory_with(&owner, Some(root), |_| unreachable!()).unwrap_err();
        assert_eq!(creation.kind(), std_io::ErrorKind::InvalidInput);
        let discovery = native_registry_directories_with(Some(root), || unreachable!(), || unreachable!()).unwrap_err();
        assert_eq!(discovery.kind(), std_io::ErrorKind::InvalidInput);
    }

    #[test]
    fn scoped_native_discovery_propagates_owner_lookup_errors() {
        let root = if cfg!(windows) {
            Path::new(r"C:\unused")
        } else {
            Path::new("/unused")
        };
        let error = native_registry_directories_with(
            Some(root),
            || Err(std_io::Error::new(std_io::ErrorKind::PermissionDenied, "owner lookup failed")),
            || unreachable!(),
        )
        .unwrap_err();

        assert_eq!(error.kind(), std_io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn actual_temporary_directory_drop_closes_owned_resources_once_and_reports_only_cleanup_failure_without_files() {
        #[derive(Debug)]
        struct Failure(std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>);
        impl std::fmt::Display for Failure {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("injected directory cleanup failure")
            }
        }
        impl std::error::Error for Failure {}

        struct Owned {
            events: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
            failed: bool,
        }
        impl Drop for Owned {
            fn drop(&mut self) {
                self.events.lock().unwrap().push("drop");
            }
        }
        impl DirectoryCleanup for Owned {
            fn close(self) -> std_io::Result<()> {
                self.events.lock().unwrap().push("close");
                if self.failed {
                    Err(std_io::Error::other(Failure(std::sync::Arc::clone(&self.events))))
                } else {
                    Ok(())
                }
            }

            fn report_failure(error: std_io::Error) {
                assert_eq!(error.to_string(), "injected directory cleanup failure");
                let failure = error.get_ref().unwrap().downcast_ref::<Failure>().unwrap();
                failure.0.lock().unwrap().push("report");
            }
        }
        for failed in [false, true] {
            let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let directory = TemporaryDirectory(Some(Owned {
                events: std::sync::Arc::clone(&events),
                failed,
            }));
            drop(directory);
            let expected = if failed {
                &["close", "drop", "report"][..]
            } else {
                &["close", "drop"][..]
            };
            assert_eq!(*events.lock().unwrap(), expected);
        }
        drop(TemporaryDirectory::<Owned>(None));
    }

    #[test]
    fn wait_records_the_request_before_the_injected_handoff_without_advancing_time() {
        let (io, control) = MonitorIo::new_mocked();
        let before = io.instant();
        assert_eq!(control.operations(), [IoOperation::Instant]);
        let mut called = false;
        io.wait_with(Duration::from_secs(37), |duration| {
            called = true;
            assert_eq!(duration, Duration::from_secs(37));
            assert_eq!(control.operations(), [IoOperation::Instant, IoOperation::Wait]);
        });
        assert!(called);
        assert_eq!(io.instant(), before);
    }

    #[test]
    fn mocked_descriptor_flush_preserves_written_data() {
        let (io, _) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let path = directory.path().join("flush.monitor");
        let mut file = io.create_descriptor(&path, directory.owner()).unwrap();
        file.write_all(b"descriptor").unwrap();
        file.flush().unwrap();
        let (mut reader, _) = io.read_descriptor(&path).unwrap();
        let mut bytes = [0; 16];
        assert_eq!(reader.read(&mut bytes).unwrap(), 10);
        assert_eq!(&bytes[..10], b"descriptor");
        assert_eq!(reader.read(&mut bytes).unwrap(), 0);
    }

    #[test]
    fn native_capabilities_share_the_os_but_never_a_mock_registry() {
        let native = MonitorIo::new_native();
        let (mocked, _) = MonitorIo::new_mocked();
        assert!(native.same_instance(&MonitorIo::new_native()));
        assert!(!native.same_instance(&mocked));
        assert!(!mocked.same_instance(&native));
    }

    #[test]
    fn wait_and_snapshot_persistence_are_instance_scoped() {
        let (io, control) = MonitorIo::new_mocked();
        let start = io.instant();
        let wall = io.system_time();
        io.wait(Duration::from_millis(2));
        assert_eq!(io.instant(), start);
        assert_eq!(io.system_time(), wall);
        control.advance_time(Duration::from_millis(2));
        assert!(io.instant() > start);
        assert!(io.system_time() > wall);
        let path = Path::new("snapshot");
        io.write_snapshot(path, b"snapshot").unwrap();
        assert_eq!(control.file_bytes(path).unwrap(), b"snapshot");
    }

    #[test]
    fn descriptor_cleanup_ignores_absence_but_preserves_both_other_failures() {
        let (io, control) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let path = directory.path().join("missing.monitor");
        assert!(matches!(io.cleanup_descriptor(&path, Error::InvalidMessage), Error::InvalidMessage));
        control.fail_next(IoOperation::RemoveDescriptor, std_io::Error::other("cleanup refused"));
        let error = io.cleanup_descriptor(&path, Error::InvalidDescriptor);
        let Error::Registry { path: actual, source } = &error else {
            panic!("cleanup failure must retain filesystem context");
        };
        assert_eq!(actual, &path);
        assert_eq!(source.kind(), std_io::ErrorKind::Other);
        // Intentional implementation-detail check: cleanup must not mask the original descriptor failure.
        assert!(
            std::iter::successors(std::error::Error::source(&error), |source| std::error::Error::source(*source),)
                .any(|source| matches!(source.downcast_ref::<Error>(), Some(Error::InvalidDescriptor)))
        );
        assert!(error.to_string().contains("cleanup refused"));
    }
}
