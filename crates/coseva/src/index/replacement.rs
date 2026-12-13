// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use core::cell::Cell;
use core::str;
use core::sync::atomic::{AtomicU64, Ordering};
use std::ffi::OsString;
use std::hash::{BuildHasher, RandomState};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::{fs, process};

use super::*;
#[cfg(test)]
#[path = "replacement_tests.rs"]
mod survivor_tests;

/// How many temporary names to try before giving up, so a directory full of
/// stale names cannot keep a write looping.
const TEMPORARY_ATTEMPTS: u32 = 64;

static SEED_AND_PID: OnceLock<(u64, String)> = OnceLock::new();
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
std::thread_local! {
    static TEMP_NAME_CAPACITIES: Cell<Option<(usize, usize)>> =
        const { Cell::new(None) };
}

fn seed_and_pid() -> &'static (u64, String) {
    SEED_AND_PID.get_or_init(|| {
        // #[gamma::skip(literal.int_increment, reason = "the hash input is an arbitrary fixed domain tag under a fresh RandomState, not a required deterministic seed")]
        let seed = RandomState::new().hash_one(0u64);
        (seed, process::id().to_string())
    })
}

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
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
    str::from_utf8(&buf[..len]).expect("ASCII suffix")
}

/// A new file that will atomically replace the file at a path.
///
/// Creation places the file beside the target so renaming stays on one file
/// system. Opening a fresh file avoids existing files and links. On Unix, only
/// the owner can read or write the file. If you drop this value before commit,
/// it deletes the temporary file.
pub(super) struct Replacement {
    target: PathBuf,
    temporary: PathBuf,
    committed: bool,
}

impl Replacement {
    /// Create a temporary file that will replace `target`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when `target` names no file or the temporary file
    /// cannot be created.
    pub(super) fn begin(target: &Path) -> Result<(Self, File), Error> {
        let (seed, pid) = seed_and_pid();
        Self::begin_with_counter(target, pid, *seed, &TEMP_COUNTER)
    }

    fn begin_with_counter(target: &Path, pid: &str, seed: u64, counter: &AtomicU64) -> Result<(Self, File), Error> {
        Self::begin_with_tokens(target, pid, |_| {
            let seq = counter.fetch_add(1, Ordering::Relaxed);
            splitmix64(seed.wrapping_add(seq))
        })
    }

    fn begin_with_tokens(target: &Path, pid: &str, mut token: impl FnMut(u32) -> u64) -> Result<(Self, File), Error> {
        let name = target
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "an index path must name a file"))?;
        let directory = target.parent().expect("a file name has a parent path");
        // #[gamma::skip(literal.int_increment, reason = "format_suffix overwrites every returned byte and never exposes the unused buffer suffix")]
        let mut suffix_buf = [0u8; 40];
        for attempt in 0..TEMPORARY_ATTEMPTS {
            let suffix = format_suffix(&mut suffix_buf, pid, token(attempt));
            let mut temporary = OsString::with_capacity(1 + name.len() + suffix.len());
            #[cfg(test)]
            let initial_capacity = temporary.capacity();
            temporary.push(".");
            temporary.push(name);
            temporary.push(suffix);
            #[cfg(test)]
            TEMP_NAME_CAPACITIES.set(Some((initial_capacity, temporary.capacity())));
            let temporary = directory.join(temporary);
            let mut options = OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            match options.open(&temporary) {
                Ok(file) => {
                    let replacement = Self {
                        target: target.to_path_buf(),
                        temporary,
                        committed: false,
                    };
                    return Ok((replacement, file));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "no unused temporary index name").into())
    }

    #[cfg(test)]
    fn begin_with_names(target: &Path, names: &RandomState) -> Result<(Self, File), Error> {
        Self::begin_with_tokens(target, &process::id().to_string(), |attempt| names.hash_one(attempt))
    }

    /// Sync `file` from [`Self::begin`] to disk and rename it over the target.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if syncing or renaming `file` fails. The target
    /// stays unchanged on error.
    pub(super) fn commit(self, file: &File) -> Result<(), Error> {
        self.commit_with(file, |_| {})
    }

    fn commit_with(self, file: &File, after_rename: impl FnOnce(&Path)) -> Result<(), Error> {
        let mut replacement = self;
        file.sync_all()?;
        fs::rename(&replacement.temporary, &replacement.target)?;
        replacement.committed = true;
        after_rename(&replacement.temporary);
        Ok(())
    }
}

impl Drop for Replacement {
    fn drop(&mut self) {
        if !self.committed {
            // The write has already failed; that error matters more than one
            // from cleaning up after it.
            drop(fs::remove_file(&self.temporary));
        }
    }
}

#[cfg(test)]
mod tests {
    use core::slice;
    use std::{error, panic};

    use super::*;
    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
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
        let (replacement, mut file) = Replacement::begin_with_names(&target, &names).expect("retry past occupied names");
        file.write_all(b"complete index").expect("write replacement");
        replacement.commit(&file).expect("commit replacement");
        assert_eq!(fs::read(&target).expect("completed index"), b"complete index");
        assert_eq!(fs::read(&collisions[33]).expect("adjacent occupied name"), b"untouched");
    }

    #[test]
    fn paths_without_a_file_name_are_rejected() {
        for path in [Path::new(""), Path::new("/")] {
            let error = Replacement::begin(path).err().expect("invalid path");
            assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::InvalidInput));
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
    )]
    fn abandoned_writes_preserve_the_target_and_remove_temporary_files() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("data.idx");
        fs::write(&target, b"prior index").unwrap();
        for panic in [false, true] {
            let outcome = panic::catch_unwind(|| -> io::Result<()> {
                let (_replacement, mut file) = Replacement::begin(&target).unwrap();
                file.write_all(b"partial replacement")?;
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
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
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
}
