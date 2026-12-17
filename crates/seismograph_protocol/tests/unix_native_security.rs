// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Unix registry, descriptor, and socket security.

#![cfg(all(unix, feature = "test-util"))]

use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::{fs, io};

use seismograph_protocol::Error;
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::monitor::{MonitorDescriptor, MonitorOwner};
use seismograph_protocol::transport::Listener;

#[test]
#[cfg_attr(
    miri,
    ignore = "secure registry creation and discovery inspect native filesystem permissions; native and cargo careful retain this coverage"
)]
fn scoped_native_registry_uses_secure_creation_and_exact_discovery() {
    use std::os::unix::fs::PermissionsExt as _;

    let permissions = fs::Permissions::from_mode(0o700);
    let temporary = tempfile::Builder::new()
        .permissions(permissions.clone())
        .tempdir_in("/tmp")
        .unwrap();
    fs::set_permissions(temporary.path(), permissions).unwrap();
    let io = MonitorIo::new_native_in(temporary.path().to_owned());
    let directory = seismograph_protocol::discovery::Directory::current(&io).unwrap();
    assert_eq!(fs::metadata(directory.path()).unwrap().permissions().mode() & 0o777, 0o700);
    let discovered = seismograph_protocol::discovery::directories(&io)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].path(), directory.path());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "socket permissions and native listener binding require kernel Unix sockets and filesystem metadata; native and cargo careful retain this coverage"
)]
fn native_registry_and_socket_permissions_are_private() {
    let directory = seismograph_protocol::testing::Directory::new();
    assert_eq!(fs::metadata(directory.path()).unwrap().permissions().mode() & 0o777, 0o700);
    let listener = Listener::bind(&MonitorIo::new_native(), &directory.descriptor()).unwrap();
    assert_eq!(
        fs::metadata(listener.descriptor().endpoint.path()).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "nonblocking accept behavior requires a native Unix listener; native and cargo careful retain this coverage"
)]
fn native_listener_nonblocking_mode_round_trips() {
    let directory = seismograph_protocol::testing::Directory::new();
    let listener = Listener::bind(&MonitorIo::new_native(), &directory.descriptor()).unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    listener.set_nonblocking(false).unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "descriptor redirection, permissions, symlinks, and FIFOs require native filesystem APIs; native and cargo careful retain this coverage"
)]
fn native_descriptor_redirection_and_permissions_are_rejected() {
    let directory = seismograph_protocol::testing::Directory::new();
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
#[cfg_attr(
    miri,
    ignore = "symlink and regular-file rejection requires native filesystem metadata and open flags; native and cargo careful retain this coverage"
)]
fn native_directory_open_rejects_symlinks_and_regular_files() {
    let directory = seismograph_protocol::testing::Directory::new();
    let owner = directory.descriptor().owner;
    let io = MonitorIo::new_native();
    seismograph_protocol::discovery::Directory::open(&io, directory.path(), &owner).unwrap();
    let parent = directory.path().parent().unwrap();
    let link = parent.join("directory-link");
    std::os::unix::fs::symlink(directory.path(), &link).unwrap();
    let Err(Error::Registry { path, source }) = seismograph_protocol::discovery::Directory::open(&io, &link, &owner) else {
        panic!("a directory symlink must be rejected as a registry error");
    };
    assert_eq!(path, link);
    assert!(
        source.raw_os_error() == Some(libc::ELOOP) || source.kind() == io::ErrorKind::NotADirectory,
        "expected symlink rejection (ELOOP or NotADirectory), got {source:?}"
    );
    let file = parent.join("file");
    fs::write(&file, []).unwrap();
    let Err(Error::Registry { path, source }) = seismograph_protocol::discovery::Directory::open(&io, &file, &owner) else {
        panic!("a regular file must be rejected as a registry error");
    };
    assert_eq!(path, file);
    assert_eq!(source.kind(), io::ErrorKind::NotADirectory);
}
