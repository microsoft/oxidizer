// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public integration coverage for bounded worker output capture.

#![cfg_attr(not(miri), expect(clippy::unwrap_used, reason = "test failures provide sufficient context"))]

#[cfg(not(miri))]
use std::path::Path;
use std::process::ExitCode;
#[cfg(not(miri))]
use std::process::{Command, Output};

#[cfg(not(miri))]
const CHILD: &str = "METABENCH_TEST_WORKER_LOG_CHILD";
#[cfg(not(miri))]
const FAIL: &str = "METABENCH_TEST_WORKER_LOG_FAIL";
#[cfg(not(miri))]
const STDOUT_MARKER: &str = "worker-log-stdout-marker";
#[cfg(not(miri))]
const STDERR_MARKER: &str = "worker-log-stderr-\x1b[31mmarker";
#[cfg(not(miri))]
const TRUNCATION_MARKER: &str = "[metabench: output truncated; only the final bytes are retained]";
#[cfg(not(miri))]
const RETENTION_BOUND: usize = 1024 * 1024;

#[cfg(not(miri))]
mod fixture {
    use std::io::Write as _;

    use super::{FAIL, RETENTION_BOUND, STDERR_MARKER, STDOUT_MARKER};

    #[metabench::benchmark(WORKLOAD, "worker-log", "capture")]
    fn workload() {
        if std::env::var_os(FAIL).is_some() {
            // Bounded writes let the parent drain the pipe before the retained tail grows past its limit.
            let chunk = [b'x'; 8192];
            let mut stdout = std::io::stdout().lock();
            for _ in 0..=RETENTION_BOUND / chunk.len() {
                stdout.write_all(&chunk).unwrap();
            }
            stdout.flush().unwrap();
        }
        println!("{STDOUT_MARKER}");
        eprintln!("{STDERR_MARKER}");
        assert!(std::env::var_os(FAIL).is_none(), "worker-log-failure");
    }

    fn criterion_benchmarks(_: &mut metabench::__private::criterion::Criterion) {}

    metabench::main!(
        criterion = criterion_benchmarks,
        groups = {
            WORKER_LOG {
                benchmarks = [WORKLOAD],
            },
        },
    );
}

#[cfg(not(miri))]
fn worker_output_is_captured_by_default_and_failure_excerpts_are_escaped() {
    let temporary = tempfile::tempdir().unwrap();
    let bin_directory = temporary.path().join("bin");
    std::fs::create_dir(&bin_directory).unwrap();
    let source_executable = std::env::current_exe().unwrap();
    let executable = bin_directory.join(source_executable.file_name().unwrap());
    // Relocating the executable outside a recognized Cargo profile directory
    // lets CARGO_TARGET_DIR control where captured worker logs are written.
    std::fs::copy(&source_executable, &executable).unwrap();
    let target_directory = Path::new("target");
    let report = temporary.path().join("report");

    let successful = command(&executable, &report, temporary.path(), target_directory, false)
        .output()
        .unwrap();
    assert_successful_report(&successful, &report);

    let failed = command(&executable, &report, temporary.path(), target_directory, true)
        .output()
        .unwrap();
    assert!(!failed.status.success(), "the failing worker unexpectedly succeeded: {failed:?}");
    let stderr = String::from_utf8(failed.stderr).unwrap();
    assert!(stderr.contains("worker-log-stderr-\\u{1b}[31mmarker"), "{stderr}");
    assert!(!stderr.contains('\x1b'), "{stderr}");

    let log_path = worker_log_path(&stderr);
    assert!(
        log_path.starts_with(target_directory),
        "worker log escaped isolated target directory: {}",
        log_path.display()
    );
    let log_path = temporary.path().join(log_path);
    let metadata = std::fs::metadata(&log_path).unwrap();
    assert!(
        metadata.len() <= u64::try_from(RETENTION_BOUND).unwrap(),
        "worker log exceeds its retention bound"
    );
    let log = std::fs::read_to_string(log_path).unwrap();
    assert!(log.contains(TRUNCATION_MARKER), "{log}");
    assert!(log.contains(STDOUT_MARKER), "{log}");
    assert!(log.contains(STDERR_MARKER), "{log}");
}

#[cfg(not(miri))]
fn command(executable: &Path, report: &Path, current_directory: &Path, target_directory: &Path, fail: bool) -> Command {
    let mut command = Command::new(executable);
    command
        .current_dir(current_directory)
        .arg("--allocations")
        .arg("--output")
        .arg(report)
        .env(CHILD, "1")
        .env("CARGO_TARGET_DIR", target_directory)
        .env("RUST_BACKTRACE", "0")
        .env("RUST_LIB_BACKTRACE", "0");
    for name in [
        "CRITERION_HOME",
        "GUNGRAUN_HOME",
        "METABENCH_INTERNAL_WORKER_MODE",
        "METABENCH_INTERNAL_WORKER_TOKEN",
        "BENCH_ENGINE",
        "METABENCH_INTERNAL_PROBE_DISCOVERY",
        "METABENCH_INTERNAL_PERF_CONTROL",
        "METABENCH_INTERNAL_PERF_ACK",
        "METABENCH_INTERNAL_VTUNE_RESULT_DIR",
        "METABENCH_INTERNAL_ALLOCATION_IDENTITY",
        "METABENCH_INTERNAL_ALLOCATION_ARTIFACT",
        "CARGO_CRITERION_PORT",
    ] {
        command.env_remove(name);
    }
    if fail {
        command.env(FAIL, "1");
    } else {
        command.env_remove(FAIL);
    }
    command
}

#[cfg(not(miri))]
fn assert_successful_report(output: &Output, report: &Path) {
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains(STDOUT_MARKER) && !stdout.contains("worker-log-stderr-"));
    assert!(!stderr.contains(STDOUT_MARKER) && !stderr.contains("worker-log-stderr-"));
    assert!(report.with_extension("json").is_file());
    assert!(report.with_extension("md").is_file());
}

#[cfg(not(miri))]
fn worker_log_path(stderr: &str) -> std::path::PathBuf {
    const PREFIX: &str = "metabench: allocations worker log: ";
    const TRUNCATED_SUFFIX: &str = " (output truncated; retained tail)";

    let line = stderr.lines().find(|line| line.starts_with(PREFIX)).unwrap();
    let path = line.strip_prefix(PREFIX).unwrap();
    let path = path.strip_suffix(TRUNCATED_SUFFIX).unwrap_or(path);
    std::path::PathBuf::from(path)
}

#[cfg(not(miri))]
fn main() -> ExitCode {
    const TEST_NAME: &str = "worker_output_is_captured_by_default_and_failure_excerpts_are_escaped";

    // Child dispatch must precede libtest-compatible parent argument handling.
    if std::env::var_os(CHILD).is_some() {
        fixture::main();
        return ExitCode::SUCCESS;
    }

    let mut arguments = std::env::args_os().skip(1);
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

    let matches = |filter: &str| if exact { TEST_NAME == filter } else { TEST_NAME.contains(filter) };
    let should_run = (filters.is_empty() || filters.iter().any(|filter| matches(filter))) && !skips.iter().any(|skip| matches(skip));
    if list_only {
        if !ignored_only && should_run {
            println!("{TEST_NAME}: test");
        }
        return ExitCode::SUCCESS;
    }
    if ignored_only {
        return ExitCode::SUCCESS;
    }

    if should_run {
        worker_output_is_captured_by_default_and_failure_excerpts_are_escaped();
    }
    ExitCode::SUCCESS
}

#[cfg(miri)]
fn main() -> ExitCode {
    ExitCode::SUCCESS
}
