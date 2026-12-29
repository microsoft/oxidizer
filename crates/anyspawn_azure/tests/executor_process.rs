// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(missing_docs, reason = "test module")]
#![expect(
    clippy::unwrap_used,
    reason = "fixture setup and unexpected executor or decoding failures should fail this harness-free test immediately"
)]

//! Integration tests for [`anyspawn_azure::Runtime`]'s `azure_identity::Executor`
//! implementation using a controlled self-contained executable.

#[cfg(not(miri))]
use std::ffi::{OsStr, OsString};
#[cfg(not(miri))]
use std::io::Write as _;
use std::process::ExitCode;
#[cfg(not(miri))]
use std::sync::Arc;

#[cfg(not(miri))]
use anyspawn::Spawner;
#[cfg(not(miri))]
use anyspawn_azure::Runtime;
#[cfg(not(miri))]
use azure_identity::Executor;
#[cfg(not(miri))]
use tick::Clock;

#[cfg(not(miri))]
const CHILD_MODE_FLAG: &str = "--anyspawn-azure-child";

/// Runs either the controlled child process (when invoked with `CHILD_MODE_FLAG`)
/// or the parent executor integration tests.
fn main() -> ExitCode {
    // Miri cannot execute native subprocesses. The ordinary command path remains
    // covered by native runs and cargo careful.
    #[cfg(miri)]
    return ExitCode::SUCCESS;

    #[cfg(not(miri))]
    {
        let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
        if arguments.first().is_some_and(|arg| arg == CHILD_MODE_FLAG) {
            return run_child(&arguments[1..]);
        }

        let mut arguments = arguments.into_iter();
        let mut list_only = false;
        let mut ignored_only = false;
        let mut exact = false;
        let mut end_of_options = false;
        let mut filters = Vec::new();
        let mut skips = Vec::new();
        while let Some(argument) = arguments.next() {
            let argument = argument.to_string_lossy();
            if end_of_options || !argument.starts_with('-') {
                filters.push(argument.into_owned());
                continue;
            }
            if argument == "--" {
                end_of_options = true;
                continue;
            }

            let (option, inline_value) = argument
                .split_once('=')
                .map_or_else(|| (argument.as_ref(), None), |(option, value)| (option, Some(value)));
            match option {
                "--list" if inline_value.is_none() => list_only = true,
                "--ignored" if inline_value.is_none() => ignored_only = true,
                "--exact" if inline_value.is_none() => exact = true,
                "--include-ignored"
                | "--nocapture"
                | "--no-capture"
                | "--show-output"
                | "--quiet"
                | "-q"
                | "--test"
                | "--shuffle"
                | "--report-time"
                | "--ensure-time"
                | "--force-run-in-process"
                | "--exclude-should-panic"
                    if inline_value.is_none() => {}
                "--skip" | "--test-threads" | "--format" | "--color" | "--logfile" | "--shuffle-seed" | "-Z" => {
                    let value = if let Some(value) = inline_value {
                        value.to_owned()
                    } else {
                        let Some(value) = arguments.next() else {
                            eprintln!("missing value for option {option}");
                            return ExitCode::FAILURE;
                        };
                        value.to_string_lossy().into_owned()
                    };
                    if option == "--skip" {
                        skips.push(value);
                    }
                }
                _ => {
                    eprintln!("unknown option: {argument}");
                    return ExitCode::FAILURE;
                }
            }
        }

        let matches = |name: &str, filter: &str| {
            if exact { name == filter } else { name.contains(filter) }
        };
        let should_run = |name: &str| {
            (filters.is_empty() || filters.iter().any(|filter| matches(name, filter))) && !skips.iter().any(|skip| matches(name, skip))
        };
        if list_only {
            if !ignored_only && should_run("runtime_executor_runs_command") {
                println!("runtime_executor_runs_command: test");
            }
            if !ignored_only && should_run("runtime_converts_into_dyn_executor") {
                println!("runtime_converts_into_dyn_executor: test");
            }
            return ExitCode::SUCCESS;
        }
        if ignored_only {
            return ExitCode::SUCCESS;
        }

        let current_exe = std::env::current_exe().unwrap();
        let tokio_runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        tokio_runtime.block_on(async {
            if should_run("runtime_executor_runs_command") {
                runtime_executor_runs_command(current_exe.as_os_str()).await;
            }
            if should_run("runtime_converts_into_dyn_executor") {
                runtime_converts_into_dyn_executor(current_exe.as_os_str()).await;
            }
        });
        ExitCode::SUCCESS
    }
}

#[cfg(not(miri))]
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

#[cfg(not(miri))]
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

#[cfg(not(miri))]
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
