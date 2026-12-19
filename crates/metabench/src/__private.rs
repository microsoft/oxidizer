// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Dependencies and implementation details used by macro expansions.

pub use criterion;
pub use gungraun;

pub use crate::allocation::begin as begin_allocation_measurement;
pub use crate::allocator::Allocator;
pub use crate::gungraun_perf::run as run_gungraun_perf;
pub use crate::perf::begin as begin_perf_measurement;
pub use crate::probe::{ProbeBenchmark, ProbeGroup, run_probe_groups, run_probe_groups_with};
pub use crate::runner::{EngineSet, run};
pub use crate::vtune::begin as begin_vtune_measurement;

/// Consumes the internal worker authorization token through the production runner seam.
///
/// # Errors
///
/// Returns an error string when the worker token is missing, malformed, or cannot be consumed.
#[doc(hidden)]
pub fn consume_worker_token() -> Result<(), String> {
    crate::runner::consume_worker_token().map_err(|error| error.to_string())
}

#[must_use]
// #[gamma::skip(fn_value.default, reason = "Both the original and the mutation call Criterion::default()")]
pub fn default_criterion() -> criterion::Criterion {
    criterion::Criterion::default()
}
