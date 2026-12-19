// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Windows registry ACL and reparse-point security.

#![cfg(all(windows, feature = "test-util"))]
#![expect(clippy::unwrap_used, reason = "native integration fixtures panic with test setup diagnostics")]

use std::fs;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::Path;

use seismograph_protocol::Error;
use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint, MonitorOwner};
use seismograph_protocol::testing::internal::windows;
use seismograph_protocol::transport::{Connection, Listener};
use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

#[test]
#[cfg_attr(miri, ignore = "native registry ACL calls use Windows FFI")]
fn scoped_native_registry_uses_production_acl_creation_and_exact_discovery() {
    let temporary = tempfile::tempdir().unwrap();
    let io = MonitorIo::new_native_in(temporary.path().to_owned());
    let owner = io.current_owner().unwrap();
    let directory = Directory::current(&io).unwrap();
    assert!(directory.path().starts_with(temporary.path()));
    assert_eq!(directory.owner(), &owner);
    Directory::open(&io, directory.path(), &owner).unwrap();
    io.wait(std::time::Duration::ZERO);
    let discovered = seismograph_protocol::discovery::directories(&io)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].path(), directory.path());
    assert_eq!(directory.descriptors().unwrap().count(), 0);
}

#[test]
#[cfg_attr(miri, ignore = "native token and named-pipe access checks use Windows FFI")]
fn pipe_and_directory_reject_a_token_without_the_allowed_identities() {
    let temporary = tempfile::tempdir().unwrap();
    let io = MonitorIo::new_native_in(temporary.path().to_owned());
    let owner = io.current_owner().unwrap();
    let directory = Directory::current(&io).unwrap();
    let instance_id = InstanceId::from_bytes([1; 16]);
    let descriptor = MonitorDescriptor {
        name: "windows-restricted-token".into(),
        instance: None,
        endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, io.process_id(), instance_id),
        owner: owner.clone(),
        process_id: io.process_id(),
        instance_id,
    };
    let _listener = Listener::bind(&io, &descriptor).unwrap();
    let _restricted = windows::impersonate_without_allowed_identities(&owner).unwrap();
    assert_eq!(
        Connection::connect(&io, &descriptor, std::time::Duration::from_secs(1))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        windows::open_directory(directory.path(), &owner).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

#[test]
#[cfg_attr(miri, ignore = "native registry ACL calls use Windows FFI")]
fn unsafe_registry_permissions_and_owner_types_are_rejected() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("monitor");
    let owner = MonitorIo::new_native_in(temporary.path().to_owned()).current_owner().unwrap();
    windows::create_untrusted_directory(&path, &owner).unwrap();
    assert_eq!(
        windows::open_directory(&path, &owner).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );

    let ordinary = temporary.path().join("ordinary");
    windows::create_directory(&ordinary, &owner).unwrap();
    assert_eq!(
        windows::open_directory(&ordinary, &MonitorOwner::UnixUser(1001))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

#[test]
#[cfg_attr(miri, ignore = "native registry ACL inheritance uses Windows FFI")]
fn safe_inherited_user_permissions_do_not_require_reprovisioning() {
    let temporary = tempfile::tempdir().unwrap();
    let owner = MonitorIo::new_native_in(temporary.path().to_owned()).current_owner().unwrap();
    let parent = temporary.path().join("application");
    windows::create_directory(&parent, &owner).unwrap();
    let child = parent.join("monitor");
    fs::create_dir(&child).unwrap();
    windows::open_directory(&child, &owner).unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "native junction fixture uses Windows FFI")]
fn native_directory_open_rejects_a_junction_in_the_path() {
    let temporary = tempfile::tempdir().unwrap();
    let target = temporary.path().join("target");
    fs::create_dir(&target).unwrap();
    let io = MonitorIo::new_native_in(target.clone());
    let owner = io.current_owner().unwrap();
    let directory = Directory::current(&io).unwrap();
    let instance_id = InstanceId::from_bytes([1; 16]);
    let descriptor = MonitorDescriptor {
        name: "windows-junction".into(),
        instance: None,
        endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, io.process_id(), instance_id),
        owner: owner.clone(),
        process_id: io.process_id(),
        instance_id,
    };
    let descriptor_path = directory.path().join(descriptor.file_name());
    descriptor.write_file(&io, &descriptor_path).unwrap();
    assert_eq!(MonitorDescriptor::read_file(&io, &descriptor_path).unwrap(), descriptor);
    io.remove_descriptor(&descriptor_path).unwrap();

    let redirect = temporary.path().join("redirect");
    junction(&redirect, &target);
    let redirected = redirect.join("Seismograph").join("monitor");
    let Err(Error::Registry { path, source }) = Directory::open(&io, &redirected, &owner) else {
        panic!("a junction in a registry path must be rejected");
    };
    assert_eq!(path, redirected);
    assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(source.to_string(), "monitor directory is not an ordinary directory");
    fs::remove_dir(redirect).unwrap();
}

fn junction(path: &Path, target: &Path) {
    fs::create_dir(path).unwrap();
    let target = target.canonicalize().unwrap();
    let target = target.to_str().unwrap();
    let target = target.strip_prefix(r"\\?\").unwrap_or(target);
    let substitute = format!(r"\??\{target}").encode_utf16().chain([0]).collect::<Vec<_>>();
    let print = target.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut data = 0xa000_0003_u32.to_le_bytes().to_vec();
    data.extend_from_slice(&u16::try_from(8 + (substitute.len() + print.len()) * 2).unwrap().to_le_bytes());
    data.extend_from_slice(&0_u16.to_le_bytes());
    for value in [0, (substitute.len() - 1) * 2, substitute.len() * 2, (print.len() - 1) * 2] {
        data.extend_from_slice(&u16::try_from(value).unwrap().to_le_bytes());
    }
    for unit in substitute.into_iter().chain(print) {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    let path = path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    // SAFETY: the terminated path names a new directory and the returned handle is owned.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        handle,
        INVALID_HANDLE_VALUE,
        "CreateFileW failed while preparing junction fixture: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: successful CreateFileW returned a fresh owned directory handle.
    let handle = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) };
    let mut returned = 0;
    assert_ne!(
        // SAFETY: the complete reparse buffer remains live through the synchronous call.
        unsafe {
            DeviceIoControl(
                handle.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                u32::try_from(data.len()).unwrap(),
                std::ptr::null_mut(),
                0,
                &raw mut returned,
                std::ptr::null_mut(),
            )
        },
        0
    );
}
