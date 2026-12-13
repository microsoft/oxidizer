// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Which SIMD dispatch arm a profiled run actually reached, and what it buys.
//!
//! x86 kernels use runtime CPU detection; little-endian `AArch64` kernels
//! require a NEON-enabled target. Baseline builds do not force x86 features.
//! Callgrind benches run under Valgrind, which
//! emulates the guest CPU and answers `CPUID` itself, so the arm a measured run
//! takes is a property of the Valgrind version and the host rather than of the
//! source. Until this suite existed nothing recorded
//! it: the artifact captured the *host's* CPU model, which is not what the
//! benchmark ran on, and the baselines were keyed by case name alone.
//!
//! So `arm` writes the detected arm, from inside the profiled process, to
//! `target/perf-report/dispatch-arm.txt`, and `scripts/perf_report.rs` records
//! it in the evidence block of `docs/PERF.md`. A host or Valgrind upgrade that
//! quietly moves every measurement onto the scalar fallback then shows in the
//! report instead of going unseen.
//!
//! `scalar` and `selected` are the second, independent half of the same
//! question. They run the same structural count over the same bytes, one
//! through the fallback and one through the dispatched kernel, so their ratio
//! says whether the vector arm is delivering anything in the environment being
//! measured — and unlike the detection flag, it cannot be right for the wrong
//! reason.
//!
//! Historical fat-LTO Callgrind Ir over 64 KiB, and the measured arm:
//! these are neither dependent-profile sweep results nor native ARM timing.
//!
//! | Case       |      Ir |
//! |------------|--------:|
//! | `scalar`   | 475,177 |
//! | `selected` | 102,745 |
//!
//! Taken on `avx2+bmi2`, which is what the emulated CPUID reports today: the
//! dispatched scan is 4.6 times cheaper, so the reported instruction counts
//! describe the vector kernels rather than the fallback. Had the ratio come out
//! near 1.0 the conclusion would have been the opposite, and every Ir count in
//! `docs/PERF.md` would have been describing a configuration no production host
//! runs.
//!
//! `AArch64` record-kernel comparisons use QEMU 10.2.1 guest instruction counts,
//! not host timing. The control disables only batched borrowed parsing.
//! With 100 and 1,000 records, differencing the counts cancels process startup
//! and corpus construction. Plain 100-column records fall from 4,172 to 1,659
//! instructions per record. Quoted four-column prose falls from 1,563 to 899.
//! These are emulated instruction counts, not native ARM throughput results.
//! The NEON boundary and quoted-reference tests also run under QEMU.
//! To count instructions without plugin support, run QEMU with
//! `-one-insn-per-tb -d exec,nochain -D /dev/stderr` and count `Trace` lines.
//!
//! Native `AArch64`: first check `uname -m`, record `lscpu`, `rustc -Vv`,
//! `cargo -V`, and `rustc --print cfg -C target-cpu=native`. Require `aarch64`,
//! little endian and `target_feature="neon"`; do not use QEMU or Valgrind for
//! throughput. Pin to one online, otherwise idle physical core, fix its
//! governor to `performance`, and record governor, frequency and temperature
//! before and after each run. With a fixed toolchain, lockfile and revision:
//!
//! ```sh
//! CARGO_BUILD_JOBS=2 RUSTFLAGS="-C target-cpu=native" \
//! taskset -c "$CORE" cargo bench -p coseva --features benchmarking \
//!   --bench coseva_dispatch -- --criterion -- --sample-size 50 --warm-up-time 3 \
//!   --measurement-time 10
//! cat target/perf-report/dispatch-arm.txt # must be neon
//! ```
//!
//! Preserve Criterion estimates for both `scalar` and `selected` plus host
//! metadata, and repeat three times without rebuilding. This is native
//! wall-clock evidence. `--gungraun` reports emulated instruction counts and
//! is a separate experiment, not an ARM throughput baseline.

#![expect(
    clippy::panic,
    reason = "the arm probe must fail loudly rather than let the report record no answer"
)]

use std::fs;
use std::hint::black_box;
use std::path::PathBuf;

use coseva::benchmark::{dispatch_arm, scan_scalar, scan_selected};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const DISPATCH: &str = "dispatch";

const ROWS: usize = 1_024;
const COLUMNS: usize = 8;

/// Build a document with one structural byte every eight bytes.
///
/// This ensures a scan finds work in every block whichever arm it takes.
fn corpus() -> Vec<u8> {
    let mut out = Vec::with_capacity(ROWS * COLUMNS * 8);
    for _ in 0..ROWS {
        for column in 0..COLUMNS {
            out.extend_from_slice(b"1234567");
            out.push(if column + 1 == COLUMNS { b'\n' } else { b',' });
        }
    }
    out
}

fn drop_it<T>(value: T) {
    drop(value);
}

fn check(total: usize) -> usize {
    assert_eq!(total, ROWS * COLUMNS, "scanner missed structural bytes");
    total
}

/// Where the arm probe leaves its answer for `scripts/perf_report.rs`.
///
/// Derived from the manifest directory rather than the working directory,
/// because a benchmark's working directory is not the harness's.
fn arm_path() -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push("target/perf-report");
    path
}

/// Record the arm this process detects.
///
/// Runs as setup, so writing the file is outside the measured region; the
/// measurement itself is uninteresting and ungated. What matters is that this
/// executes inside the profiled binary, under whatever CPU the profiler is
/// emulating.
fn record_arm() -> &'static str {
    let arm = dispatch_arm();
    let directory = arm_path();
    fs::create_dir_all(&directory).unwrap_or_else(|error| {
        panic!("cannot create {}: {error}", directory.display());
    });
    let path = directory.join("dispatch-arm.txt");
    fs::write(&path, format!("{}\n", arm.name())).unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
    arm.name()
}

#[apply(benchmark!)]
#[metabench::benchmark(ARM, DISPATCH, "arm", gungraun_setup = record_arm)]
fn arm(name: &'static str) -> usize {
    black_box(name.len())
}

#[apply(benchmark!)]
#[metabench::benchmark(
    SCALAR,
    DISPATCH,
    "scalar",
    gungraun_setup = corpus,
    gungraun_teardown = drop_it
)]
fn scalar(input: Vec<u8>) -> (usize, Vec<u8>) {
    let total = check(scan_scalar(&input, b',', b'"', b'\n'));
    black_box((total, input))
}

#[apply(benchmark!)]
#[metabench::benchmark(
    SELECTED,
    DISPATCH,
    "selected",
    gungraun_setup = corpus,
    gungraun_teardown = drop_it
)]
fn selected(input: Vec<u8>) -> (usize, Vec<u8>) {
    let total = check(scan_selected(&input, b',', b'"', b'\n'));
    black_box((total, input))
}

suite!(ARM, SCALAR, SELECTED);
