// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native monitor discovery, startup, and transfer without test-only features.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

#[cfg(unix)]
use std::io::{Read as _, Write as _};
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::MonitorIo;
#[cfg(unix)]
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint};
#[cfg(unix)]
use seismograph_protocol::transport::{Connection, Listener};

#[cfg(unix)]
struct PublishedDescriptor<'a> {
    io: &'a MonitorIo,
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for PublishedDescriptor<'_> {
    fn drop(&mut self) {
        let _ = self.io.remove_descriptor(&self.path);
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "invokes std::env::current_exe() (readlink / GetModuleFileNameW), which Miri isolation does not support"
)]
fn native_io_constructs_without_test_utilities() {
    let io = MonitorIo::new_native();
    assert_eq!(io.process_id(), std::process::id());
    assert_eq!(io.current_exe().unwrap(), std::env::current_exe().unwrap());
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "native Unix socket transport, filesystem permissions, and a subprocess are required; native and cargo careful retain isolated transport coverage"
)]
fn native_transport_works_without_test_utilities() {
    let temporary = {
        use std::os::unix::fs::PermissionsExt as _;

        let permissions = std::fs::Permissions::from_mode(0o700);
        let directory = tempfile::Builder::new()
            .permissions(permissions.clone())
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::set_permissions(directory.path(), permissions).unwrap();
        directory
    };
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "isolated_native_transport_child", "--nocapture"])
        .env("SEISMOGRAPH_NATIVE_DEFAULT_ISOLATED_CHILD", "1")
        .env("XDG_RUNTIME_DIR", temporary.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}

#[cfg(unix)]
#[test]
#[ignore = "subprocess helper for isolated native default-feature coverage"]
fn isolated_native_transport_child() {
    if std::env::var_os("SEISMOGRAPH_NATIVE_DEFAULT_ISOLATED_CHILD").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let root = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let root = root.as_deref().expect("isolated child requires XDG_RUNTIME_DIR");
    let root = root.canonicalize().expect("isolated child root must exist");
    let temporary = PathBuf::from("/tmp").canonicalize().expect("Unix temporary directory must exist");
    assert!(root.is_dir(), "isolated child root must be a directory");
    assert!(
        root.starts_with(&temporary),
        "isolated child root must be inside the system temporary directory"
    );
    let io = MonitorIo::new_native();
    _ = io.instant();
    _ = io.system_time();
    io.wait(Duration::ZERO);
    let directory = Directory::current(&io).unwrap();
    let actual_directory = directory.path().canonicalize().unwrap();
    let expected_directory = root.join("seismograph").canonicalize().unwrap();
    assert_eq!(
        actual_directory,
        expected_directory,
        "registry directory mismatch: actual={}, expected={}",
        actual_directory.display(),
        expected_directory.display()
    );
    let owner = directory.owner().clone();
    let snapshot = root.join("snapshot.bin");
    io.write_snapshot(&snapshot, b"snapshot").unwrap();
    let process_id = io.process_id();
    assert_eq!(process_id, std::process::id());
    let executable = io.current_exe().unwrap();
    let instance_id = InstanceId::from_bytes([1; 16]);
    let descriptor = MonitorDescriptor {
        name: executable.file_stem().unwrap().to_string_lossy().into_owned(),
        instance: None,
        endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
        owner,
        process_id,
        instance_id,
    };
    let listener = Listener::bind(&io, &descriptor).unwrap();
    let publication = PublishedDescriptor {
        io: &io,
        path: io.publish_descriptor(&directory, &descriptor).unwrap(),
    };
    let restored = MonitorDescriptor::read_file(&io, &publication.path).unwrap();
    assert_eq!(restored, descriptor);
    let reopened = Directory::open(&io, directory.path(), directory.owner()).unwrap();
    assert!(
        reopened
            .descriptors()
            .unwrap()
            .any(|entry| entry.is_ok_and(|value| value == descriptor))
    );
    let mut client = Connection::connect(&io, &descriptor, Duration::from_secs(1)).unwrap();
    let mut server = listener.accept().unwrap();
    client.write_all(b"native").unwrap();
    let mut bytes = [0; 6];
    server.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"native");
    io.remove_descriptor(&publication.path).unwrap();
}

#[test]
#[cfg(unix)]
#[cfg_attr(
    miri,
    ignore = "registry removal and descriptor enumeration use the native filesystem; native and cargo careful retain the integration error path"
)]
fn native_enumeration_reports_a_directory_removed_after_open() {
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt as _;

    use seismograph_protocol::Error;

    let permissions = fs::Permissions::from_mode(0o700);
    let temporary = tempfile::Builder::new().permissions(permissions.clone()).tempdir().unwrap();
    // The creation mode is filtered by the process umask.
    fs::set_permissions(temporary.path(), permissions).unwrap();
    let path = temporary.path().to_owned();
    let io = MonitorIo::new_native();
    let owner = io.current_owner().unwrap();
    let directory = Directory::open(&io, &path, &owner).unwrap();
    temporary.close().unwrap();

    let Err(Error::Registry { path: actual_path, source }) = directory.descriptors() else {
        panic!("enumerating a removed directory must return a registry error");
    };
    assert_eq!(actual_path, path);
    assert_eq!(source.kind(), ErrorKind::NotFound);
}
