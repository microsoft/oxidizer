// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Authenticated generated-worker rejection tests for the indexed probe protocol.

#![expect(clippy::unwrap_used, reason = "test failures provide sufficient context")]

use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

static TEST_OPTIONS: OnceLock<TestOptions> = OnceLock::new();

struct TestOptions {
    require_untracked: bool,
    ordering: bool,
    panic_workload: bool,
}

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
    let mut command = Command::new(executable);
    command
        .args(arguments)
        .env("TMPDIR", directory)
        .env("TMP", directory)
        .env("TEMP", directory)
        .env("METABENCH_TEST_PROBE_CHILD", "1")
        .env("METABENCH_INTERNAL_WORKER_MODE", "allocations")
        .env("METABENCH_INTERNAL_WORKER_TOKEN", token.path());
    for name in [
        "BENCH_ENGINE",
        "METABENCH_INTERNAL_PROBE_DISCOVERY",
        "METABENCH_INTERNAL_PERF_CONTROL",
        "METABENCH_INTERNAL_PERF_ACK",
        "METABENCH_INTERNAL_VTUNE_RESULT_DIR",
        "METABENCH_INTERNAL_ALLOCATION_IDENTITY",
        "METABENCH_INTERNAL_ALLOCATION_ARTIFACT",
        "CARGO_CRITERION_PORT",
        "METABENCH_TEST_LIFECYCLE",
        "METABENCH_TEST_ORDERING",
        "METABENCH_TEST_PANIC_WORKLOAD",
        "METABENCH_TEST_REQUIRE_UNTRACKED",
    ] {
        command.env_remove(name);
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");
    assert!(!token.path().exists(), "worker must consume its authentication token");
    assert!(output.stderr.is_empty(), "{arguments:?}: {output:?}");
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

    use super::{TEST_OPTIONS, TestOptions, event};

    fn suite_setup() {
        TEST_OPTIONS.get_or_init(|| TestOptions {
            require_untracked: std::env::var_os("METABENCH_TEST_REQUIRE_UNTRACKED").is_some(),
            ordering: std::env::var_os("METABENCH_TEST_ORDERING").is_some(),
            panic_workload: std::env::var_os("METABENCH_TEST_PANIC_WORKLOAD").is_some(),
        });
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
        event("case setup");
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
        let options = TEST_OPTIONS
            .get()
            .expect("suite setup initializes test options before workloads run");
        if options.require_untracked {
            let session = alloc_tracker::Session::new().no_stdout().no_file();
            let span = session.operation("untracked").measure_process().iterations(1);
            drop(black_box(vec![42; 128]));
            drop(span);
            for (_, operation) in session.to_report().operations() {
                assert_eq!(operation.total_allocations_count(), 0);
                assert_eq!(operation.total_bytes_allocated(), 0);
            }
        }
        if options.ordering {
            event("workload entry");
            assert!(!options.panic_workload, "native workload panic");
        }
        let output = black_box(vec![42; black_box(input.len())]);
        if options.ordering {
            event("workload exit");
        }
        (input, output)
    }

    #[expect(dead_code, reason = "the child branch executes probe adapters without Criterion registration")]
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

fn main() {
    if std::env::var_os("METABENCH_TEST_PROBE_CHILD").is_some() {
        if let Err(error) = metabench::__private::consume_worker_token() {
            eprintln!("metabench: native benchmark worker authorization failed: {error}");
            std::process::exit(2);
        }
        if let Err(error) = fixture::__metabench_run_probe() {
            eprintln!("metabench: native benchmark probe failed: {error}");
            std::process::exit(2);
        }
    } else {
        run_parent();
    }
}
