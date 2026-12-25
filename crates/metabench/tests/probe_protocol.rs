// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Authenticated generated-worker rejection tests for the indexed probe protocol.

#![expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, ExitCode};

fn event(value: &str) {
    if let Some(path) = std::env::var_os("METABENCH_TEST_LIFECYCLE") {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .expect("open lifecycle log");
        writeln!(file, "{value}").expect("write lifecycle log");
    }
}

fn assert_rejected(executable: &Path, directory: &Path, arguments: &[String], expected: &str) {
    let token = tempfile::Builder::new().prefix("metabench-worker-").tempdir_in(directory).unwrap();
    let events = directory.join("events");
    let _ = std::fs::remove_file(&events);
    let mut command = Command::new(executable);
    command
        .args(arguments)
        .env("TMPDIR", directory)
        .env("TMP", directory)
        .env("TEMP", directory)
        .env("METABENCH_TEST_PROBE_CHILD", "1")
        .env("METABENCH_INTERNAL_WORKER_MODE", "allocations")
        .env("METABENCH_INTERNAL_WORKER_TOKEN", token.path())
        .env("METABENCH_TEST_LIFECYCLE", &events);
    for name in [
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
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{arguments:?}: {output:?}");
    assert!(!token.path().exists(), "worker must consume its authentication token");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stderr,
        format!("metabench: native benchmark probe failed: {expected}\n"),
        "{arguments:?}"
    );
    assert!(!stderr.contains("panicked"), "{arguments:?}: {stderr}");
    let events = std::fs::read_to_string(events).unwrap_or_default();
    assert!(
        !events.contains("case setup") && !events.contains("case teardown"),
        "{arguments:?}: {events}"
    );
}

fn assert_accepted(executable: &Path, directory: &Path, arguments: &[String]) {
    let token = tempfile::Builder::new().prefix("metabench-worker-").tempdir_in(directory).unwrap();
    let events = directory.join("accepted-events");
    let _ = std::fs::remove_file(&events);
    let mut command = Command::new(executable);
    command
        .args(arguments)
        .env("TMPDIR", directory)
        .env("TMP", directory)
        .env("TEMP", directory)
        .env("METABENCH_TEST_PROBE_CHILD", "1")
        .env("METABENCH_INTERNAL_WORKER_MODE", "allocations")
        .env("METABENCH_INTERNAL_WORKER_TOKEN", token.path())
        .env("METABENCH_TEST_LIFECYCLE", &events);
    for name in [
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
    let output = command.output().unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");
    assert!(!token.path().exists(), "worker must consume its authentication token");
    assert!(output.stderr.is_empty(), "{arguments:?}: {output:?}");
    let events = std::fs::read_to_string(events).unwrap();
    assert!(events.contains("case setup 8"), "{events}");
    assert!(events.contains("case teardown"), "{events}");
}

fn run_parent() {
    let executable = std::env::current_exe().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let base = ["--metabench-probe", "0", "0", "0", "-"].map(String::from);
    let mut accepted = base.clone();
    accepted[4] = "0".into();
    assert_accepted(&executable, directory.path(), &accepted);
    let protocol_error = "expected private native probe worker arguments";
    for count in 0..5 {
        assert_rejected(&executable, directory.path(), &base[..count], protocol_error);
    }
    let mut extra = base.to_vec();
    extra.push("extra".into());
    assert_rejected(&executable, directory.path(), &extra, protocol_error);
    for verb in ["--unknown", "--metabench-probe-list", "metabench-probe"] {
        let mut arguments = base.clone();
        arguments[0] = verb.into();
        assert_rejected(&executable, directory.path(), &arguments, protocol_error);
    }
    for field in 1..5 {
        for invalid in ["not-a-number", "-1", "99999999999999999999999999999999999999"] {
            let mut arguments = base.clone();
            arguments[field] = invalid.into();
            let expected = invalid.parse::<usize>().unwrap_err().to_string();
            assert_rejected(&executable, directory.path(), &arguments, &expected);
        }
    }
    for (field, expected) in [
        (1, "probe group index is out of bounds"),
        (2, "probe benchmark index is out of bounds"),
        (3, "probe case index is out of bounds"),
    ] {
        for index in ["1".to_owned(), usize::MAX.to_string()] {
            let mut arguments = base.clone();
            arguments[field] = if field == 3 && index == "1" { "2".into() } else { index };
            assert_rejected(&executable, directory.path(), &arguments, expected);
        }
    }
}

mod fixture {
    use std::hint::black_box;

    use super::event;

    fn suite_setup() {
        event("suite setup");
    }

    fn suite_teardown() {
        event("suite teardown");
    }

    fn group_setup() {
        event("group setup");
    }

    fn group_teardown() {
        event("group teardown");
    }

    fn prepare(size: usize) -> Vec<u8> {
        event(&format!("case setup {size}"));
        black_box(vec![1; size])
    }

    fn cleanup(output: (Vec<u8>, Vec<u8>)) {
        event("case teardown");
        assert_eq!(output.0.len(), output.1.len());
        drop(output);
        drop(black_box(vec![1; 256]));
    }

    #[metabench::benchmark(ITER, "contracts", "iterator", gungraun_setup = prepare, gungraun_teardown = cleanup)]
    #[benches::sizes(iter = [8, 16])]
    #[cfg_attr(all(), bench::conditional(args = (24), setup = prepare, teardown = cleanup))]
    #[cfg_attr(any(), bench::disabled(32))]
    fn allocate(input: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
        let output = black_box(vec![42; black_box(input.len())]);
        (input, output)
    }

    #[expect(clippy::panic, reason = "process fixture fails if a probe executes Criterion registration")]
    fn criterion_benchmarks(_: &mut criterion::Criterion) {
        panic!("native probes must not execute Criterion registration");
    }

    metabench::main!(
        criterion = criterion_benchmarks,
        gungraun = { setup = suite_setup(); teardown = suite_teardown(); },
        groups = {
            CONTRACTS {
                benchmarks = [ITER],
                gungraun_setup = group_setup(),
                gungraun_teardown = group_teardown(),
            },
        },
    );
}

fn main() -> ExitCode {
    const TEST_NAME: &str = "probe_protocol_round_trip";

    // Child dispatch must precede libtest-compatible parent argument handling.
    if std::env::var_os("METABENCH_TEST_PROBE_CHILD").is_some() {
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
        run_parent();
    }
    ExitCode::SUCCESS
}
