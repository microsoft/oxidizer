// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures connector ordering and dial scheduling without operating-system I/O.

#![allow(
    missing_docs,
    reason = "benchmark measurement executables with harness = false are driven by metabench::main!, not exported library APIs"
)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion};
use fetch_mio::benchmark::{Harness, Output, Scenario, run};

/// Names the connector-path benchmark group.
const GROUP: &str = "fetch_mio_connector_path/scripted_address_and_dial";

#[metabench::benchmark(ONE_ADDRESS, GROUP, "one_address")]
#[bench::one(Harness::new(Scenario::OneAddress))]
fn one_address(harness: Harness) -> Output {
    run(harness)
}

#[metabench::benchmark(TWO_ADDRESSES_FIRST_SUCCESS, GROUP, "two_addresses_first_success")]
#[bench::two(Harness::new(Scenario::TwoAddressesFirstSuccess))]
fn two_addresses_first_success(harness: Harness) -> Output {
    run(harness)
}

#[metabench::benchmark(DELAYED_SECOND_LAUNCH, GROUP, "delayed_second_launch")]
#[bench::delayed(Harness::new(Scenario::DelayedSecondLaunch))]
fn delayed_second_launch(harness: Harness) -> Output {
    run(harness)
}

#[metabench::benchmark(FAST_FAILURE_THEN_SUCCESS, GROUP, "fast_failure_then_success")]
#[bench::fallback(Harness::new(Scenario::FastFailureThenSuccess))]
fn fast_failure_then_success(harness: Harness) -> Output {
    run(harness)
}

#[metabench::benchmark(ALL_FAILURES, GROUP, "all_failures")]
#[bench::all_failed(Harness::new(Scenario::AllFailures))]
fn all_failures(harness: Harness) -> Output {
    run(harness)
}

/// Maps scenarios to Criterion benchmark names.
///
/// The immediate-success cases isolate direct connection work and race setup
/// bookkeeping. The delayed case measures controlled-clock and scheduling work,
/// not a real 250 ms wait. The fallback case includes failure-triggered
/// fallback, and the all-failed case includes aggregate error construction. Real
/// DNS and network delay are outside all these measurements.
const CASES: [(Scenario, &str, &str); 5] = [
    (Scenario::OneAddress, "one_address", "one"),
    (Scenario::TwoAddressesFirstSuccess, "two_addresses_first_success", "two"),
    (Scenario::DelayedSecondLaunch, "delayed_second_launch", "delayed"),
    (Scenario::FastFailureThenSuccess, "fast_failure_then_success", "fallback"),
    (Scenario::AllFailures, "all_failures", "all_failed"),
];

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group(GROUP);

    for (scenario, benchmark, case) in CASES {
        group.bench_with_input(BenchmarkId::new(benchmark, case), &scenario, |bencher, scenario| {
            bencher.iter_batched(
                || Harness::new(*scenario),
                |harness| {
                    let output = run(harness);
                    black_box(output.launches());
                    black_box(output.succeeded());
                    output
                },
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [
        ONE_ADDRESS,
        TWO_ADDRESSES_FIRST_SUCCESS,
        DELAYED_SECOND_LAUNCH,
        FAST_FAILURE_THEN_SUCCESS,
        ALL_FAILURES,
    ],
);
