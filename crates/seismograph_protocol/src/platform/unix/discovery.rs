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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::ffi::OsStringExt as _;

    use super::super::current_owner;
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
    #[cfg_attr(miri, ignore = "native registry enumeration and ownership are exercised natively")]
    fn native_discovery_finds_a_live_temporary_registry_for_the_current_user() {
        let owner = current_owner().unwrap();
        let directory = fallback_directory(&owner).unwrap();
        assert!(
            registry_directories()
                .unwrap()
                .into_iter()
                .filter_map(Result::ok)
                .any(|entry| entry.path == directory.path && entry.owner == owner)
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "native registry creation uses file ownership and permissions")]
    fn current_directory_reports_only_the_temporary_fallback() {
        let owner = current_owner().unwrap();
        let runtime = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        for use_runtime in [true, false] {
            let mut reported = None;
            let directory = current_directory_with(
                |name| {
                    assert_eq!(name, "XDG_RUNTIME_DIR");
                    use_runtime.then(|| runtime.path().as_os_str().to_owned())
                },
                |login, temporary| {
                    assert_eq!(login, use_runtime.then_some(runtime.path()));
                    assert_eq!(temporary, Path::new("/tmp"));
                    current_directory_in(login, temporary, &owner)
                },
                |path| reported = Some(path.to_owned()),
            )
            .unwrap();
            if use_runtime {
                assert_eq!(directory.path, runtime.path().join("seismograph"));
                assert_eq!(reported, None);
            } else {
                assert_eq!(reported.as_ref(), Some(&directory.path));
            }
            let (path, guard) = crate::io::DirectoryGuard::current(directory);
            assert_eq!(guard.is_native_persistent(), use_runtime);
            drop(guard);
            assert_eq!(path.exists(), use_runtime);
        }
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
    #[cfg_attr(miri, ignore = "native temporary directories and ownership")]
    fn current_directory_rejects_nonunix_owners() {
        let error = current_directory_in(None, Path::new("/tmp"), &MonitorOwner::WindowsSid("S-1-5-18".into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "Unix registry requires a Unix user ID");
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[cfg_attr(miri, ignore = "native socket-table files are exercised natively")]
    fn native_socket_table_open_and_read_errors_are_reported() {
        let temporary = tempfile::tempdir().unwrap();
        let mut paths = BTreeMap::new();
        let mut errors = Vec::new();
        scan_socket_table(&temporary.path().join("missing"), 0, &mut paths, &mut errors);
        let invalid = temporary.path().join("invalid");
        fs::write(&invalid, b"\xff\n").unwrap();
        scan_socket_table(&invalid, 0, &mut paths, &mut errors);
        assert_eq!(
            errors.into_iter().map(|entry| entry.unwrap_err().kind()).collect::<Vec<_>>(),
            [io::ErrorKind::NotFound, io::ErrorKind::InvalidData]
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "native directory enumeration and ownership are exercised natively")]
    fn runtime_and_temporary_scans_keep_valid_users_and_report_broken_roots() {
        let temporary = tempfile::tempdir_in("/tmp").unwrap();
        let root = temporary.path().join("runtime");
        let uid = temporary.path().metadata().unwrap().uid();
        let registry = root.join(uid.to_string()).join("seismograph");
        fs::create_dir_all(&registry).unwrap();
        fs::create_dir_all(root.join("unrelated").join("seismograph")).unwrap();
        let mut paths = BTreeMap::new();
        let mut errors = Vec::new();
        scan_runtime_users(&root, uid, &mut paths, &mut errors);
        assert_eq!(paths, BTreeMap::from([(registry.clone(), MonitorOwner::UnixUser(uid))]));
        assert!(errors.is_empty());
        paths.clear();
        scan_runtime_users(&root, 0, &mut paths, &mut errors);
        assert!(paths.contains_key(&registry));
        paths.clear();
        let foreign = uid.wrapping_add(1);
        scan_runtime_users(&root, foreign, &mut paths, &mut errors);
        assert!(paths.is_empty());
        add_directory(registry, uid.wrapping_add(1), &mut paths, &mut errors);
        assert!(paths.is_empty());
        add_directory(root.join("missing"), uid, &mut paths, &mut errors);
        assert!(errors.is_empty());

        let private = temporary.path().join(format!("seismograph-{uid}-fixture"));
        fs::create_dir(&private).unwrap();
        fs::create_dir(temporary.path().join("seismograph-no-user-fixture")).unwrap();
        fs::create_dir(temporary.path().join(format!("seismograph-{uid}-"))).unwrap();
        fs::write(temporary.path().join(format!("seismograph-{uid}-not-a-directory")), []).unwrap();
        scan_temporary(temporary.path(), uid, &mut paths, &mut errors);
        assert_eq!(paths, BTreeMap::from([(private, MonitorOwner::UnixUser(uid))]));
        assert!(errors.is_empty());
        paths.clear();
        scan_temporary(temporary.path(), foreign, &mut paths, &mut errors);
        assert!(paths.is_empty());
        scan_runtime_users(&root.join("missing"), uid, &mut paths, &mut errors);
        assert!(errors.is_empty());

        let file = temporary.path().join("file");
        fs::write(&file, []).unwrap();
        scan_runtime_users(&file, uid, &mut paths, &mut errors);
        scan_temporary(&file, uid, &mut paths, &mut errors);
        add_directory(file.join("child"), uid, &mut paths, &mut errors);
        assert_eq!(errors.len(), 3);
        assert!(
            errors
                .into_iter()
                .all(|entry| entry.unwrap_err().kind() == io::ErrorKind::NotADirectory)
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "native registry enumeration and ownership are exercised natively")]
    fn discovery_combines_runtime_and_temporary_registries_with_scan_errors() {
        let fixture = tempfile::tempdir().unwrap();
        let uid = fixture.path().metadata().unwrap().uid();
        let runtime = fixture.path().join("xdg-runtime");
        let runtime_users = fixture.path().join("runtime-users");
        let temporary = fixture.path().join("temporary");
        let explicit = runtime.join("seismograph");
        let conventional = runtime_users.join(uid.to_string()).join("seismograph");
        let fallback = temporary.join(format!("seismograph-{uid}-fixture"));

        for path in [&explicit, &conventional, &fallback] {
            fs::create_dir_all(path).unwrap();
        }
        let fallback = fs::canonicalize(fallback).unwrap();
        let unrelated = runtime_users.join(uid.wrapping_add(1).to_string());
        fs::write(&unrelated, []).unwrap();

        #[cfg(target_os = "linux")]
        let (socket_table, socket_registry) = {
            let socket_table = fixture.path().join("socket-table");
            let socket_registry = fixture.path().join("custom").join("seismograph");
            fs::create_dir_all(&socket_registry).unwrap();
            let line = format!(
                "0000: 2 0 10000 1 01 1234 {}/42-01010101010101010101010101010101.sock\n",
                socket_registry.display()
            );
            let mut rows = b"\xff\n".to_vec();
            rows.extend_from_slice(line.as_bytes());
            fs::write(&socket_table, rows).unwrap();
            (socket_table, socket_registry)
        };

        for (caller, runtime_root) in [(uid, Some(runtime.as_path())), (0, Some(runtime.as_path())), (uid, None)] {
            let entries = registry_directories_in(
                caller,
                runtime_root,
                &runtime_users,
                &temporary,
                #[cfg(target_os = "linux")]
                &socket_table,
            );
            let (directories, errors): (Vec<_>, Vec<_>) = entries.into_iter().partition(Result::is_ok);
            let directories = directories
                .into_iter()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.path, entry.owner)
                })
                .collect::<BTreeMap<_, _>>();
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
            let mut paths = BTreeMap::new();
            let mut errors = Vec::new();
            scan_socket_table(&socket_table, uid.wrapping_add(1), &mut paths, &mut errors);
            assert!(paths.is_empty());
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].as_ref().unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "native permissions are exercised by native tests")]
    fn runtime_registry_is_created_without_root_and_unsafe_parents_are_not_used() {
        let runtime = tempfile::tempdir().unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let owner = current_owner().unwrap();
        let directory = current_directory_in(Some(runtime.path()), Path::new("/tmp"), &owner).unwrap();
        assert_eq!(directory.path, runtime.path().join("seismograph"));
        assert!(directory.temporary.is_none());
        assert_eq!(directory.file.metadata().unwrap().mode() & 0o777, 0o700);
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o777)).unwrap();
        let fallback = current_directory_in(Some(runtime.path()), Path::new("/tmp"), &owner).unwrap();
        assert!(fallback.temporary.is_some());
        assert_ne!(fallback.path, directory.path);
        assert_eq!(runtime.path().metadata().unwrap().mode() & 0o777, 0o777);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native temporary files are exercised by native tests")]
    fn missing_runtime_gets_distinct_private_temporary_registries() {
        let owner = current_owner().unwrap();
        let first = current_directory_in(None, Path::new("/tmp"), &owner).unwrap();
        let second = current_directory_in(Some(Path::new("relative")), Path::new("/tmp"), &owner).unwrap();
        assert_ne!(first.path, second.path);
        assert_eq!(first.file.metadata().unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native temporary files and socket path limits")]
    fn unusable_runtime_paths_fall_back_without_weakening_permissions() {
        let parent = tempfile::tempdir().unwrap();
        let runtime = parent.path().join("long-runtime-name-".repeat(8));
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let owner = current_owner().unwrap();
        let directory = current_directory_in(Some(&runtime), Path::new("/tmp"), &owner).unwrap();
        assert!(directory.temporary.is_some());
        let endpoint = MonitorEndpoint::for_instance(&directory.path, &owner, std::process::id(), InstanceId::from_bytes([0; 16]));
        std::os::unix::net::SocketAddr::from_pathname(endpoint.path()).unwrap();
        assert_eq!(runtime.metadata().unwrap().mode() & 0o777, 0o700);
        assert!(!runtime.join("seismograph").exists());

        let runtime = parent.path().join(std::ffi::OsString::from_vec(b"runtime-\xff".to_vec()));
        fs::create_dir(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let error = runtime_directory(&runtime, &owner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "runtime directory cannot be represented in a monitor descriptor");
        let directory = current_directory_in(Some(&runtime), Path::new("/tmp"), &owner).unwrap();
        assert!(directory.temporary.is_some());
        assert!(!runtime.join("seismograph").exists());
        assert_eq!(runtime.metadata().unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    #[cfg_attr(miri, ignore = "native temporary directory ownership")]
    fn untrusted_temporary_roots_are_rejected() {
        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let error = current_directory_in(None, temporary.path(), &current_owner().unwrap()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "shared temporary directory must be root-owned and sticky");
    }

    #[test]
    #[cfg_attr(miri, ignore = "native fallback resolves directory paths and ownership")]
    fn temporary_registry_reports_setup_errors_without_using_the_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let owner = current_owner().unwrap();
        let root = fixture.path();
        let error = temporary_directory(&root.join("missing"), &owner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let file = tempfile::NamedTempFile::new_in(root).unwrap();
        let error = temporary_directory(file.path(), &owner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
        let error = temporary_directory_with(
            root,
            &owner,
            |_| Err(io::ErrorKind::PermissionDenied.into()),
            |_, _| panic!("unavailable root metadata must stop directory creation"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let error = temporary_directory_with(root, &owner, |_| Ok((0, 0o1777)), |_, _| Err(io::ErrorKind::StorageFull.into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        let error = temporary_directory_with(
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
