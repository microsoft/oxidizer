// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(missing_docs, reason = "test module")]
#![expect(clippy::unwrap_used, reason = "harness-free integration test target")]
#![cfg(not(miri))] // Miri cannot run tokio's runtime or spawn OS processes.

//! Integration tests for [`anyspawn_azure::Runtime`]'s `azure_identity::Executor`
//! implementation using a controlled self-contained executable.

use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;

use anyspawn::Spawner;
use anyspawn_azure::Runtime;
use azure_identity::Executor;
use tick::Clock;

const CHILD_MODE_FLAG: &str = "--anyspawn-azure-child";

/// Runs either the controlled child process (when invoked with `CHILD_MODE_FLAG`)
/// or the parent executor integration tests.
fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if arguments.first().is_some_and(|arg| arg == CHILD_MODE_FLAG) {
        return run_child(&arguments[1..]);
    }

    let current_exe = std::env::current_exe().unwrap();
    let tokio_runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    tokio_runtime.block_on(async {
        runtime_executor_runs_command(current_exe.as_os_str()).await;
        runtime_converts_into_dyn_executor(current_exe.as_os_str()).await;
    });
    ExitCode::SUCCESS
}

fn run_child(arguments: &[OsString]) -> ExitCode {
    let Some(status) = arguments.first().and_then(|argument| argument.to_str()) else {
        eprintln!("missing exit status");
        return ExitCode::FAILURE;
    };
    let Ok(status) = status.parse::<u8>() else {
        eprintln!("invalid exit status");
        return ExitCode::FAILURE;
    };

    for argument in &arguments[1..] {
        writeln!(std::io::stdout(), "{}", argument.to_string_lossy()).expect("writing test stdout");
    }
    eprint!("controlled stderr");
    ExitCode::from(status)
}

async fn runtime_executor_runs_command(executable: &OsStr) {
    let runtime = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio());
    let output = runtime
        .run(
            executable,
            &[
                OsStr::new(CHILD_MODE_FLAG),
                OsStr::new("0"),
                OsStr::new("hello"),
                OsStr::new("two words"),
            ],
        )
        .await
        .unwrap();

    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "hello\ntwo words\n");
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "controlled stderr");
}

async fn runtime_converts_into_dyn_executor(executable: &OsStr) {
    let executor: Arc<dyn Executor> = Runtime::new(Spawner::new_tokio(None), Clock::new_tokio()).into();
    let output = executor
        .run(executable, &[OsStr::new(CHILD_MODE_FLAG), OsStr::new("7"), OsStr::new("failure")])
        .await
        .unwrap();

    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "failure\n");
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "controlled stderr");
}
