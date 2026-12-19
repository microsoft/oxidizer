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

#[cfg(feature = "monitor")]
/// Formats stable subprocess output for a stored CLI snapshot.
///
/// Only Clap's platform-specific executable suffix is normalized.
fn transcript(invocation: &str, output: &std::process::Output) -> String {
    // Clap prints the platform executable suffix in usage lines.
    let usage = format!("Usage: seismograph{} ", std::env::consts::EXE_SUFFIX);
    format!(
        "$ seismograph {invocation}\nexit code: {:?}\nstdout: {:?}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr).replace(&usage, "Usage: seismograph "),
    )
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

#[cfg(feature = "monitor")]
#[test]
#[cfg_attr(
    miri,
    ignore = "terminal detection, filesystem and subprocess behavior are exercised by native tests"
)]
fn monitor_and_view_exit_with_code_two_when_the_terminal_or_snapshot_is_unusable() {
    use std::fs;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing capture.seismograph");

    // The operating system words the cause of a missing file, so only the stable prefix is exact.
    let missing = seismograph().arg("view").arg(&path).output().unwrap();
    assert_eq!(missing.status.code(), Some(2));
    assert!(missing.stdout.is_empty());
    let stderr = String::from_utf8(missing.stderr).unwrap();
    assert!(
        stderr.starts_with(&format!("seismograph: failed to load snapshot '{}': ", path.display())),
        "{stderr}"
    );

    fs::write(&path, b"invalid native snapshot").unwrap();
    let transcripts = [
        transcript("monitor", &seismograph().arg("monitor").output().unwrap()),
        transcript("view", &seismograph().arg("view").output().unwrap()),
        transcript(
            "view <redirected terminal>",
            &seismograph().arg("view").arg(&path).output().unwrap(),
        ),
    ];
    insta::assert_snapshot!("redirected_commands", transcripts.join("\n"));
}
