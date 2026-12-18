// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the command-line interface.

use std::process::Command;

fn seismograph() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_seismograph"));
    // Plain diagnostics keep the captured stderr independent of the caller's color settings.
    command.env("NO_COLOR", "1").env_remove("CLICOLOR_FORCE");
    command
}

#[test]
#[cfg_attr(miri, ignore = "subprocess behavior is exercised by native tests")]
fn command_list_matches_enabled_features() {
    let result = seismograph().arg("--help").output().unwrap();
    assert!(result.status.success());
    let help = String::from_utf8(result.stdout).unwrap();
    let listed = |name| help.lines().any(|line| line.split_whitespace().next() == Some(name));
    assert!(listed("hotspot"));
    assert!(listed("capture"));
    assert!(listed("list"));
    assert_eq!(listed("monitor"), cfg!(feature = "monitor"));
    assert_eq!(listed("view"), cfg!(feature = "monitor"));
}

#[test]
#[cfg_attr(miri, ignore = "subprocess and filesystem behavior are exercised by native tests")]
fn hotspot_exits_with_code_two_when_snapshot_is_missing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing snapshot.seismograph");

    let output = seismograph().arg("hotspot").arg(&path).output().unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(&format!("snapshot file '{}'", path.display())), "{stderr}");
}
