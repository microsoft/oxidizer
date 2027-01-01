// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Automatically initialized per-user discovery registries.
//!
//! Unix prefers `$XDG_RUNTIME_DIR/seismograph`. Without a usable runtime
//! directory, each monitor owns a private randomized directory directly under
//! `/tmp`. Clients can discover these monitors only if they see the same `/tmp`.
//! Windows uses the user's local application-data directory.
//! No administrator setup is required. Discovery aggregates accessible
//! registries while retaining owner and administrator access checks.
//! Windows registries require direct local-disk paths; network locations,
//! substituted drives, and reparse-point ancestors are rejected before probing.

use std::io;
use std::path::{Path, PathBuf};

use crate::Error;
use crate::io::{DirectoryGuard, MonitorIo};
use crate::monitor::{MonitorDescriptor, MonitorOwner};

/// A private monitor directory retained open with verified OS access control.
#[derive(Debug)]
pub struct Directory {
    path: PathBuf,
    owner: MonitorOwner,
    io: MonitorIo,
    #[cfg(unix)]
    from_xdg: bool,
    _guard: DirectoryGuard,
}

impl Directory {
    /// Creates or opens the current user's registry without administrator setup.
    ///
    /// A Unix temporary fallback is private to this handle and removed on drop.
    /// Retain the directory until its listener and descriptor have been removed.
    ///
    /// # Errors
    ///
    /// Fails for unsafe ownership/permissions, unavailable user storage, or I/O errors.
    pub fn current(io: &MonitorIo) -> Result<Self, Error> {
        let owner = io.current_owner().map_err(Error::Io)?;
        let (path, guard) = io.current_directory(&owner).map_err(Error::Io)?;
        Ok(Self {
            path,
            owner,
            io: io.clone(),
            #[cfg(unix)]
            from_xdg: guard.is_native_persistent() && !io.is_scoped_native(),
            _guard: guard,
        })
    }

    /// Creates a private temporary registry if this handle came from the Unix runtime directory.
    ///
    /// Use this after a socket or descriptor write fails in the directory from
    /// [`Self::current`]. Scoped native roots, explicitly opened directories,
    /// temporary directories, and mocked directories have no fallback. Keep
    /// the new handle until the monitor stops.
    ///
    /// # Errors
    ///
    /// Returns an error if `/tmp` is unsafe or the private directory cannot be created.
    #[cfg(unix)]
    pub fn temporary_fallback(&self) -> Result<Option<Self>, Error> {
        if !self.from_xdg {
            return Ok(None);
        }
        let (path, guard) = self
            .io
            .create_registry(&self.owner, crate::platform::fallback_directory)
            .map_err(Error::Io)?;
        Ok(Some(Self {
            path,
            owner: self.owner.clone(),
            io: self.io.clone(),
            from_xdg: false,
            _guard: guard,
        }))
    }

    /// Opens a directory and verifies owner-only and administrator access.
    ///
    /// # Errors
    ///
    /// Fails for wrong ownership, redirection, unsafe permissions, or I/O errors.
    pub fn open(io: &MonitorIo, path: &Path, owner: &MonitorOwner) -> Result<Self, Error> {
        let guard = io.open_directory(path, owner).map_err(|source| failure(path, source))?;
        Ok(Self {
            path: path.to_owned(),
            owner: owner.clone(),
            io: io.clone(),
            #[cfg(unix)]
            from_xdg: false,
            _guard: guard,
        })
    }

    /// Returns this directory's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the verified directory owner.
    #[must_use]
    pub const fn owner(&self) -> &MonitorOwner {
        &self.owner
    }

    pub(crate) const fn io(&self) -> &MonitorIo {
        &self.io
    }

    /// Iterates over descriptors, reporting malformed or unreadable entries.
    ///
    /// # Errors
    ///
    /// Fails when enumeration cannot start. Iterator errors identify invalid
    /// entries without hiding valid peers.
    pub fn descriptors(&self) -> Result<impl Iterator<Item = Result<MonitorDescriptor, Error>> + '_, Error> {
        let entries = self.io.entries(&self.path).map_err(|source| failure(&self.path, source))?;
        Ok(entries.into_iter().filter_map(|entry| self.descriptor_entry(entry)))
    }

    fn descriptor_entry(&self, entry: io::Result<PathBuf>) -> Option<Result<MonitorDescriptor, Error>> {
        let path = match entry {
            Ok(path) => path,
            Err(source) => return Some(Err(failure(&self.path, source))),
        };
        if path.extension().is_none_or(|extension| extension != "monitor") {
            return None;
        }
        let result = match MonitorDescriptor::read_file(&self.io, &path) {
            Ok(descriptor) if descriptor.owner == self.owner => Ok(descriptor),
            Ok(_) => Err(failure(
                &path,
                io::Error::new(io::ErrorKind::InvalidData, "descriptor owner differs from its directory"),
            )),
            Err(Error::Registry { source, .. }) if source.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => Err(failure(&path, io::Error::new(io::ErrorKind::InvalidData, error))),
        };
        Some(result)
    }
}

/// Opens accessible per-user registries without creating any directories.
///
/// Linux also uses the kernel's Unix-socket table to discover nonstandard XDG
/// locations in the current network and mount namespace. Other Unix systems
/// scan conventional runtime and private temporary registries. Windows
/// administrators aggregate registered profiles' local application data.
///
/// # Errors
///
/// Fails when discovery cannot start. Iterator errors identify unsafe or
/// unreadable registries without hiding other users. Missing directories and
/// ordinary permission denials for other users are skipped.
pub fn directories(io: &MonitorIo) -> Result<impl Iterator<Item = Result<Directory, Error>>, Error> {
    let entries = io.registry_directories().map_err(Error::Io)?;
    let caller = io.current_owner().map_err(Error::Io)?;
    let io = io.clone();
    Ok(entries.into_iter().filter_map(move |entry| {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return Some(Err(Error::Io(error))),
        };
        match Directory::open(&io, &entry.path, &entry.owner) {
            Ok(directory) => Some(Ok(directory)),
            Err(Error::Registry { source, .. }) if source.kind() == io::ErrorKind::NotFound => None,
            Err(Error::Registry { source, .. })
                if source.kind() == io::ErrorKind::PermissionDenied && source.raw_os_error().is_some() && entry.owner != caller =>
            {
                None
            }
            Err(error) => Some(Err(error)),
        }
    }))
}

fn failure(path: &Path, source: io::Error) -> Error {
    Error::Registry {
        path: path.to_owned(),
        source,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::io::IoOperation;
    use crate::monitor::{InstanceId, MonitorEndpoint};

    #[cfg(unix)]
    #[test]
    fn only_a_current_runtime_registry_can_fall_back_to_a_private_temporary_directory() {
        let (io, control) = MonitorIo::new_mocked();
        let owner = io.current_owner().unwrap();
        let root = io.current_exe().unwrap().parent().unwrap().to_owned();
        let opened = Directory::open(&io, &root, &owner).unwrap();
        assert!(opened.temporary_fallback().unwrap().is_none());
        assert!(!control.operations().contains(&IoOperation::CreateDirectory));

        // Simulate the runtime selection, but keep creation and discovery in the same in-memory I/O instance.
        let runtime = Directory { from_xdg: true, ..opened };
        let temporary = runtime.temporary_fallback().unwrap().unwrap();
        assert_eq!(temporary.owner(), &owner);
        assert_eq!(temporary.path(), root.join(owner.to_string()));
        assert!(temporary.temporary_fallback().unwrap().is_none());
        let found = directories(temporary.io()).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path(), temporary.path());
        assert_eq!(found[0].owner(), &owner);
        assert!(Directory::current(&io).unwrap().temporary_fallback().unwrap().is_none());

        control.set_owner(other_owner(&owner));
        assert_eq!(kind(runtime.temporary_fallback().unwrap_err()), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "native filesystem access is unsupported under Miri")]
    fn scoped_native_registry_has_no_temporary_fallback() {
        use std::os::unix::fs::PermissionsExt as _;

        let permissions = std::fs::Permissions::from_mode(0o700);
        let temporary = tempfile::Builder::new()
            .permissions(permissions.clone())
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::set_permissions(temporary.path(), permissions).unwrap();
        let io = MonitorIo::new_native_in(temporary.path().to_owned());
        let directory = Directory::current(&io).unwrap();

        assert!(directory.temporary_fallback().unwrap().is_none());
    }

    #[test]
    fn directory_cached_owner_mismatch_reports_exact_error() {
        let (io, _) = MonitorIo::new_mocked();
        let mut directory = Directory::current(&io).unwrap();
        let instance_id = InstanceId::from_bytes([8; 16]);
        let descriptor = MonitorDescriptor {
            name: "worker".into(),
            instance: None,
            process_id: 42,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), directory.owner(), 42, instance_id),
            owner: directory.owner.clone(),
        };
        let path = io.publish_descriptor(&directory, &descriptor).unwrap();
        directory.owner = other_owner(&directory.owner);
        let Error::Registry { path: actual_path, source } = directory.descriptor_entry(Ok(path.clone())).unwrap().unwrap_err() else {
            panic!("directory failures must retain their registry context");
        };
        assert_eq!(actual_path, path);
        assert_eq!(source.kind(), io::ErrorKind::InvalidData);
        assert_eq!(source.to_string(), "descriptor owner differs from its directory");
    }

    fn other_owner(owner: &MonitorOwner) -> MonitorOwner {
        match owner {
            MonitorOwner::UnixUser(_) => MonitorOwner::UnixUser(2002),
            MonitorOwner::WindowsSid(_) => MonitorOwner::WindowsSid("S-1-5-21-1-2-3-2002".into()),
        }
    }

    fn kind(error: Error) -> io::ErrorKind {
        match error {
            Error::Registry { source, .. } | Error::Io(source) => source.kind(),
            error => panic!("expected filesystem failure, got {error}"),
        }
    }

    #[test]
    fn enumeration_failures_retain_the_registry_path() {
        let (io, _) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let error = directory
            .descriptor_entry(Err(io::Error::other("enumeration failed")))
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains(&directory.path.display().to_string()));
        assert_eq!(kind(error), io::ErrorKind::Other);
        assert!(directory.descriptor_entry(Ok(directory.path.join("notes"))).is_none());
        assert!(directory.descriptor_entry(Ok(directory.path.join("notes.txt"))).is_none());
    }

    #[test]
    fn vanished_descriptors_are_skipped_but_other_read_errors_are_reported() {
        let (io, control) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        let path = directory.path.join("missing.monitor");
        assert!(directory.descriptor_entry(Ok(path.clone())).is_none());
        control.fail_next(IoOperation::ReadDescriptor, io::ErrorKind::PermissionDenied.into());
        assert_eq!(
            kind(directory.descriptor_entry(Ok(path)).unwrap().unwrap_err()),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn descriptors_cannot_claim_an_owner_different_from_the_registry() {
        let (io, _) = MonitorIo::new_mocked();
        let mut directory = Directory::current(&io).unwrap();
        let instance = InstanceId::from_bytes([8; 16]);
        let descriptor = MonitorDescriptor {
            name: "worker".into(),
            instance: None,
            process_id: 42,
            instance_id: instance,
            owner: directory.owner.clone(),
            endpoint: MonitorEndpoint::for_instance(&directory.path, &directory.owner, 42, instance),
        };
        let path = io.publish_descriptor(&directory, &descriptor).unwrap();
        directory.owner = other_owner(&directory.owner);
        assert_eq!(
            kind(directory.descriptor_entry(Ok(path)).unwrap().unwrap_err()),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn disappearing_registries_do_not_hide_other_entries_or_suppress_real_errors() {
        let (io, control) = MonitorIo::new_mocked();
        Directory::current(&io).unwrap();
        control.fail_next(IoOperation::OpenDirectory, io::ErrorKind::NotFound.into());
        assert_eq!(directories(&io).unwrap().count(), 0);
        for source in [
            io::Error::new(io::ErrorKind::PermissionDenied, "unsafe registry"),
            io::Error::from_raw_os_error(if cfg!(windows) { 5 } else { 13 }),
            io::Error::other("registry unavailable"),
        ] {
            let expected = source.kind();
            control.fail_next(IoOperation::OpenDirectory, source);
            assert_eq!(kind(directories(&io).unwrap().next().unwrap().unwrap_err()), expected);
        }
    }

    #[test]
    fn other_users_permission_denials_are_skipped_only_for_os_access_failures() {
        let (io, control) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        control.set_owner(other_owner(&directory.owner));
        assert_eq!(directories(&io).unwrap().count(), 0);
        control.fail_next(
            IoOperation::OpenDirectory,
            io::Error::new(io::ErrorKind::PermissionDenied, "unsafe foreign registry"),
        );
        assert_eq!(
            kind(directories(&io).unwrap().next().unwrap().unwrap_err()),
            io::ErrorKind::PermissionDenied
        );
        control.fail_next(IoOperation::CurrentOwner, io::Error::other("identity unavailable"));
        assert_eq!(kind(directories(&io).err().unwrap()), io::ErrorKind::Other);
    }

    #[test]
    fn malformed_registry_identities_are_not_silently_dropped() {
        let (io, control) = MonitorIo::new_mocked();
        let directory = Directory::current(&io).unwrap();
        control.put_file(&directory.path.parent().unwrap().join("not-an-owner"), directory.owner, Vec::new());
        let entries = directories(&io).unwrap().collect::<Vec<_>>();
        let valid = entries.iter().filter(|entry| entry.is_ok()).count();
        let errors = entries.into_iter().filter_map(Result::err).map(kind).collect::<Vec<_>>();
        assert_eq!((valid, errors), (1, vec![io::ErrorKind::InvalidData]));
    }
}
