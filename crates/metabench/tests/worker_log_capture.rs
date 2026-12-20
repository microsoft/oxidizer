// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public integration coverage for bounded worker output capture.

#![expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]

use std::path::Path;
use std::process::{Command, Output};

const CHILD: &str = "METABENCH_TEST_WORKER_LOG_CHILD";
const FAIL: &str = "METABENCH_TEST_WORKER_LOG_FAIL";
const STDOUT_MARKER: &str = "worker-log-stdout-marker";
const STDERR_MARKER: &str = "worker-log-stderr-\x1b[31mmarker";

mod fixture {
    use super::{FAIL, STDERR_MARKER, STDOUT_MARKER};

    #[metabench::benchmark(WORKLOAD, "worker-log", "capture")]
    fn workload() {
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

#[cfg_attr(miri, ignore = "spawns child process for native worker log pipe capture")]
fn worker_output_is_captured_by_default_and_failure_excerpts_are_escaped() {
    let temporary = tempfile::tempdir().unwrap();
    let bin_directory = temporary.path().join("bin");
    std::fs::create_dir(&bin_directory).unwrap();
    let source_executable = std::env::current_exe().unwrap();
    let executable = bin_directory.join(source_executable.file_name().unwrap());
    std::fs::copy(&source_executable, &executable).unwrap();
    let target_directory = temporary.path().join("target");
    let report = temporary.path().join("report");

    let successful = command(&executable, &report, &target_directory, false).output().unwrap();
    assert_successful_report(&successful, &report);

    let failed = command(&executable, &report, &target_directory, true).output().unwrap();
    assert!(!failed.status.success(), "the failing worker unexpectedly succeeded: {failed:?}");
    let stderr = String::from_utf8(failed.stderr).unwrap();
    assert!(stderr.contains("worker-log-stderr-\\u{1b}[31mmarker"), "{stderr}");
    assert!(!stderr.contains('\x1b'), "{stderr}");

    let log_path = worker_log_path(&stderr);
    assert!(
        log_path.starts_with(&target_directory),
        "worker log escaped isolated target directory: {}",
        log_path.display()
    );
    assert!(
        log_path
            .ancestors()
            .any(|path| path.file_name() == Some(std::ffi::OsStr::new("runs")))
    );
    assert!(
        log_path
            .ancestors()
            .any(|path| path.file_name() == Some(std::ffi::OsStr::new("allocation-probes")))
    );
    assert_eq!(log_path.file_name(), Some(std::ffi::OsStr::new("allocations.log")));
    let metadata = std::fs::metadata(&log_path).unwrap();
    assert!(metadata.len() <= 1024 * 1024, "worker log exceeds its retention bound");
    let log = std::fs::read_to_string(log_path).unwrap();
    assert!(log.contains(STDOUT_MARKER), "{log}");
    assert!(log.contains(STDERR_MARKER), "{log}");
}

fn command(executable: &Path, report: &Path, target_directory: &Path, fail: bool) -> Command {
    let mut command = Command::new(executable);
    command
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

fn assert_successful_report(output: &Output, report: &Path) {
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains(STDOUT_MARKER) && !stdout.contains("worker-log-stderr-"));
    assert!(!stderr.contains(STDOUT_MARKER) && !stderr.contains("worker-log-stderr-"));
    assert!(report.with_extension("json").is_file());
    assert!(report.with_extension("md").is_file());
}

fn worker_log_path(stderr: &str) -> std::path::PathBuf {
    const PREFIX: &str = "metabench: allocations worker log: ";

    let line = stderr.lines().find(|line| line.starts_with(PREFIX)).unwrap();
    let path = line.strip_prefix(PREFIX).unwrap();
    std::path::PathBuf::from(path)
}

fn main() {
    if std::env::var_os(CHILD).is_some() {
        fixture::main();
    } else {
        worker_output_is_captured_by_default_and_failure_excerpts_are_escaped();
    }
}
