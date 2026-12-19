// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;
use std::ffi::OsString;
#[cfg(target_os = "linux")]
use std::fs::File;
#[cfg(target_os = "linux")]
use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::{fs, io};

use super::{create_directory, current_user_id, directory_file, open_directory};
use crate::monitor::{InstanceId, MonitorEndpoint, MonitorOwner};
use crate::platform::{DirectoryEntries, DirectoryEntry, RegistryDirectory};

const TEMPORARY_ROOT: &str = "/tmp";

#[cfg_attr(coverage_nightly, coverage(off))] // Login-managed environment selection varies by host; runtime/fallback selection is tested below.
pub(crate) fn current_directory(owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
    current_directory_with(
        |name| std::env::var_os(name),
        |runtime, temporary| current_directory_in(runtime, temporary, owner),
        |directory| {
            eprintln!(
                "seismograph: XDG_RUNTIME_DIR unavailable; using private temporary registry {}",
                directory.display()
            );
        },
    )
}

pub(crate) fn fallback_directory(owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
    temporary_directory(Path::new(TEMPORARY_ROOT), owner)
}

pub(crate) fn current_directory_in_root(root: &Path, owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
    runtime_directory(root, owner)
}

fn runtime_location(environment: impl FnOnce(&str) -> Option<OsString>) -> Option<PathBuf> {
    environment("XDG_RUNTIME_DIR").map(PathBuf::from)
}

fn current_directory_with(
    environment: impl FnOnce(&str) -> Option<OsString>,
    select: impl FnOnce(Option<&Path>, &Path) -> io::Result<RegistryDirectory>,
    fallback: impl FnOnce(&Path),
) -> io::Result<RegistryDirectory> {
    let runtime = runtime_location(environment);
    select(runtime.as_deref(), Path::new(TEMPORARY_ROOT)).inspect(|directory| {
        if directory.temporary.is_some() {
            fallback(&directory.path);
        }
    })
}

fn current_directory_in(runtime: Option<&Path>, temporary_root: &Path, owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
    select_directory(
        runtime,
        |path| optional_runtime_directory(path, runtime_directory(path, owner)),
        || temporary_directory(temporary_root, owner),
    )
}

fn select_directory(
    runtime: Option<&Path>,
    runtime_directory: impl FnOnce(&Path) -> io::Result<Option<RegistryDirectory>>,
    temporary_directory: impl FnOnce() -> io::Result<RegistryDirectory>,
) -> io::Result<RegistryDirectory> {
    if let Some(runtime) = runtime.filter(|path| path.is_absolute())
        && let Some(directory) = runtime_directory(runtime)?
    {
        return Ok(directory);
    }
    temporary_directory()
}

fn temporary_directory(temporary_root: &Path, owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
    temporary_directory_with(
        temporary_root,
        owner,
        |path| directory_file(path).and_then(|directory| directory.metadata().map(|metadata| (metadata.uid(), metadata.mode()))),
        |root, uid| {
            tempfile::Builder::new()
                .prefix(&format!("seismograph-{uid}-"))
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in(root)
        },
    )
}

fn temporary_directory_with(
    temporary_root: &Path,
    owner: &MonitorOwner,
    root_metadata: impl FnOnce(&Path) -> io::Result<(u32, u32)>,
    create: impl FnOnce(&Path, u32) -> io::Result<tempfile::TempDir>,
) -> io::Result<RegistryDirectory> {
    let MonitorOwner::UnixUser(uid) = owner else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Unix registry requires a Unix user ID"));
    };
    // /tmp can be an OS-managed symlink (notably on macOS).
    let root = fs::canonicalize(temporary_root)?;
    let (parent_owner, mode) = root_metadata(&root)?;
    if !trusted_temporary_root(parent_owner, mode) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shared temporary directory must be root-owned and sticky",
        ));
    }
    let temporary = create(&root, *uid)?;
    let path = temporary.path().to_owned();
    let file = open_directory(&path, owner)?;
    Ok(RegistryDirectory {
        path,
        file,
        temporary: Some(temporary),
    })
}

fn trusted_temporary_root(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o1000 != 0
}

fn optional_runtime_directory(runtime: &Path, result: io::Result<RegistryDirectory>) -> io::Result<Option<RegistryDirectory>> {
    match result {
        Ok(directory) => Ok(Some(directory)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::PermissionDenied
                    | io::ErrorKind::ReadOnlyFilesystem
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::InvalidInput
            ) || error.raw_os_error() == Some(libc::ELOOP) =>
        {
            eprintln!(
                "seismograph: ignoring unusable XDG runtime directory {}: {error}",
                runtime.display()
            );
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn runtime_directory(runtime: &Path, owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
    if runtime.to_str().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "runtime directory cannot be represented in a monitor descriptor",
        ));
    }
    let _runtime = open_directory(runtime, owner)?;
    let path = runtime.join("seismograph");
    // #[gamma::skip(literal.int_increment, reason = "this endpoint only checks length; all 16-byte instance IDs produce the same number of pathname characters")]
    let endpoint = MonitorEndpoint::for_instance(&path, owner, std::process::id(), InstanceId::from_bytes([0; 16]));
    std::os::unix::net::SocketAddr::from_pathname(endpoint.path())?;
    create_directory(&path, owner)
        .and_then(|()| open_directory(&path, owner))
        .map(|file| RegistryDirectory {
            path,
            file,
            temporary: None,
        })
}

#[expect(clippy::unnecessary_wraps, reason = "the shared platform API covers fallible Windows discovery")]
#[cfg_attr(coverage_nightly, coverage(off))]
// Isolated tests exercise registry_directories_with without scanning host roots.
pub(crate) fn registry_directories() -> io::Result<DirectoryEntries> {
    Ok(registry_directories_with(
        |name| std::env::var_os(name),
        |roots| {
            registry_directories_in(
                current_user_id(),
                roots.runtime,
                roots.runtime_users,
                roots.temporary,
                #[cfg(target_os = "linux")]
                roots.socket_table,
            )
        },
    ))
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the shared scoped-registry API matches the fallible host discovery API"
)]
pub(crate) fn scoped_registry_directories(root: &Path, owner: &MonitorOwner) -> io::Result<DirectoryEntries> {
    Ok(vec![Ok(DirectoryEntry {
        path: root.join("seismograph"),
        owner: owner.clone(),
    })])
}

struct DiscoveryRoots<'a> {
    runtime: Option<&'a Path>,
    runtime_users: &'a Path,
    temporary: &'a Path,
    #[cfg(target_os = "linux")]
    socket_table: &'a Path,
}

fn registry_directories_with(
    environment: impl FnOnce(&str) -> Option<OsString>,
    enumerate: impl FnOnce(DiscoveryRoots<'_>) -> DirectoryEntries,
) -> DirectoryEntries {
    let runtime = runtime_location(environment);
    enumerate(DiscoveryRoots {
        runtime: runtime.as_deref(),
        runtime_users: Path::new("/run/user"),
        temporary: Path::new(TEMPORARY_ROOT),
        #[cfg(target_os = "linux")]
        socket_table: Path::new("/proc/net/unix"),
    })
}

fn registry_directories_in(
    caller: u32,
    runtime: Option<&Path>,
    runtime_users: &Path,
    temporary: &Path,
    #[cfg(target_os = "linux")] socket_table: &Path,
) -> DirectoryEntries {
    let mut paths = BTreeMap::new();
    let mut errors = Vec::new();
    if let Some(runtime) = runtime.filter(|path| path.is_absolute()) {
        // #[gamma::skip(call_result.default, reason = "default_after keeps the directory and error updates and replaces only unit with unit")]
        add_directory(runtime.join("seismograph"), caller, &mut paths, &mut errors);
    }
    if caller == 0 {
        // #[gamma::skip(call_result.default, reason = "default_after keeps the scan and replaces only unit with unit")]
        scan_runtime_users(runtime_users, caller, &mut paths, &mut errors);
    } else {
        // #[gamma::skip(call_result.default, reason = "default_after keeps the directory and error updates and replaces only unit with unit")]
        add_directory(
            runtime_users.join(caller.to_string()).join("seismograph"),
            caller,
            &mut paths,
            &mut errors,
        );
    }
    // #[gamma::skip(call_result.default, reason = "default_after keeps the scan and replaces only unit with unit")]
    scan_temporary(temporary, caller, &mut paths, &mut errors);
    #[cfg(target_os = "linux")]
    scan_socket_table(socket_table, caller, &mut paths, &mut errors);
    errors.extend(paths.into_iter().map(|(path, owner)| Ok(DirectoryEntry { path, owner })));
    errors
}

fn add_directory(path: PathBuf, caller: u32, paths: &mut BTreeMap<PathBuf, MonitorOwner>, errors: &mut DirectoryEntries) {
    let metadata = fs::symlink_metadata(&path).map(|metadata| metadata.is_dir().then(|| metadata.uid()));
    // #[gamma::skip(call_result.default, reason = "default_after keeps the directory and error updates and replaces only unit with unit")]
    record_directory(path, caller, metadata, paths, errors);
}

fn record_directory(
    path: PathBuf,
    caller: u32,
    directory_owner: io::Result<Option<u32>>,
    paths: &mut BTreeMap<PathBuf, MonitorOwner>,
    errors: &mut DirectoryEntries,
) {
    match directory_owner {
        Ok(Some(uid)) if caller == 0 || uid == caller => {
            paths.insert(path, MonitorOwner::UnixUser(uid));
        }
        Ok(_) => {}
        Err(error) if ignorable_discovery_error(caller, error.kind()) => {}
        Err(error) => errors.push(Err(io::Error::new(
            error.kind(),
            format!("monitor discovery {}: {error}", path.display()),
        ))),
    }
}

fn ignorable_discovery_error(caller: u32, kind: io::ErrorKind) -> bool {
    kind == io::ErrorKind::NotFound || (caller != 0 && kind == io::ErrorKind::PermissionDenied)
}

#[cfg_attr(coverage_nightly, coverage(off))] // read_dir iterator errors require filesystem failure after enumeration has started.
fn scan_runtime_users(root: &Path, caller: u32, paths: &mut BTreeMap<PathBuf, MonitorOwner>, errors: &mut DirectoryEntries) {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            errors.push(Err(error));
            return;
        }
    };
    for entry in entries {
        match entry {
            Ok(entry)
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| matches!(name.parse::<MonitorOwner>(), Ok(MonitorOwner::UnixUser(_)))) =>
            {
                // #[gamma::skip(call_result.default, reason = "default_after keeps the directory and error updates and replaces only unit with unit")]
                add_directory(entry.path().join("seismograph"), caller, paths, errors);
            }
            Ok(_) => {}
            Err(error) => errors.push(Err(error)),
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))] // read_dir iterator errors require filesystem failure after enumeration has started.
fn scan_temporary(root: &Path, caller: u32, paths: &mut BTreeMap<PathBuf, MonitorOwner>, errors: &mut DirectoryEntries) {
    let entries = match fs::canonicalize(root).and_then(fs::read_dir) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push(Err(error));
            return;
        }
    };
    for entry in entries {
        match entry {
            Ok(entry) if temporary_name(&entry.file_name().to_string_lossy()) => {
                // #[gamma::skip(call_result.default, reason = "default_after keeps the directory and error updates and replaces only unit with unit")]
                add_directory(entry.path(), caller, paths, errors);
            }
            Ok(_) => {}
            Err(error) => errors.push(Err(error)),
        }
    }
}

fn temporary_name(name: &str) -> bool {
    name.strip_prefix("seismograph-")
        .and_then(|name| name.split_once('-'))
        .is_some_and(|(uid, random)| !random.is_empty() && matches!(uid.parse::<MonitorOwner>(), Ok(MonitorOwner::UnixUser(_))))
}

#[cfg(target_os = "linux")]
fn scan_socket_table(table: &Path, caller: u32, paths: &mut BTreeMap<PathBuf, MonitorOwner>, errors: &mut DirectoryEntries) {
    let file = match File::open(table) {
        Ok(file) => file,
        Err(error) => {
            errors.push(Err(error));
            return;
        }
    };
    for entry in socket_table_directories(BufReader::new(file).lines()) {
        match entry {
            // #[gamma::skip(call_result.default, reason = "default_after keeps the directory and error updates and replaces only unit with unit")]
            Ok(directory) => add_directory(directory, caller, paths, errors),
            Err(error) => errors.push(Err(error)),
        }
    }
}

#[cfg(target_os = "linux")]
fn socket_table_directories(mut lines: impl Iterator<Item = io::Result<String>>) -> impl Iterator<Item = io::Result<PathBuf>> {
    let mut stopped = false;
    std::iter::from_fn(move || {
        while !stopped {
            match lines.next()? {
                Ok(line) => {
                    if let Some(directory) = socket_directory(&line) {
                        return Some(Ok(directory.to_owned()));
                    }
                }
                Err(error) => {
                    stopped = error.kind() != io::ErrorKind::InvalidData;
                    return Some(Err(error));
                }
            }
        }
        None
    })
}

#[cfg(target_os = "linux")]
fn socket_directory(mut line: &str) -> Option<&Path> {
    for _ in 0..7 {
        line = line.trim_ascii_start();
        let end = line.find(|character: char| character.is_ascii_whitespace())?;
        line = &line[end..];
    }
    let path = Path::new(line.trim_ascii_start());
    let file_name = path.file_name()?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "a filename component of the UTF-8 input line is UTF-8")]
    let file_name = file_name.to_str()?;
    let (pid, instance) = file_name.strip_suffix(".sock")?.split_once('-')?;
    if !path.is_absolute()
        || pid.parse::<u32>().ok()? == 0
        || instance.len() != 32
        || !instance.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    // #[gamma::skip(try.propagate_to_unwrap, reason = "an absolute path with a filename always has a parent")]
    let directory = path.parent()?;
    let name = directory.file_name()?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "a directory component of the UTF-8 input line is UTF-8")]
    let name = name.to_str()?;
    (name == "seismograph" || temporary_name(name)).then_some(directory)
}

/// Gives native integration tests controlled access to Unix discovery operations.
#[cfg(any(test, feature = "private-test-util"))]
pub(crate) mod private_test_util {
    use super::*;

    /// Stores the observable output of a native directory scan.
    #[derive(Debug, Default)]
    pub(crate) struct Scan {
        directories: BTreeMap<PathBuf, MonitorOwner>,
        errors: DirectoryEntries,
    }

    impl Scan {
        /// Adds one native path when its owner permits the caller to discover it.
        pub(crate) fn add_directory(&mut self, path: PathBuf, caller: u32) {
            super::add_directory(path, caller, &mut self.directories, &mut self.errors);
        }

        /// Returns the directories and diagnostics accumulated by the scan.
        pub(crate) fn into_parts(self) -> (BTreeMap<PathBuf, MonitorOwner>, Vec<io::Error>) {
            (
                self.directories,
                self.errors
                    .into_iter()
                    .map(|entry| entry.expect_err("native scan records diagnostics as errors"))
                    .collect(),
            )
        }

        /// Scans the conventional per-user runtime roots.
        pub(crate) fn runtime_users(&mut self, root: &Path, caller: u32) {
            scan_runtime_users(root, caller, &mut self.directories, &mut self.errors);
        }

        /// Scans private registries beneath a shared temporary root.
        pub(crate) fn temporary(&mut self, root: &Path, caller: u32) {
            scan_temporary(root, caller, &mut self.directories, &mut self.errors);
        }

        #[cfg(target_os = "linux")]
        /// Scans a fixture representing the Linux Unix socket table.
        pub(crate) fn socket_table(&mut self, table: &Path, caller: u32) {
            scan_socket_table(table, caller, &mut self.directories, &mut self.errors);
        }
    }

    /// Runs complete discovery with fixture roots instead of host roots.
    pub(crate) fn registries(
        caller: u32,
        runtime: Option<&Path>,
        runtime_users: &Path,
        temporary: &Path,
        #[cfg(target_os = "linux")] socket_table: &Path,
    ) -> Vec<io::Result<(PathBuf, MonitorOwner)>> {
        registry_directories_in(
            caller,
            runtime,
            runtime_users,
            temporary,
            #[cfg(target_os = "linux")]
            socket_table,
        )
        .into_iter()
        .map(|entry| entry.map(|entry| (entry.path, entry.owner)))
        .collect()
    }

    /// Verifies host-root selection without scanning host filesystem state.
    pub(crate) fn select_registry_roots(runtime: Option<&Path>) {
        let entries = super::registry_directories_with(
            |name| {
                debug_assert_eq!(name, "XDG_RUNTIME_DIR");
                runtime.map(Path::as_os_str).map(ToOwned::to_owned)
            },
            |roots| {
                assert_eq!(roots.runtime, runtime);
                assert_eq!(roots.runtime_users, Path::new("/run/user"));
                assert_eq!(roots.temporary, Path::new(TEMPORARY_ROOT));
                #[cfg(target_os = "linux")]
                assert_eq!(roots.socket_table, Path::new("/proc/net/unix"));
                Vec::new()
            },
        );
        assert!(entries.is_empty());
    }

    /// Creates or opens a runtime registry beneath the supplied fixture root.
    pub(crate) fn runtime_directory(runtime: &Path, owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
        super::runtime_directory(runtime, owner)
    }

    /// Selects a fixture runtime registry or an isolated temporary fallback.
    pub(crate) fn current_directory_in(
        runtime: Option<&Path>,
        temporary_root: &Path,
        owner: &MonitorOwner,
    ) -> io::Result<RegistryDirectory> {
        super::current_directory_in(runtime, temporary_root, owner)
    }

    /// Selects an isolated fallback through the environment-selection path.
    pub(crate) fn current_directory_without_runtime(owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
        super::current_directory_with(
            |name| {
                debug_assert_eq!(name, "XDG_RUNTIME_DIR");
                None
            },
            |runtime, temporary| super::current_directory_in(runtime, temporary, owner),
            |_path| {},
        )
    }

    /// Creates an isolated fallback registry beneath the host temporary root.
    pub(crate) fn fallback_directory(owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
        super::fallback_directory(owner)
    }

    /// Creates a temporary registry directly beneath an explicit shared root.
    pub(crate) fn temporary_directory(root: &Path, owner: &MonitorOwner) -> io::Result<RegistryDirectory> {
        super::temporary_directory(root, owner)
    }

    /// Creates a temporary registry through custom native effects.
    pub(crate) fn temporary_directory_with(
        root: &Path,
        owner: &MonitorOwner,
        root_metadata: impl FnOnce(&Path) -> io::Result<(u32, u32)>,
        create: impl FnOnce(&Path, u32) -> io::Result<tempfile::TempDir>,
    ) -> io::Result<RegistryDirectory> {
        super::temporary_directory_with(root, owner, root_metadata, create)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn discovery_uses_the_login_environment_and_standard_roots() {
        let entries = registry_directories_with(
            |name| {
                assert_eq!(name, "XDG_RUNTIME_DIR");
                Some("/login/runtime".into())
            },
            |roots| {
                assert_eq!(roots.runtime, Some(Path::new("/login/runtime")));
                assert_eq!(roots.runtime_users, Path::new("/run/user"));
                assert_eq!(roots.temporary, Path::new("/tmp"));
                #[cfg(target_os = "linux")]
                assert_eq!(roots.socket_table, Path::new("/proc/net/unix"));
                vec![Err(io::ErrorKind::NotFound.into())]
            },
        );
        assert_eq!(entries.into_iter().next().unwrap().unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn runtime_lookup_falls_back_only_for_known_input_and_permission_errors() {
        let runtime = Path::new("/login/runtime");
        for error in [
            io::ErrorKind::NotFound.into(),
            io::ErrorKind::PermissionDenied.into(),
            io::Error::from_raw_os_error(libc::EROFS),
            io::ErrorKind::NotADirectory.into(),
            io::ErrorKind::InvalidInput.into(),
            io::Error::from_raw_os_error(libc::ELOOP),
        ] {
            assert!(optional_runtime_directory(runtime, Err(error)).unwrap().is_none());
        }
        let error = optional_runtime_directory(runtime, Err(io::Error::from_raw_os_error(libc::EIO))).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
        let error = select_directory(
            Some(runtime),
            |path| {
                assert_eq!(path, runtime);
                Err(io::Error::from_raw_os_error(libc::EIO))
            },
            || panic!("a failed login registry lookup must not try the fallback"),
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
    }

    #[test]
    fn shared_temporary_roots_require_both_root_ownership_and_the_sticky_bit() {
        for (uid, mode, trusted) in [
            (0, 0o41777, true),
            (0, 0o40755, false),
            (1001, 0o41777, false),
            (1001, 0o40700, false),
        ] {
            assert_eq!(trusted_temporary_root(uid, mode), trusted);
        }
    }

    #[test]
    fn discovery_reports_root_access_denials_and_preserves_other_errors() {
        for (caller, denials_ignored) in [(0, false), (1001, true)] {
            assert!(ignorable_discovery_error(caller, io::ErrorKind::NotFound));
            assert_eq!(ignorable_discovery_error(caller, io::ErrorKind::PermissionDenied), denials_ignored);
            assert!(!ignorable_discovery_error(caller, io::ErrorKind::NotADirectory));
            assert!(!ignorable_discovery_error(caller, io::ErrorKind::Other));
        }
        let mut paths = BTreeMap::new();
        let mut errors = Vec::new();
        let directory = PathBuf::from("/login/seismograph");
        for caller in [1001, 0] {
            record_directory(
                directory.clone(),
                caller,
                Err(io::ErrorKind::PermissionDenied.into()),
                &mut paths,
                &mut errors,
            );
        }
        assert!(paths.is_empty());
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].as_ref().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(errors[0].as_ref().unwrap_err().to_string().contains("/login/seismograph"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "native current-directory ownership checks require OS user and filesystem metadata; native and cargo careful retain this coverage"
    )]
    fn current_directory_rejects_nonunix_owners() {
        let error = current_directory_in(None, Path::new("/tmp"), &MonitorOwner::WindowsSid("S-1-5-18".into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "Unix registry requires a Unix user ID");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn invalid_socket_table_text_does_not_hide_later_monitors() {
        let registry = PathBuf::from("/custom runtime/seismograph");
        let mut rows = b"Num RefCount Protocol Flags Type St Inode Path\n".to_vec();
        rows.extend_from_slice(b"0000: 2 0 10000 1 01 1234 /unrelated-\xff\n");
        rows.extend_from_slice(
            format!(
                "0000: 2 0 10000 1 01 1235 {}/42-01010101010101010101010101010101.sock\n",
                registry.display()
            )
            .as_bytes(),
        );
        let entries = socket_table_directories(io::Cursor::new(rows).lines())
            .map(|entry| entry.map_err(|error| error.kind()))
            .collect::<Vec<_>>();
        assert_eq!(entries, [Err(io::ErrorKind::InvalidData), Ok(registry)]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn socket_table_read_failures_are_reported_without_looping() {
        let mut reads = 0;
        let lines = (0..2).map(|_| {
            reads += 1;
            Err(io::Error::from(io::ErrorKind::IsADirectory))
        });
        let entries = socket_table_directories(lines)
            .map(|entry| entry.map_err(|error| error.kind()))
            .collect::<Vec<_>>();
        assert_eq!((reads, entries), (1, vec![Err(io::ErrorKind::IsADirectory)]));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn socket_table_preserves_spaces_and_filters_unrelated_sockets() {
        let name = "42-01010101010101010101010101010101.sock";
        let line = format!("0000: 00000002 00000000 00010000 0001 01 1234 /custom runtime/seismograph/{name}");
        assert_eq!(socket_directory(&line), Some(Path::new("/custom runtime/seismograph")));
        let line = format!("0000: 2 0 10000 1 01 1234 /tmp/seismograph-42-fixture/{name}");
        assert_eq!(socket_directory(&line), Some(Path::new("/tmp/seismograph-42-fixture")));
        assert_eq!(socket_directory("0000: 2 0 10000 1 01 1234 @abstract"), None);
        assert_eq!(socket_directory("truncated"), None);
        for path in [
            "/",
            "/42-01010101010101010101010101010101.sock",
            "/seismograph/42",
            "/seismograph/noseparator.sock",
            "/seismograph/x-01010101010101010101010101010101.sock",
            "/seismograph/0-01010101010101010101010101010101.sock",
            "/seismograph/42-short.sock",
            "/seismograph/42-010101010101010101010101010101010.sock",
            "/seismograph/42-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx.sock",
            "/seismograph/42-x1010101010101010101010101010101.sock",
            "relative/seismograph/42-01010101010101010101010101010101.sock",
        ] {
            assert_eq!(socket_directory(&format!("0000: 2 0 10000 1 01 1234 {path}")), None);
        }
        assert!(!temporary_name("seismograph-not-a-uid-random"));
    }
}
