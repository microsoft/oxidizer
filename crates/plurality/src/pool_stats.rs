// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Runtime allocation statistics for a pool.
///
/// Returned by pool `stats` methods under the `stats` feature.
///
/// [`Pool::stats`](crate::Pool::stats) and
/// [`LocalPool::stats`](crate::LocalPool::stats) describe one typed pool.
/// [`MultiPool::stats`](crate::MultiPool::stats) and
/// [`LocalMultiPool::stats`](crate::LocalMultiPool::stats) sum every layout
/// pool's counters.
///
/// Chunks are retained until pool teardown, so the counters are monotonic and
/// also describe the current chunk allocation.
#[cfg_attr(docsrs, doc(cfg(feature = "stats")))]
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct PoolStats {
    /// Total chunks allocated for pooled storage.
    ///
    /// For a multi pool, this sums chunks allocated by every layout pool.
    pub total_chunks_allocated: u64,

    /// Total bytes allocated for pooled chunks.
    ///
    /// For a multi pool, this sums chunk bytes across every layout pool.
    /// Includes chunk headers, slots, and alignment padding.
    pub total_bytes_allocated: u64,
}
