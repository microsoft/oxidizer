// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The thresholds that decide when a reused buffer gives its capacity back.
//!
//! coseva's `reclaim` module applies them to its parser and emitter buffers,
//! and [`RecordStorage::reclaim`](crate::storage::RecordStorage::reclaim)
//! applies them to an owned record's buffers, so both follow one policy.

/// Capacity, in elements, below which a buffer is left alone entirely.
///
/// Small buffers are not worth a reallocation to reclaim, and a floor stops
/// a workload whose records straddle the factor from churning on every call.
/// `benches/tuning.rs` compares floors 4096/8192/16384 and factors 2/4/8
/// around their capacity boundaries with a 16-byte live payload. It checks
/// retained capacity as well as work; allocator and reuse patterns can differ.
pub const FLOOR: usize = {
    #[cfg(any(test, feature = "benchmarking"))]
    {
        crate::tuning::threshold(option_env!("COSEVA_TUNE_RECLAIM_FLOOR"), 8192, 1, 131_072, 1)
    }
    #[cfg(not(any(test, feature = "benchmarking")))]
    {
        8 * 1024
    }
};

/// How far capacity must exceed what is in use before it is given back.
///
/// A buffer that doubles as it grows sits at up to twice what it needs, so
/// reclaiming below that would fight the growth policy on ordinary workloads.
/// Four leaves that headroom untouched and catches only genuine outliers. The
/// factor of two comes from the growth policy. `benches/tuning.rs` sweeps
/// the margin separately from the floor; less reclaim work can mean more
/// retained memory, not a better policy for every workload.
pub const EXCESS_FACTOR: usize = {
    #[cfg(any(test, feature = "benchmarking"))]
    {
        crate::tuning::threshold(option_env!("COSEVA_TUNE_RECLAIM_EXCESS_FACTOR"), 4, 2, 16, 1)
    }
    #[cfg(not(any(test, feature = "benchmarking")))]
    {
        4
    }
};
