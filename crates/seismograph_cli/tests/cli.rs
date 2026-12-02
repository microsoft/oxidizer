// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the command-line interface.

use std::process::Command;

#[test]
#[cfg_attr(miri, ignore = "subprocess behavior is exercised by native tests")]
fn command_list_matches_enabled_features() {
    let result = Command::new(env!("CARGO_BIN_EXE_seismograph")).arg("--help").output().unwrap();
    assert!(result.status.success());
    let help = String::from_utf8(result.stdout).unwrap();
    let listed = |name| help.lines().any(|line| line.split_whitespace().next() == Some(name));
    assert!(listed("hotspot"));
    assert_eq!(listed("capture"), cfg!(feature = "monitor"));
    assert_eq!(listed("list"), cfg!(feature = "monitor"));
    assert_eq!(listed("monitor"), cfg!(feature = "monitor"));
    assert_eq!(listed("view"), cfg!(feature = "monitor"));
}

#[cfg(feature = "monitor")]
#[test]
#[cfg_attr(miri, ignore = "filesystem and subprocess behavior is exercised by native tests")]
fn list_prints_process_identity_columns() {
    let result = Command::new(env!("CARGO_BIN_EXE_seismograph")).arg("list").output().unwrap();
    assert!(result.status.success());
    assert!(
        String::from_utf8(result.stdout)
            .unwrap()
            .starts_with("PROCESS ID\tNAME\tINSTANCE\n")
    );
}

#[cfg(feature = "monitor")]
#[test]
#[cfg_attr(miri, ignore = "filesystem and subprocess behavior is exercised by native tests")]
fn capture_reports_a_missing_process_before_writing_a_snapshot() {
    use std::fs;
    use std::path::PathBuf;

    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("target/seismograph-test-{}-capture", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    let result = Command::new(env!("CARGO_BIN_EXE_seismograph"))
        .arg("capture")
        .arg("timed")
        .arg(u32::MAX.to_string())
        .arg("--duration")
        .arg("0s")
        .arg("--output")
        .arg(directory.join("capture"))
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("failed to target process: no live Seismograph monitor found")
    );
    assert!(!directory.exists());
}

#[cfg(feature = "monitor")]
#[test]
#[cfg_attr(miri, ignore = "terminal detection and subprocess behavior are exercised by native tests")]
fn monitor_rejects_redirected_output() {
    let result = Command::new(env!("CARGO_BIN_EXE_seismograph")).arg("monitor").output().unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8(result.stderr).unwrap().contains("interactive terminal"));
    assert!(result.stdout.is_empty());
}

#[cfg(feature = "monitor")]
#[test]
#[cfg_attr(miri, ignore = "filesystem and subprocess behavior is exercised by native tests")]
fn view_requires_a_path_and_reports_file_errors() {
    use std::fs;
    use std::path::PathBuf;

    let binary = env!("CARGO_BIN_EXE_seismograph");
    let missing_argument = Command::new(binary).arg("view").output().unwrap();
    assert_eq!(missing_argument.status.code(), Some(2));
    assert!(String::from_utf8(missing_argument.stderr).unwrap().contains("<SNAPSHOT-FILE>"));

    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("target/seismograph-test-{}-offline errors", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("missing capture.seismograph");
    let result = Command::new(binary).arg("view").arg(&path).output().unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8(result.stderr).unwrap().contains(&path.display().to_string()));

    fs::write(&path, b"invalid native snapshot").unwrap();
    let result = Command::new(binary).arg("view").arg(&path).output().unwrap();
    assert_eq!(result.status.code(), Some(2));
    fs::remove_dir_all(directory).unwrap();
}
