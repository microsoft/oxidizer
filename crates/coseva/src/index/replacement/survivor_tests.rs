// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Barrier};
use std::thread;

use super::*;
use crate::ErrorKind;

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn temporary_replacements_are_independent_readable_and_removed_on_rollback() {
    let directory = tempfile::tempdir().unwrap();
    let canonical_directory = fs::canonicalize(directory.path()).unwrap();
    let target = directory.path().join("data.idx");
    fs::write(&target, b"old index").unwrap();
    let mut first = Replacement::begin(&target).unwrap();
    let mut second = Replacement::begin(&target).unwrap();
    assert_ne!(first.temporary, second.temporary);
    assert_eq!(first.target, canonical_directory.join("data.idx"));
    assert_eq!(first.temporary.parent(), Some(canonical_directory.as_path()));
    assert_eq!(first.temporary.parent(), first.target.parent());
    first.file_mut().write_all(b"first replacement").unwrap();
    second.file_mut().write_all(b"second replacement").unwrap();
    first.file_mut().seek(SeekFrom::Start(0)).unwrap();
    let mut contents = Vec::new();
    first.file_mut().read_to_end(&mut contents).unwrap();
    assert_eq!(contents, b"first replacement");
    assert_eq!(fs::read(&second.temporary).unwrap(), b"second replacement");
    assert_eq!(fs::read(&target).unwrap(), b"old index");
    #[cfg(unix)]
    assert_eq!(first.file_mut().metadata().unwrap().permissions().mode() & 0o777, 0o600);

    let first_path = first.temporary.clone();
    let second_path = second.temporary.clone();
    drop(first);
    assert!(!first_path.exists());
    assert!(second_path.exists(), "rolling back one write preserves the other");
    second.commit().unwrap();
    assert!(!second_path.exists());
    assert_eq!(fs::read(&target).unwrap(), b"second replacement");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn failed_rename_preserves_the_target_and_removes_the_temporary_file() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("data.idx");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), b"untouched").unwrap();
    let mut replacement = Replacement::begin(&target).unwrap();
    let temporary = replacement.temporary.clone();
    replacement.file_mut().write_all(b"new index").unwrap();
    let error = replacement.commit().unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::Io(_)), "{error}");
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"untouched");
    assert!(!temporary.exists());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn missing_parent_paths_keep_the_underlying_error() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("missing/data.idx");
    let error = Replacement::begin(&target).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::NotFound));
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn suffixes_keep_the_entire_random_token_including_leading_zeroes() {
    let mut buffer = [0; 40];
    assert_eq!(
        format_suffix(&mut buffer, "123", 0x0123_4567_89AB_CDEF),
        ".123-0123456789abcdef.tmp"
    );
    assert_eq!(format_suffix(&mut buffer, "123", 1), ".123-0000000000000001.tmp");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn temporary_names_are_hidden_and_retry_the_last_available_slot() {
    let directory = tempfile::tempdir().unwrap();
    let canonical_directory = fs::canonicalize(directory.path()).unwrap();
    let name = OsStr::new("data.idx");
    let attempts = Cell::new(0);
    for token in 0..u64::from(TEMPORARY_ATTEMPTS - 1) {
        fs::write(directory.path().join(format!(".data.idx.test-{token:016x}.tmp")), b"occupied").unwrap();
    }
    let replacement = Replacement::begin_with_tokens(&canonical_directory, name, "test", |attempt| {
        attempts.set(attempts.get() + 1);
        u64::from(attempt)
    })
    .unwrap();
    assert_eq!(attempts.get(), TEMPORARY_ATTEMPTS);
    assert_eq!(
        replacement.temporary.file_name().unwrap(),
        format!(".data.idx.test-{:016x}.tmp", TEMPORARY_ATTEMPTS - 1).as_str()
    );
    drop(replacement);
    attempts.set(0);
    let error = Replacement::begin_with_tokens(&canonical_directory, name, "test", |_| {
        attempts.set(attempts.get() + 1);
        0
    })
    .err()
    .unwrap();
    assert_eq!(attempts.get(), TEMPORARY_ATTEMPTS);
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::AlreadyExists));
    assert_eq!(error.into_io_error().unwrap().to_string(), "no unused temporary index name");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 63);
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn failed_sync_rolls_back_before_attempting_the_rename() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("data.idx");
    fs::write(&target, b"old index").unwrap();
    let mut replacement = Replacement::begin(&target).unwrap();
    let temporary = replacement.temporary.clone();
    replacement.file_mut().write_all(b"new index").unwrap();
    let error = replacement
        .sync_with(|_| Err(io::Error::other("injected sync failure")))
        .err()
        .unwrap();
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    assert_eq!(fs::read(&target).unwrap(), b"old index");
    assert!(!temporary.exists());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn temporary_names_reserve_sufficient_capacity_without_regrowth() {
    let directory = tempfile::tempdir().unwrap();
    let canonical_directory = fs::canonicalize(directory.path()).unwrap();
    let replacement = Replacement::begin_with_tokens(&canonical_directory, OsStr::new("data.idx"), "test", |_| 7).unwrap();
    let length = replacement.temporary.file_name().unwrap().len();
    let (before, after) = TEMP_NAME_CAPACITIES.get().expect("capacity probe recorded");
    assert!(before >= length, "initial capacity {before} should hold {length} bytes");
    assert_eq!(after, before, "pushing the temporary name should not reallocate");
    drop(replacement);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn concurrent_replacements_use_distinct_temporary_files_and_isolate_rollback() {
    const WORKERS: usize = 4;
    let directory = tempfile::tempdir().expect("temporary directory");
    let target = Arc::new(directory.path().join("data.idx"));
    fs::write(target.as_ref(), b"prior index").expect("write prior index");
    let start = Arc::new(Barrier::new(WORKERS));
    let opened = Arc::new(Barrier::new(WORKERS));
    let rolled_back = Arc::new(Barrier::new(WORKERS));

    let mut handles = Vec::with_capacity(WORKERS);
    for worker in 0..WORKERS {
        let target = Arc::clone(&target);
        let start = Arc::clone(&start);
        let opened = Arc::clone(&opened);
        let rolled_back = Arc::clone(&rolled_back);
        handles.push(thread::spawn(move || {
            start.wait();
            let mut replacement = Replacement::begin(target.as_ref()).expect("begin replacement");
            let temp_path = replacement.temporary.clone();
            let payload = format!("worker-{worker}");
            replacement.file_mut().write_all(payload.as_bytes()).expect("write temp payload");
            opened.wait();
            if worker == 0 {
                // Wait until peer workers have rolled back before committing.
                rolled_back.wait();
                assert!(temp_path.exists(), "peer rollbacks must not remove committed candidate");
                replacement.commit().expect("commit winning replacement");
            } else {
                drop(replacement);
                assert!(!temp_path.exists(), "abandoned replacement should be removed");
                rolled_back.wait();
            }
            temp_path
        }));
    }

    let paths: HashSet<_> = handles.into_iter().map(|handle| handle.join().expect("worker completed")).collect();
    assert_eq!(paths.len(), WORKERS, "concurrent threads must obtain distinct temporary paths");
    assert_eq!(fs::read(target.as_ref()).expect("read committed target"), b"worker-0");
    assert_eq!(
        fs::read_dir(directory.path()).expect("read directory").count(),
        1,
        "only the committed target should remain"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn retries_visit_consecutive_tickets_instead_of_exhausting_only_the_occupied_parity() {
    let directory = tempfile::tempdir().unwrap();
    let canonical_directory = fs::canonicalize(directory.path()).unwrap();
    let seed = 7;
    for ticket in (0..u64::from(TEMPORARY_ATTEMPTS) * 2).step_by(2) {
        let mut buffer = [0; 40];
        let suffix = format_suffix(&mut buffer, "test", splitmix64(seed + ticket));
        fs::write(directory.path().join(format!(".data.idx{suffix}")), b"occupied").unwrap();
    }
    let counter = AtomicU64::new(0);
    let replacement = Replacement::begin_with_counter(&canonical_directory, OsStr::new("data.idx"), "test", seed, &counter).unwrap();
    assert_eq!(counter.load(Ordering::Relaxed), 2);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), TEMPORARY_ATTEMPTS as usize + 1);
    drop(replacement);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn committed_replacements_never_remove_a_new_owner_of_the_old_temporary_name() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("data.idx");
    let mut replacement = Replacement::begin(&target).unwrap();
    let temporary = replacement.temporary.clone();
    replacement.file_mut().write_all(b"committed index").unwrap();
    replacement
        .sync_with(File::sync_all)
        .unwrap()
        .rename_with(|path, target| {
            fs::rename(path, target)?;
            fs::write(path, b"another writer now owns this name")
        })
        .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"committed index");
    assert_eq!(fs::read(&temporary).unwrap(), b"another writer now owns this name");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn resolve_target_anchors_relative_filenames_to_the_current_directory() {
    assert_eq!(parent_directory(Path::new("data.idx")), Path::new("."));
    let (directory, name) = resolve_target(Path::new("data.idx")).unwrap();
    assert_eq!(directory, fs::canonicalize(".").unwrap());
    assert_eq!(name, OsStr::new("data.idx"));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn begin_propagates_non_collision_open_errors_inside_the_resolved_directory() {
    let directory = tempfile::tempdir().unwrap();
    let not_a_directory = directory.path().join("regular-file");
    fs::write(&not_a_directory, b"not a directory").unwrap();
    let error = Replacement::begin(&not_a_directory.join("data.idx")).err().unwrap();
    assert!(matches!(error.kind(), ErrorKind::Io(_)), "{error}");
    assert_ne!(error.kind(), ErrorKind::Io(io::ErrorKind::AlreadyExists));
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn replacement_binds_the_resolved_directory_across_commit_and_rollback() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let dir_a = root.path().join("a");
    let dir_b = root.path().join("b");
    let link = root.path().join("active");
    fs::create_dir(&dir_a).unwrap();
    fs::create_dir(&dir_b).unwrap();
    let canonical_a = fs::canonicalize(&dir_a).unwrap();

    // Commit stays in the directory bound by `begin()` even after the parent symlink moves.
    symlink(&dir_a, &link).unwrap();
    let mut replacement = Replacement::begin(&link.join("data.idx")).unwrap();
    assert_eq!(replacement.target, canonical_a.join("data.idx"));
    assert_eq!(replacement.temporary.parent(), Some(canonical_a.as_path()));
    fs::remove_file(&link).unwrap();
    symlink(&dir_b, &link).unwrap();
    replacement.file_mut().write_all(b"bound commit").unwrap();
    replacement.commit().unwrap();
    assert_eq!(fs::read(dir_a.join("data.idx")).unwrap(), b"bound commit");
    assert_eq!(fs::read_dir(&dir_a).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&dir_b).unwrap().count(), 0);

    // Rollback removes the temporary file from the originally bound directory after repointing.
    fs::remove_file(&link).unwrap();
    symlink(&dir_a, &link).unwrap();
    let mut replacement = Replacement::begin(&link.join("rollback.idx")).unwrap();
    let temporary = replacement.temporary.clone();
    replacement.file_mut().write_all(b"abandoned").unwrap();
    fs::remove_file(&link).unwrap();
    symlink(&dir_b, &link).unwrap();
    drop(replacement);
    assert!(!temporary.exists());
    assert_eq!(fs::read_dir(&dir_a).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&dir_b).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn sync_parent_directory_ignores_unopenable_paths() {
    let root = tempfile::tempdir().unwrap();
    sync_parent_directory(&root.path().join("missing-directory"));
}
