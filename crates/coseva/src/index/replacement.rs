// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use core::cell::Cell;
use core::str;
use core::sync::atomic::{AtomicU64, Ordering};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::{io, process};

use crate::Error;
#[cfg(test)]
mod survivor_tests;

/// Maximum destination base name bytes echoed into the temporary sibling name.
///
/// Leaving room for the leading dot and up to 40 bytes of `.{pid}-{hex}.tmp`
/// keeps every temporary filename well under the 255-byte filesystem limit.
const MAX_TEMP_PREFIX_BYTES: usize = 180;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommitStage {
    Sync,
    Rename,
}

impl core::fmt::Display for CommitStage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Sync => f.write_str("sync"),
            Self::Rename => f.write_str("rename"),
        }
    }
}

#[derive(Debug)]
struct CommitIoError {
    stage: CommitStage,
    cause: io::Error,
}

impl core::fmt::Display for CommitIoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "commit {} failed: {}", self.stage, self.cause)
    }
}

impl std::error::Error for CommitIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[cfg(unix)]
fn sync_parent_directory(directory: &Path) {
    if let Ok(handle) = File::open(directory) {
        let _ = handle.sync_all();
    }
}

#[cold]
#[inline(never)]
fn commit_io_error(stage: CommitStage, cause: io::Error) -> Error {
    let kind = cause.kind();
    Error::io(io::Error::new(kind, CommitIoError { stage, cause }), crate::Location::UNKNOWN)
}

/// How many temporary names to try before giving up, so a directory full of
/// stale names cannot keep a write looping.
const TEMPORARY_ATTEMPTS: u32 = 64;

static SEED_AND_PID: OnceLock<(u64, String)> = OnceLock::new();
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
std::thread_local! {
    static TEMP_NAME_CAPACITIES: Cell<Option<(usize, usize)>> =
        const { Cell::new(None) };
    static TEMP_NAME_PTRS: Cell<Option<(usize, usize)>> =
        const { Cell::new(None) };
}

fn seed_and_pid() -> &'static (u64, String) {
    SEED_AND_PID.get_or_init(|| {
        // #[gamma::skip(literal.int_increment, reason = "the hash input is an arbitrary fixed domain tag under a fresh RandomState, not a required deterministic seed")]
        let seed = RandomState::new().hash_one(0u64);
        (seed, process::id().to_string())
    })
}

const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn format_suffix<'a>(buf: &'a mut [u8; 40], pid: &str, token: u64) -> &'a str {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut len = 0;
    buf[len] = b'.';
    len += 1;
    let pid_bytes = pid.as_bytes();
    buf[len..len + pid_bytes.len()].copy_from_slice(pid_bytes);
    len += pid_bytes.len();
    buf[len] = b'-';
    len += 1;
    for shift in (0..16).rev() {
        buf[len] = HEX[((token >> (shift * 4)) & 0xf) as usize];
        len += 1;
    }
    buf[len..len + 4].copy_from_slice(b".tmp");
    len += 4;
    str::from_utf8(&buf[..len]).expect("complete UTF-8 pid followed by ASCII suffix bytes")
}

/// Allocate one process-local temporary-name token from `counter` and `seed`.
fn next_temp_token(seed: u64, counter: &AtomicU64) -> u64 {
    // Only uniqueness of the sequence ticket matters here; no
    // non-atomic state is synchronized through `counter`.
    let seq = counter.fetch_add(1, Ordering::Relaxed);
    splitmix64(seed.wrapping_add(seq))
}

/// Return the parent directory of `path`, mapping an empty parent to `.`.
pub(super) fn parent_directory(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// `Path::file_name` skips trailing separators and `.` components. Reject
/// those directory-only paths before joining the name to a resolved parent.
pub(super) fn destination_name(path: &Path) -> Option<&OsStr> {
    path.file_name()
        .filter(|name| path.as_os_str().as_encoded_bytes().ends_with(name.as_encoded_bytes()))
}

/// Resolve `target`'s parent directory once and return it with the target file
/// name without following a symlink at `target` itself.
pub(super) fn resolve_target(target: &Path) -> io::Result<(PathBuf, &OsStr)> {
    let name = destination_name(target).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "an index path must name a file"))?;
    let directory = fs::canonicalize(parent_directory(target))?;
    Ok((directory, name))
}

/// A new file that will atomically replace the file at a path.
///
/// Creation resolves the target's parent directory once and places the
/// temporary file beside the target in that directory so creation, renaming,
/// and rollback cleanup stay anchored to the same directory on one file
/// system. Opening a fresh file avoids existing files and links. On Unix, only
/// the owner can read or write the file. If you drop this value before commit,
/// it makes a best-effort attempt to delete the temporary file and ignores any
/// cleanup error.
pub(super) struct Replacement {
    target: PathBuf,
    temporary: PathBuf,
    file: Option<File>,
    committed: bool,
}

/// A staged file that can be renamed but no longer written to.
pub(super) struct SyncedReplacement(Replacement);

impl Replacement {
    /// Create a temporary file that will replace `target`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when `target` names no file, its parent directory
    /// cannot be resolved, or the temporary file cannot be created.
    pub(super) fn begin(target: &Path) -> Result<Self, Error> {
        let (directory, name) = resolve_target(target)?;
        Self::begin_in(&directory, name)
    }

    /// Create a temporary file inside an already-resolved `directory` that
    /// will replace `name`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the temporary file cannot be created.
    pub(super) fn begin_in(directory: &Path, name: &OsStr) -> Result<Self, Error> {
        let (seed, pid) = seed_and_pid();
        Self::begin_with_counter(directory, name, pid, *seed, &TEMP_COUNTER)
    }

    fn begin_with_counter(directory: &Path, name: &OsStr, pid: &str, seed: u64, counter: &AtomicU64) -> Result<Self, Error> {
        // Each attempt draws a distinct monotonic ticket and mixes it with the
        // per-process random seed via `splitmix64` (a bijection on `u64`), so
        // concurrent threads in this process probe disjoint candidate names and
        // `create_new(true)` arbitrates collisions with external files.
        Self::begin_with_tokens(directory, name, pid, |_| next_temp_token(seed, counter))
    }

    fn begin_with_tokens(directory: &Path, name: &OsStr, pid: &str, mut token: impl FnMut(u32) -> u64) -> Result<Self, Error> {
        let target = directory.join(name);
        let temp_prefix = if name.len() <= MAX_TEMP_PREFIX_BYTES {
            name
        } else {
            OsStr::new("coseva")
        };
        // #[gamma::skip(literal.int_increment, reason = "format_suffix overwrites every returned byte and never exposes the unused buffer suffix")]
        let mut suffix_buf = [0u8; 40];
        let suffix_len = 1 + pid.len() + 1 + 16 + 4;
        let mut temporary = PathBuf::with_capacity(directory.as_os_str().len() + 1 + 1 + temp_prefix.len() + suffix_len);
        #[cfg(test)]
        let initial_capacity = temporary.capacity();
        #[cfg(test)]
        let initial_ptr = temporary.as_os_str().as_encoded_bytes().as_ptr() as usize;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let separator = &std::path::MAIN_SEPARATOR_STR[usize::from(
            directory
                .as_os_str()
                .as_encoded_bytes()
                .ends_with(std::path::MAIN_SEPARATOR_STR.as_bytes()),
        )..];
        for attempt in 0..TEMPORARY_ATTEMPTS {
            let suffix = format_suffix(&mut suffix_buf, pid, token(attempt));
            let mut os = temporary.into_os_string();
            os.clear();
            os.push(directory);
            os.push(separator);
            os.push(".");
            os.push(temp_prefix);
            os.push(suffix);
            #[cfg(test)]
            TEMP_NAME_CAPACITIES.set(Some((initial_capacity, os.capacity())));
            #[cfg(test)]
            TEMP_NAME_PTRS.set(Some((initial_ptr, os.as_encoded_bytes().as_ptr() as usize)));
            temporary = PathBuf::from(os);
            match options.open(&temporary) {
                Ok(file) => {
                    return Ok(Self {
                        target,
                        temporary,
                        file: Some(file),
                        committed: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "no unused temporary index name").into())
    }

    #[cfg(test)]
    fn begin_with_names(target: &Path, names: &RandomState) -> Result<Self, Error> {
        let (directory, name) = resolve_target(target)?;
        Self::begin_with_tokens(&directory, name, &process::id().to_string(), |attempt| names.hash_one(attempt))
    }

    /// Borrow the owned temporary file for writing before [`Self::commit`].
    pub(super) fn file_mut(&mut self) -> &mut File {
        self.file
            .as_mut()
            .expect("replacement holds its temporary file until committed or dropped")
    }

    /// Sync the owned temporary file to disk and rename it over the target.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if syncing or renaming the temporary file fails.
    /// The target stays unchanged on error.
    pub(super) fn commit(self) -> Result<(), Error> {
        self.commit_into_file().map(|_file| ())
    }

    /// Sync the owned temporary file to disk, rename it over the target, and
    /// return the committed file handle.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if syncing or renaming the temporary file fails.
    /// The target stays unchanged on error.
    pub(super) fn commit_into_file(self) -> Result<File, Error> {
        self.sync_with(File::sync_all)?.rename_with(|from, to| fs::rename(from, to))
    }

    pub(super) fn sync_with(mut self, sync: impl FnOnce(&File) -> io::Result<()>) -> Result<SyncedReplacement, Error> {
        sync(self.file_mut()).map_err(|error| commit_io_error(CommitStage::Sync, error))?;
        Ok(SyncedReplacement(self))
    }
}

impl SyncedReplacement {
    pub(super) fn rename_with(self, rename: impl FnOnce(&Path, &Path) -> io::Result<()>) -> Result<File, Error> {
        let mut replacement = self.0;
        rename(&replacement.temporary, &replacement.target).map_err(|error| commit_io_error(CommitStage::Rename, error))?;
        replacement.committed = true;
        #[cfg(unix)]
        sync_parent_directory(
            replacement
                .target
                .parent()
                .expect("resolved replacement target has a parent directory"),
        );
        Ok(replacement
            .file
            .take()
            .expect("replacement holds its temporary file until committed or dropped"))
    }
}

impl Drop for Replacement {
    fn drop(&mut self) {
        if !self.committed {
            // Close the owned file handle before removing the temporary path.
            drop(self.file.take());
            // The write has already failed; that error matters more than one
            // from cleaning up after it.
            drop(fs::remove_file(&self.temporary));
        }
    }
}

#[cfg(test)]
mod tests {
    use core::slice;
    use std::collections::HashSet;
    use std::io::Write;
    use std::sync::{Arc, Barrier};
    use std::{error, panic, thread};

    use super::*;
    use crate::ErrorKind;
    use crate::index::{CsvIndex, IndexOptions};
    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn name_collisions_are_bounded_and_never_overwrite_existing_files() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let target = directory.path().join("data.idx");
        let names = RandomState::new();
        let collisions = (0..TEMPORARY_ATTEMPTS)
            .map(|attempt| {
                let path = directory
                    .path()
                    .join(format!(".data.idx.{}-{:016x}.tmp", process::id(), names.hash_one(attempt)));
                fs::write(&path, b"untouched").expect("occupy temporary name");
                path
            })
            .collect::<Vec<_>>();
        let error = Replacement::begin_with_names(&target, &names)
            .err()
            .expect("all temporary names are occupied");
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::AlreadyExists));
        assert_eq!(
            error.into_io_error().expect("underlying collision error").to_string(),
            "no unused temporary index name"
        );
        assert!(!target.exists());
        for path in &collisions {
            assert_eq!(fs::read(path).expect("existing file"), b"untouched");
        }

        fs::remove_file(&collisions[32]).expect("free one temporary name");
        let mut replacement = Replacement::begin_with_names(&target, &names).expect("retry past occupied names");
        replacement.file_mut().write_all(b"complete index").expect("write replacement");
        replacement.commit().expect("commit replacement");
        assert_eq!(fs::read(&target).expect("completed index"), b"complete index");
        assert_eq!(fs::read(&collisions[33]).expect("adjacent occupied name"), b"untouched");
    }

    #[test]
    fn paths_without_a_file_name_are_rejected() {
        for path in [Path::new(""), Path::new("/")] {
            let error = Replacement::begin(path).err().expect("invalid path");
            assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::InvalidInput));
            assert_eq!(
                error.into_io_error().expect("underlying invalid-path error").to_string(),
                "an index path must name a file"
            );
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn abandoned_writes_preserve_the_target_and_remove_temporary_files() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("data.idx");
        fs::write(&target, b"prior index").unwrap();
        for panic in [false, true] {
            let outcome = panic::catch_unwind(|| -> io::Result<()> {
                let mut replacement = Replacement::begin(&target).unwrap();
                replacement.file_mut().write_all(b"partial replacement")?;
                assert!(!panic, "interrupted index generation");
                Err(io::Error::other("injected generation failure"))
            });
            if panic {
                assert!(outcome.is_err());
            } else {
                assert_eq!(outcome.unwrap().unwrap_err().kind(), io::ErrorKind::Other);
            }
            assert_eq!(fs::read(&target).unwrap(), b"prior index");
            let entries = fs::read_dir(directory.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            assert_eq!(entries.as_slice(), slice::from_ref(&target));
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn old_temporary_names_do_not_block_replacement() -> Result<(), Box<dyn error::Error>> {
        let directory = tempfile::tempdir()?;
        let target = directory.path().join("data.idx");
        for attempt in 0..TEMPORARY_ATTEMPTS {
            fs::write(
                directory.path().join(format!(".data.idx.{}-{attempt}.tmp", process::id())),
                b"untouched",
            )?;
        }
        let index = CsvIndex::build(b"city\nBoston\n", IndexOptions::default())?;
        index.save(&target)?;
        assert_eq!(CsvIndex::load(&target)?, index);
        assert_eq!(
            fs::read(directory.path().join(format!(".data.idx.{}-0.tmp", process::id())))?,
            b"untouched"
        );
        Ok(())
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn collision_retries_reuse_the_temporary_path_allocation() {
        let directory = tempfile::tempdir().unwrap();
        let canonical_directory = fs::canonicalize(directory.path()).unwrap();
        let name = OsStr::new("data.idx");
        for token in 0..8u64 {
            fs::write(directory.path().join(format!(".data.idx.test-{token:016x}.tmp")), b"occupied").unwrap();
        }
        let attempts = Cell::new(0u32);
        let replacement = Replacement::begin_with_tokens(&canonical_directory, name, "test", |attempt| {
            attempts.set(attempts.get() + 1);
            u64::from(attempt)
        })
        .unwrap();
        assert_eq!(attempts.get(), 9);
        let (before_cap, after_cap) = TEMP_NAME_CAPACITIES.get().unwrap();
        assert_eq!(before_cap, after_cap);
        let (before_ptr, after_ptr) = TEMP_NAME_PTRS.get().unwrap();
        assert_eq!(before_ptr, after_ptr);
        assert_eq!(replacement.temporary.as_os_str().as_encoded_bytes().as_ptr() as usize, before_ptr);
        assert_eq!(
            replacement.temporary.file_name().unwrap(),
            OsStr::new(".data.idx.test-0000000000000008.tmp")
        );
        drop(replacement);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn long_destination_names_use_a_bounded_temporary_prefix() {
        let directory = tempfile::tempdir().unwrap();
        let canonical_directory = fs::canonicalize(directory.path()).unwrap();
        let long_name = "a".repeat(255);
        let replacement = Replacement::begin_with_tokens(&canonical_directory, OsStr::new(&long_name), "test", |_| 0x1234).unwrap();
        let temp_name = replacement.temporary.file_name().unwrap().to_str().unwrap();
        assert!(temp_name.len() <= 255, "temp filename exceeded 255 bytes: {temp_name}");
        assert_eq!(temp_name, ".coseva.test-0000000000001234.tmp");
        drop(replacement);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn commit_io_errors_distinguish_sync_and_rename_stages() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("sync.idx");
        let replacement = Replacement::begin(&target).unwrap();
        let sync_err = replacement
            .sync_with(|_| Err(io::Error::new(io::ErrorKind::WriteZero, "disk full")))
            .err()
            .unwrap();
        assert_eq!(sync_err.kind(), ErrorKind::Io(io::ErrorKind::WriteZero));
        let sync_source = std::error::Error::source(&sync_err).unwrap();
        assert!(sync_source.to_string().contains("sync"), "{sync_source}");
        assert!(sync_source.source().is_some());

        let dir_target = directory.path().join("rename_target");
        fs::create_dir(&dir_target).unwrap();
        let replacement = Replacement::begin(&dir_target).unwrap();
        let rename_err = replacement.commit().unwrap_err();
        assert!(matches!(rename_err.kind(), ErrorKind::Io(_)));
        let rename_msg = std::error::Error::source(&rename_err).unwrap().to_string();
        assert!(rename_msg.contains("rename"), "{rename_msg}");
    }

    #[test]
    fn concurrent_ticket_allocation_produces_unique_tokens() {
        const WORKERS: usize = 4;
        const PER_WORKER: usize = 16;
        let counter = Arc::new(AtomicU64::new(0));
        let start = Arc::new(Barrier::new(WORKERS));
        let seed = 0x517c_c1b7_2722_0a95;

        let mut handles = Vec::with_capacity(WORKERS);
        for _ in 0..WORKERS {
            let counter = Arc::clone(&counter);
            let start = Arc::clone(&start);
            handles.push(thread::spawn(move || {
                start.wait();
                (0..PER_WORKER).map(|_| next_temp_token(seed, &counter)).collect::<Vec<_>>()
            }));
        }

        let mut tokens = HashSet::with_capacity(WORKERS * PER_WORKER);
        for handle in handles {
            for token in handle.join().unwrap() {
                assert!(tokens.insert(token), "duplicate temporary-name token {token:#x}");
            }
        }
        assert_eq!(tokens.len(), WORKERS * PER_WORKER);
        assert_eq!(counter.load(Ordering::Relaxed), (WORKERS * PER_WORKER) as u64);
    }
}
