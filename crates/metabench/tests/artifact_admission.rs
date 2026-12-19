// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(missing_docs, reason = "Integration tests")]

use std::fs;

use metabench::__private::artifact_admission;

#[test]
fn private_run_creation_creates_parents_and_rejects_existing_paths() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("runs").join("new-run");

    artifact_admission::create_private_run(&path).unwrap();
    assert!(path.is_dir());
    artifact_admission::create_private_run(&path).unwrap_err();

    let file = directory.path().join("file");
    fs::write(&file, b"preserve me").unwrap();
    artifact_admission::create_private_run(&file.join("run")).unwrap_err();
    assert_eq!(fs::read(file).unwrap(), b"preserve me");
}

#[cfg(unix)]
#[test]
fn json_admission_rejects_symlinks_without_following_them() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("artifact.json");
    let link = directory.path().join("link.json");
    fs::write(&path, b"null").unwrap();
    symlink(&path, &link).unwrap();

    artifact_admission::read_json(&link).unwrap_err();
}

#[cfg(target_os = "linux")]
#[test]
fn json_admission_rejects_fifos_without_waiting_for_a_writer() {
    use std::os::unix::fs::PermissionsExt as _;

    use nix::sys::stat::Mode;
    use nix::unistd::mkfifo;

    let directory = tempfile::tempdir().unwrap();
    let fifo = directory.path().join("artifact.json");
    mkfifo(&fifo, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    assert_eq!(fs::metadata(&fifo).unwrap().permissions().mode() & 0o777, 0o600);

    let error = artifact_admission::read_json(&fifo).unwrap_err();
    assert!(error.contains("regular file"), "{error}");
}

#[cfg(unix)]
#[test]
fn opened_handle_limits_stream_growth_and_ignores_path_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("artifact.json");
    fs::write(&path, b"null").unwrap();

    let file = artifact_admission::open_file(&path).unwrap();
    assert_eq!(file.length().unwrap(), 4);
    fs::write(&path, b"null      ").unwrap();
    assert!(
        file.read_bounded_stream(&path, 4).unwrap_err().contains("stream exceeds"),
        "the stream limit must observe bytes appended after admission"
    );

    artifact_admission::open_file(&path)
        .unwrap()
        .read_bounded(&path, 4)
        .expect_err("a newly admitted oversized file must be rejected");

    fs::write(&path, b"null").unwrap();
    let file = artifact_admission::open_file(&path).unwrap();
    fs::rename(&path, directory.path().join("original.json")).unwrap();
    fs::write(&path, b"not the opened artifact").unwrap();
    assert_eq!(file.read_bounded(&path, 4).unwrap(), b"null");
}

#[cfg(windows)]
#[test]
fn opened_handle_denies_write_sharing_and_preserves_the_admitted_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("artifact.json");
    fs::write(&path, b"null").unwrap();

    let file = artifact_admission::open_file(&path).unwrap();
    fs::write(&path, b"null      ").unwrap_err();
    assert_eq!(file.read_bounded(&path, 4).unwrap(), b"null");

    fs::write(&path, b"null      ").unwrap();
    artifact_admission::open_file(&path)
        .unwrap()
        .read_bounded(&path, 4)
        .expect_err("a newly admitted oversized file must be rejected");
}

#[cfg(unix)]
#[test]
fn artifact_run_directories_are_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let paths = artifact_admission::create_run(
        &directory.path().join("target"),
        &directory.path().join("criterion"),
        &directory.path().join("gungraun"),
    )
    .unwrap();

    for path in paths {
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o700);
    }
}

#[test]
fn hardware_artifact_admission_rejects_invalid_and_oversized_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("artifact");
    for csv in [false, true] {
        fs::write(&path, [0xff]).unwrap();
        let result = if csv {
            artifact_admission::read_vtune(&path, directory.path())
        } else {
            artifact_admission::read_perf(&path, directory.path())
        };
        result.unwrap_err();

        fs::File::create(&path)
            .unwrap()
            .set_len(artifact_admission::MAX_JSON_BYTES + 1)
            .unwrap();
        let result = if csv {
            artifact_admission::read_vtune(&path, directory.path())
        } else {
            artifact_admission::read_perf(&path, directory.path())
        };
        assert!(result.unwrap_err().contains("limit"), "oversized artifacts must report the limit");
    }
}

#[cfg(unix)]
#[test]
fn hardware_artifact_admission_rejects_symlinks_and_fifos() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    for csv in [false, true] {
        let path = directory.path().join(if csv { "vtune.csv" } else { "perf.json" });
        let contents = if csv {
            b"Hardware Event Type,Hardware Event Count:Self\nINST_RETIRED.ANY,1\n".as_slice()
        } else {
            b"{\"counter-value\":\"1\",\"event\":\"cycles:u\"}\n".as_slice()
        };
        fs::write(&path, contents).unwrap();

        let direct = if csv {
            artifact_admission::read_vtune(&path, directory.path())
        } else {
            artifact_admission::read_perf(&path, directory.path())
        };
        direct.unwrap();

        let link = directory.path().join(if csv { "vtune-link" } else { "perf-link" });
        symlink(&path, &link).unwrap();
        let result = if csv {
            artifact_admission::read_vtune(&link, directory.path())
        } else {
            artifact_admission::read_perf(&link, directory.path())
        };
        let error = result.unwrap_err();
        let link_text = link.to_string_lossy();
        assert!(
            error.contains("failed to access artifact") && error.contains(link_text.as_ref()),
            "{error}"
        );

        #[cfg(target_os = "linux")]
        {
            use nix::sys::stat::Mode;
            use nix::unistd::mkfifo;

            let fifo = directory.path().join(if csv { "vtune-fifo" } else { "perf-fifo" });
            mkfifo(&fifo, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
            let result = if csv {
                artifact_admission::read_vtune(&fifo, directory.path())
            } else {
                artifact_admission::read_perf(&fifo, directory.path())
            };
            assert!(result.unwrap_err().contains("regular file"));
        }
    }
}

#[cfg(unix)]
#[test]
fn discovery_skips_symlinks_and_sorts_regular_summaries() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("b")).unwrap();
    fs::create_dir_all(directory.path().join("a")).unwrap();
    fs::write(directory.path().join("b/summary.json"), "{}").unwrap();
    fs::write(directory.path().join("a/summary.json"), "{}").unwrap();
    symlink(directory.path().join("a"), directory.path().join("linked")).unwrap();

    assert_eq!(
        artifact_admission::find_summaries(directory.path()).unwrap(),
        [directory.path().join("a/summary.json"), directory.path().join("b/summary.json")]
    );
}

#[test]
fn allocation_artifact_admission_rejects_oversized_json() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("allocation.json");
    fs::File::create(&path)
        .unwrap()
        .set_len(artifact_admission::MAX_JSON_BYTES + 1)
        .unwrap();

    assert!(artifact_admission::read_allocation(&path).unwrap_err().contains("limit"));
    artifact_admission::read_json(directory.path()).unwrap_err();
}
