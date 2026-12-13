// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn temporary_replacements_are_independent_readable_and_removed_on_rollback() {
    let directory = tempfile::tempdir_in(".").unwrap();
    let target = directory.path().join("data.idx");
    fs::write(&target, b"old index").unwrap();
    let (first, mut first_file) = Replacement::begin(&target).unwrap();
    let (second, mut second_file) = Replacement::begin(&target).unwrap();
    assert_ne!(first.temporary, second.temporary);
    assert_eq!(first.temporary.parent(), target.parent());
    first_file.write_all(b"first replacement").unwrap();
    second_file.write_all(b"second replacement").unwrap();
    first_file.seek(SeekFrom::Start(0)).unwrap();
    let mut contents = Vec::new();
    first_file.read_to_end(&mut contents).unwrap();
    assert_eq!(contents, b"first replacement");
    assert_eq!(fs::read(&second.temporary).unwrap(), b"second replacement");
    assert_eq!(fs::read(&target).unwrap(), b"old index");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(first_file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    let first_path = first.temporary.clone();
    let second_path = second.temporary.clone();
    drop(first_file);
    drop(first);
    assert!(!first_path.exists());
    assert!(second_path.exists(), "rolling back one write preserves the other");
    second.commit(&second_file).unwrap();
    assert!(!second_path.exists());
    assert_eq!(fs::read(&target).unwrap(), b"second replacement");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn failed_rename_preserves_the_target_and_removes_the_temporary_file() {
    let directory = tempfile::tempdir_in(".").unwrap();
    let target = directory.path().join("data.idx");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), b"untouched").unwrap();
    let (replacement, mut file) = Replacement::begin(&target).unwrap();
    let temporary = replacement.temporary.clone();
    file.write_all(b"new index").unwrap();
    let error = replacement.commit(&file).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::Io(_)), "{error}");
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"untouched");
    assert!(!temporary.exists());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn missing_parent_and_nameless_paths_keep_the_underlying_error() {
    let directory = tempfile::tempdir_in(".").unwrap();
    let target = directory.path().join("missing/data.idx");
    let error = Replacement::begin(&target).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::NotFound));
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);

    let error = Replacement::begin(Path::new("")).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::InvalidInput));
    assert_eq!(error.into_io_error().unwrap().to_string(), "an index path must name a file");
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
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn failed_path_rebuilds_preserve_the_old_index_and_remove_partial_replacements() {
    let directory = tempfile::tempdir_in(".").unwrap();
    let source_path = directory.path().join("source.csv");
    let target = directory.path().join("index.idx");
    let mut source = b"a,b\n".repeat(900);
    source.extend_from_slice(b"\"unterminated");
    fs::write(&source_path, source).unwrap();
    for streaming in [false, true] {
        fs::write(&target, b"previous usable index").unwrap();
        let error = if streaming {
            create_path(&source_path, &target, IndexOptions::default()).err().unwrap()
        } else {
            CsvIndex::build_path(&source_path, &target, IndexOptions::default()).unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert_eq!(fs::read(&target).unwrap(), b"previous usable index");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn temporary_names_are_hidden_and_retry_the_last_available_slot() {
    let directory = tempfile::tempdir_in(".").unwrap();
    let target = directory.path().join("data.idx");
    let attempts = std::cell::Cell::new(0);
    for token in 0..u64::from(TEMPORARY_ATTEMPTS - 1) {
        fs::write(directory.path().join(format!(".data.idx.test-{token:016x}.tmp")), b"occupied").unwrap();
    }
    let (replacement, file) = Replacement::begin_with_tokens(&target, "test", |attempt| {
        attempts.set(attempts.get() + 1);
        u64::from(attempt)
    })
    .unwrap();
    assert_eq!(attempts.get(), TEMPORARY_ATTEMPTS);
    assert_eq!(
        replacement.temporary.file_name().unwrap(),
        format!(".data.idx.test-{:016x}.tmp", TEMPORARY_ATTEMPTS - 1).as_str()
    );
    drop(file);
    drop(replacement);
    attempts.set(0);
    let error = Replacement::begin_with_tokens(&target, "test", |_| {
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
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn failed_sync_rolls_back_before_attempting_the_rename() {
    let directory = tempfile::tempdir_in(".").unwrap();
    let target = directory.path().join("data.idx");
    fs::write(&target, b"old index").unwrap();
    let (replacement, mut file) = Replacement::begin(&target).unwrap();
    let temporary = replacement.temporary.clone();
    file.write_all(b"new index").unwrap();
    let unsyncable = File::open("/dev/null").unwrap();
    let error = replacement.commit(&unsyncable).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    assert_eq!(fs::read(&target).unwrap(), b"old index");
    assert!(!temporary.exists());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn temporary_names_reserve_exactly_the_bytes_they_use_without_regrowth() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("data.idx");
    let (replacement, file) = Replacement::begin_with_tokens(&target, "test", |_| 7).unwrap();
    let length = replacement.temporary.file_name().unwrap().len();
    assert_eq!(TEMP_NAME_CAPACITIES.get(), Some((length, length)));
    drop(file);
    drop(replacement);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn retries_visit_consecutive_tickets_instead_of_exhausting_only_the_occupied_parity() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("data.idx");
    let seed = 7;
    for ticket in (0..u64::from(TEMPORARY_ATTEMPTS) * 2).step_by(2) {
        let mut buffer = [0; 40];
        let suffix = format_suffix(&mut buffer, "test", splitmix64(seed + ticket));
        fs::write(directory.path().join(format!(".data.idx{suffix}")), b"occupied").unwrap();
    }
    let counter = AtomicU64::new(0);
    let (replacement, file) = Replacement::begin_with_counter(&target, "test", seed, &counter).unwrap();
    assert_eq!(counter.load(Ordering::Relaxed), 2);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), TEMPORARY_ATTEMPTS as usize + 1);
    drop(file);
    drop(replacement);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests retain Miri coverage"
)]
fn committed_replacements_never_remove_a_new_owner_of_the_old_temporary_name() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("data.idx");
    let (replacement, mut file) = Replacement::begin(&target).unwrap();
    let temporary = replacement.temporary.clone();
    file.write_all(b"committed index").unwrap();
    replacement
        .commit_with(&file, |path| {
            fs::write(path, b"another writer now owns this name").unwrap();
        })
        .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"committed index");
    assert_eq!(fs::read(&temporary).unwrap(), b"another writer now owns this name");
}
