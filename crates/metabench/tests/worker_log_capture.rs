// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public integration coverage for bounded worker output capture.

#![cfg_attr(not(miri), expect(clippy::unwrap_used, reason = "test failures provide sufficient context"))]

#[cfg(not(miri))]
use std::path::Path;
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
fn main() {
    const TEST_NAME: &str = "worker_output_is_captured_by_default_and_failure_excerpts_are_escaped";

    // Child dispatch must precede libtest-compatible parent argument handling.
    if std::env::var_os(CHILD).is_some() {
        fixture::main();
        return;
    }

    let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
    let ignored_only = arguments.iter().any(|argument| argument == "--ignored");
    if arguments.iter().any(|argument| argument == "--list") {
        if !ignored_only {
            println!("{TEST_NAME}: test");
        }
        return;
    }
    if ignored_only {
        return;
    }

    let exact = arguments.iter().any(|argument| argument == "--exact");
    let filters = arguments
        .iter()
        .filter_map(|argument| {
            let argument = argument.to_str()?;
            (!argument.starts_with("--")).then_some(argument)
        })
        .collect::<Vec<_>>();
    let should_run = filters.is_empty()
        || filters
            .iter()
            .any(|filter| if exact { TEST_NAME == *filter } else { TEST_NAME.contains(*filter) });
    if should_run {
        worker_output_is_captured_by_default_and_failure_excerpts_are_escaped();
    }
}

#[cfg(miri)]
fn main() {}
