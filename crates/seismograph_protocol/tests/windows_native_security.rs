// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Windows registry ACL and reparse-point security.

#![cfg(all(windows, feature = "test-util"))]
#![expect(clippy::unwrap_used, reason = "native integration fixtures panic with test setup diagnostics")]

use std::ffi::{OsStr, c_void};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::Path;
use std::{fs, io, ptr};

use seismograph_protocol::Error;
use seismograph_protocol::discovery::Directory;
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor, MonitorEndpoint, MonitorOwner};
use seismograph_protocol::transport::{Connection, Listener};
use windows_sys::Win32::Foundation::{GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AccessCheck, CreateRestrictedToken, DACL_SECURITY_INFORMATION, DISABLE_MAX_PRIVILEGE, GENERIC_MAPPING, GROUP_SECURITY_INFORMATION,
    ImpersonateLoggedOnUser, OWNER_SECURITY_INFORMATION, PRIVILEGE_SET, RevertToSelf, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES,
    TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken};

const ADMINISTRATORS_SID: &str = "S-1-5-32-544";
const SYSTEM_SID: &str = "S-1-5-18";

/// Owns a native security allocation until the dependent Windows call ends.
#[derive(Debug)]
struct LocalAllocation(*mut c_void);

impl LocalAllocation {
    /// Returns the allocation for synchronous Windows security APIs.
    const fn pointer(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: callers construct this type only from successful Windows APIs
        // that return allocations released with LocalFree, with no other owner.
        unsafe { LocalFree(self.0) };
    }
}

/// Ends restricted-token impersonation on the creating thread when dropped.
///
/// The fixture assumes the thread has no outer impersonation. Dropping it
/// returns the thread to the process identity.
#[derive(Debug)]
struct RestrictedIdentity {
    // The pseudo-handle is valid only while this guard remains on its creating thread.
    thread: HANDLE,
    // Windows impersonation state belongs to the thread that creates this guard.
    _not_send: PhantomData<*const ()>,
}

impl Drop for RestrictedIdentity {
    fn drop(&mut self) {
        // SAFETY: construction impersonates on this thread, and the fixture assumes
        // no outer impersonation, so RevertToSelf returns this thread to the process identity.
        assert_ne!(unsafe { RevertToSelf() }, 0);
    }
}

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
#[cfg_attr(miri, ignore = "native registry ACL calls use Windows FFI")]
fn registry_directory_rejects_a_regular_file_without_modifying_it() {
    let temporary = tempfile::tempdir().unwrap();
    let io = MonitorIo::new_native_in(temporary.path().to_owned());
    let directory = Directory::current(&io).unwrap();
    let path = directory.path().to_owned();
    drop(directory);
    fs::remove_dir(&path).unwrap();
    let original = b"existing registry path contents";
    fs::write(&path, original).unwrap();

    let _ = Directory::current(&io).unwrap_err();
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
#[cfg_attr(miri, ignore = "native directory enumeration uses Windows FFI")]
fn native_directory_enumerates_multiple_pages_of_descriptors() {
    let temporary = tempfile::tempdir().unwrap();
    let io = MonitorIo::new_native_in(temporary.path().to_owned());
    let owner = io.current_owner().unwrap();
    let directory = Directory::current(&io).unwrap();
    let mut expected = std::collections::HashSet::new();

    // The canonical descriptor filenames make the directory entries exceed the
    // 8 KiB native enumeration buffer, so discovery must continue through
    // multiple FILE_FULL_DIR_INFO pages.
    for index in 0_u8..160 {
        let instance_id = InstanceId::from_bytes([index; 16]);
        let descriptor = MonitorDescriptor {
            name: "windows-directory-enumeration".into(),
            instance: None,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, io.process_id(), instance_id),
            owner: owner.clone(),
            process_id: io.process_id(),
            instance_id,
        };
        descriptor.write_file(&io, directory.path().join(descriptor.file_name())).unwrap();
        assert!(expected.insert(instance_id));
    }

    let discovered = directory.descriptors().unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(discovered.len(), expected.len());
    let actual = discovered
        .into_iter()
        .map(|descriptor| descriptor.instance_id)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(actual, expected);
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
    let security_descriptor = directory_security_descriptor(directory.path()).unwrap();
    let restricted = impersonate_without_allowed_identities(&owner).unwrap();
    let access_token = restricted.access_token().unwrap();
    assert!(access_is_denied(access_token.as_raw_handle(), &security_descriptor).unwrap());
    assert_eq!(
        Connection::connect(&io, &descriptor, std::time::Duration::from_secs(1))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let Err(Error::Registry { source, .. }) = Directory::open(&io, directory.path(), &owner) else {
        panic!("a restricted token must not open the monitor directory");
    };
    assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
#[cfg_attr(miri, ignore = "native registry ACL calls use Windows FFI")]
fn unsafe_registry_permissions_and_owner_types_are_rejected() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("monitor");
    let io = MonitorIo::new_native_in(temporary.path().to_owned());
    let owner = io.current_owner().unwrap();
    create_untrusted_directory(&path, &owner).unwrap();
    let Err(Error::Registry { source, .. }) = Directory::open(&io, &path, &owner) else {
        panic!("untrusted directory permissions must be rejected");
    };
    assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);

    let parent_io = MonitorIo::new_native_in(temporary.path().to_owned());
    let parent = Directory::current(&parent_io).unwrap();
    let Err(Error::Registry { source, .. }) = Directory::open(&parent_io, parent.path(), &MonitorOwner::UnixUser(1001)) else {
        panic!("a Windows registry must reject a non-Windows owner");
    };
    assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
#[cfg_attr(miri, ignore = "native registry ACL inheritance uses Windows FFI")]
fn safe_inherited_user_permissions_do_not_require_reprovisioning() {
    let temporary = tempfile::tempdir().unwrap();
    let io = MonitorIo::new_native_in(temporary.path().to_owned());
    let owner = io.current_owner().unwrap();
    let parent = Directory::current(&io).unwrap();
    let child = parent.path().join("monitor");
    fs::create_dir(&child).unwrap();
    Directory::open(&io, &child, &owner).unwrap();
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

/// Creates a directory that grants read access to unauthenticated users.
fn create_untrusted_directory(path: &Path, owner: &MonitorOwner) -> io::Result<()> {
    let sid = owner_sid(owner)?;
    let sddl = format!("O:{sid}D:P(A;OICI;GA;;;{sid})(A;OICI;GA;;;BA)(A;OICI;GA;;;SY)(A;OICI;GR;;;WD)");
    let text = wide(OsStr::new(&sddl))?;
    let mut descriptor = ptr::null_mut();
    // SAFETY: text is terminated and descriptor is a writable output pointer for
    // the synchronous conversion.
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), SDDL_REVISION_1, &raw mut descriptor, ptr::null_mut()) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    let descriptor = LocalAllocation(descriptor);
    let attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap(),
        lpSecurityDescriptor: descriptor.pointer(),
        bInheritHandle: 0,
    };
    let path = wide(path.as_os_str())?;
    // SAFETY: path is terminated, attributes remains valid for the call, and the
    // security descriptor allocation remains owned until directory creation ends.
    if unsafe { CreateDirectoryW(path.as_ptr(), &raw const attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Replaces this thread's identity with a token lacking trusted monitor SIDs.
fn impersonate_without_allowed_identities(owner: &MonitorOwner) -> io::Result<RestrictedIdentity> {
    let mut sids = Vec::new();
    for sid in [owner_sid(owner)?, ADMINISTRATORS_SID, SYSTEM_SID] {
        let text = wide(OsStr::new(sid))?;
        let mut pointer = ptr::null_mut();
        // SAFETY: text is terminated and pointer is writable for the synchronous conversion.
        if unsafe { ConvertStringSidToSidW(text.as_ptr(), &raw mut pointer) } == 0 {
            return Err(io::Error::last_os_error());
        }
        sids.push(LocalAllocation(pointer));
    }
    let disabled = sids
        .iter()
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid.pointer(),
            Attributes: 0,
        })
        .collect::<Vec<_>>();

    // SAFETY: GetCurrentProcess returns a valid non-owning process pseudo-handle.
    let process = unsafe { GetCurrentProcess() };
    let mut token = ptr::null_mut();
    // SAFETY: process is valid and token is writable for the synchronous call.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY | TOKEN_DUPLICATE, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = owned_handle(token)?;
    let mut restricted = ptr::null_mut();
    // SAFETY: SID and attribute storage outlives token creation, while each
    // omitted SID list is represented by a zero count and ignored pointer.
    if unsafe {
        CreateRestrictedToken(
            token.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            u32::try_from(disabled.len()).unwrap(),
            disabled.as_ptr(),
            0,
            ptr::null(),
            0,
            ptr::null(),
            &raw mut restricted,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let restricted = owned_handle(restricted)?;
    // SAFETY: restricted is a valid token owned until the thread guard is dropped.
    if unsafe { ImpersonateLoggedOnUser(restricted.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: GetCurrentThread returns a valid non-owning pseudo-handle.
    let thread = unsafe { GetCurrentThread() };
    Ok(RestrictedIdentity {
        thread,
        _not_send: PhantomData,
    })
}

impl RestrictedIdentity {
    /// Opens the current thread's restricted impersonation token for access checks.
    fn access_token(&self) -> io::Result<OwnedHandle> {
        let mut token = ptr::null_mut();
        // SAFETY: this guard keeps the impersonation active on its creating
        // thread, and token is writable for the synchronous query.
        if unsafe { OpenThreadToken(self.thread, TOKEN_QUERY, 1, &raw mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        owned_handle(token)
    }
}

/// Reads the registry directory's DACL while the fixture still has owner access.
fn directory_security_descriptor(path: &Path) -> io::Result<LocalAllocation> {
    let path = wide(path.as_os_str())?;
    // SAFETY: path is terminated and the return value becomes the sole owner of
    // a successful handle.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        )
    };
    let handle = owned_handle(handle)?;
    let mut descriptor = ptr::null_mut();
    // SAFETY: handle remains live for the call and descriptor is writable.
    let result = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut descriptor,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(i32::try_from(result).unwrap()));
    }
    if descriptor.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows returned a null directory security descriptor",
        ));
    }
    Ok(LocalAllocation(descriptor))
}

/// Checks a token's access using the registry directory's own security descriptor.
fn access_is_denied(token: HANDLE, descriptor: &LocalAllocation) -> io::Result<bool> {
    let mut privileges = PRIVILEGE_SET::default();
    let mut privileges_length = u32::try_from(std::mem::size_of::<PRIVILEGE_SET>()).unwrap();
    let mut granted = 0;
    let mut status = 0;
    let mapping = GENERIC_MAPPING::default();
    // SAFETY: the token and descriptor remain owned for this synchronous call;
    // all output pointers reference writable local storage of the required size.
    if unsafe {
        AccessCheck(
            descriptor.pointer(),
            token,
            FILE_LIST_DIRECTORY,
            &raw const mapping,
            &raw mut privileges,
            &raw mut privileges_length,
            &raw mut granted,
            &raw mut status,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(status == 0)
}

/// Returns the Windows SID text carried by a monitor owner.
fn owner_sid(owner: &MonitorOwner) -> io::Result<&str> {
    let MonitorOwner::WindowsSid(sid) = owner else {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a Windows monitor requires a Windows user SID",
        ));
    };
    Ok(sid)
}

/// Converts an OS string to a null-terminated UTF-16 Windows string.
fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide = text.encode_wide().collect::<Vec<_>>();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native fixture name contains a null character",
        ));
    }
    wide.push(0);
    Ok(wide)
}

/// Transfers a successful Windows handle to Rust ownership.
fn owned_handle(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: callers pass a fresh owning handle returned by a successful
    // creation or token API, so transferring it exactly once is valid.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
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
