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
