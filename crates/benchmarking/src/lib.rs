// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

//! Shared timing for Criterion benchmarks that use `iter_custom`.
//!
//! Use [`time_sample`] for synchronous operations without per-iteration input,
//! [`time_sample_async`] for asynchronous operations, and
//! [`time_sample_with_inputs`] when every iteration needs prepared mutable state.
//!
//! # Allocation-tracked samples
//!
//! Open one allocation measurement per Criterion sample so the measurement
//! overhead is amortized across every requested iteration:
//!
//! ```
//! use std::alloc::System;
//! use std::hint::black_box;
//!
//! use alloc_tracker::{Allocator, Session};
//! use benchmarking::time_sample;
//! use criterion::Criterion;
//!
//! #[global_allocator]
//! static ALLOCATOR: Allocator<System> = Allocator::system();
//!
//! fn register(criterion: &mut Criterion) {
//!     let session = Session::new();
//!     let operation = session.operation("answer");
//!
//!     criterion.bench_function("answer", |bencher| {
//!         bencher.iter_custom(|iters| {
//!             let _measurement = operation.measure_thread().iterations(iters);
//!             time_sample(iters, || black_box(42))
//!         });
//!     });
//! }
//! ```

use std::hint::black_box;
use std::time::{Duration, Instant};

/// Times a Criterion sample by running the benchmark body `iters` times.
///
/// The callback runs exactly `iters` times. Each output is passed through
/// [`black_box`] and dropped before the next iteration. Zero iterations return
/// [`Duration::ZERO`] without invoking the callback.
#[must_use]
pub fn time_sample<R>(iters: u64, mut bench: impl FnMut() -> R) -> Duration {
    if iters == 0 {
        return Duration::ZERO;
    }

    let start = Instant::now();
    for _ in 0..iters {
        _ = black_box(bench());
    }
    start.elapsed()
}

/// Times an asynchronous Criterion sample by running the body `iters` times.
///
/// The callback receives the zero-based iteration index. Each future is awaited
/// before the next callback invocation. Each output is passed through
/// [`black_box`] and dropped before the next iteration. Zero iterations return
/// [`Duration::ZERO`] without invoking the callback.
#[must_use]
pub async fn time_sample_async<F, Fut, R>(iters: u64, mut bench: F) -> Duration
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = R>,
{
    if iters == 0 {
        return Duration::ZERO;
    }

    let start = Instant::now();
    for iteration in 0..iters {
        _ = black_box(bench(iteration).await);
    }
    start.elapsed()
}

/// Times a sample over caller-prepared mutable inputs.
///
/// `inputs` must contain one value per Criterion iteration. The helper invokes
/// `measure` once, after taking ownership of the prepared vector and before
/// starting the timer. It passes the exact input count to `measure`, then
/// invokes `bench` once for each input.
///
/// Inputs and outputs remain alive until timing and measurement have ended.
/// The value returned by `measure` is treated as an RAII guard and dropped
/// before any input or output teardown. Empty input returns [`Duration::ZERO`]
/// without invoking `measure` or `bench`.
///
/// # Panics
///
/// Panics if the platform's `usize` cannot be represented as `u64`. Every
/// currently supported Rust target represents `usize` with at most 64 bits.
///
/// ```
/// use std::alloc::System;
/// use std::hint::black_box;
///
/// use alloc_tracker::{Allocator, Session};
/// use benchmarking::time_sample_with_inputs;
/// use criterion::Criterion;
///
/// #[global_allocator]
/// static ALLOCATOR: Allocator<System> = Allocator::system();
///
/// fn register(criterion: &mut Criterion) {
///     let session = Session::new();
///     let operation = session.operation("increment");
///
///     criterion.bench_function("increment", |bencher| {
///         bencher.iter_custom(|iters| {
///             let inputs = (0..iters).collect::<Vec<_>>();
///             time_sample_with_inputs(
///                 inputs,
///                 |sample_iters| operation.measure_thread().iterations(sample_iters),
///                 |value| black_box(*value + 1),
///             )
///         });
///     });
/// }
/// ```
#[must_use]
pub fn time_sample_with_inputs<T, R, M>(
    mut inputs: Vec<T>,
    measure: impl FnOnce(u64) -> M,
    mut bench: impl FnMut(&mut T) -> R,
) -> Duration {
    if inputs.is_empty() {
        return Duration::ZERO;
    }

    let iterations = u64::try_from(inputs.len()).expect("benchmark input vector length fits in u64 on every supported target");
    let mut outputs = Vec::with_capacity(inputs.len());
    let measurement = measure(iterations);
    let start = Instant::now();

    for input in &mut inputs {
        outputs.push(black_box(bench(input)));
    }

    let elapsed = start.elapsed();
    drop(measurement);
    drop(outputs);
    drop(inputs);
    elapsed
}
