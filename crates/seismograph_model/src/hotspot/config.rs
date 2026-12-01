// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Default minimum size for a large allocation finding.
pub const LARGE_ALLOCATION_BYTES: u64 = 256 * 1024;
/// Default minimum size for a very large allocation finding.
pub const VERY_LARGE_ALLOCATION_BYTES: u64 = 1024 * 1024;
/// Default minimum allocation count for a churn finding.
pub const HIGH_ALLOCATION_COUNT: u64 = 1_000;
/// Default minimum allocated bytes for a churn finding.
pub const HIGH_ALLOCATED_BYTES: u64 = 8 * 1024 * 1024;
/// Default minimum retained events for an actionable contention finding.
pub const CONTENTION_EVENTS: u64 = 50;
/// Default minimum duration for a long asynchronous poll.
pub const LONG_ASYNC_POLL_NANOS: u64 = 10_000_000;
/// Default minimum duration for a very long asynchronous poll.
pub const VERY_LONG_ASYNC_POLL_NANOS: u64 = 50_000_000;
/// Default strict duration boundary for a slow task poll.
pub const SLOW_TASK_POLL_NANOS: u64 = 500_000;
/// Default strict percentage boundary for frequent slow task polls.
pub const SLOW_TASK_POLL_PERCENT: u64 = 10;
/// Default minimum blocking queue delay for a finding.
pub const LONG_BLOCKING_QUEUE_NANOS: u64 = 50_000_000;
/// Default minimum blocking queue delay for a high-severity finding.
pub const VERY_LONG_BLOCKING_QUEUE_NANOS: u64 = 500_000_000;
/// Default minimum cache outcomes for a low-hit-rate finding.
pub const CACHE_LOOKUPS: u64 = 100;
/// Default minimum cache miss percentage for a low-hit-rate finding.
pub const CACHE_MISS_PERCENT: u64 = 50;
/// Default maximum findings retained for one category.
pub const MAX_CATEGORY_FINDINGS: usize = 8;
/// Default maximum frequent-slow-poll findings retained in one report.
pub const MAX_SLOW_POLL_TASK_FINDINGS: usize = 5;
/// Default maximum findings retained in one report.
pub const MAX_FINDINGS: usize = 20;

const LONG_BLOCKING_EXECUTION_NANOS: u64 = 250_000_000;

/// Thresholds and limits used by an analyzer.
///
/// Start with [`Self::default`] and override only the values that differ from
/// the standard policy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    /// Minimum size for a large allocation finding.
    pub large_allocation_bytes: u64,
    /// Minimum size for a very large allocation finding.
    pub very_large_allocation_bytes: u64,
    /// Minimum allocation count for a churn finding.
    pub high_allocation_count: u64,
    /// Minimum allocated bytes for a churn finding.
    pub high_allocated_bytes: u64,
    /// Minimum retained events for an actionable contention finding.
    pub contention_events: u64,
    /// Minimum duration for a long asynchronous poll.
    pub long_async_poll_nanos: u64,
    /// Minimum duration for a very long asynchronous poll.
    pub very_long_async_poll_nanos: u64,
    /// Strict duration boundary for a slow task poll.
    pub slow_task_poll_nanos: u64,
    /// Strict percentage boundary for frequent slow task polls.
    pub slow_task_poll_percent: u64,
    /// Minimum blocking queue delay for a finding.
    pub long_blocking_queue_nanos: u64,
    /// Minimum blocking queue delay for a high-severity finding.
    pub very_long_blocking_queue_nanos: u64,
    /// Minimum blocking execution duration used by advice.
    pub long_blocking_execution_nanos: u64,
    /// Minimum cache outcomes for a low-hit-rate finding.
    pub cache_lookups: u64,
    /// Minimum cache miss percentage for a low-hit-rate finding.
    pub cache_miss_percent: u64,
    /// Maximum findings retained for one category.
    pub max_category_findings: usize,
    /// Maximum frequent-slow-poll findings retained in one report.
    pub max_slow_poll_task_findings: usize,
    /// Maximum findings retained in one report.
    pub max_findings: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            large_allocation_bytes: LARGE_ALLOCATION_BYTES,
            very_large_allocation_bytes: VERY_LARGE_ALLOCATION_BYTES,
            high_allocation_count: HIGH_ALLOCATION_COUNT,
            high_allocated_bytes: HIGH_ALLOCATED_BYTES,
            contention_events: CONTENTION_EVENTS,
            long_async_poll_nanos: LONG_ASYNC_POLL_NANOS,
            very_long_async_poll_nanos: VERY_LONG_ASYNC_POLL_NANOS,
            slow_task_poll_nanos: SLOW_TASK_POLL_NANOS,
            slow_task_poll_percent: SLOW_TASK_POLL_PERCENT,
            long_blocking_queue_nanos: LONG_BLOCKING_QUEUE_NANOS,
            very_long_blocking_queue_nanos: VERY_LONG_BLOCKING_QUEUE_NANOS,
            long_blocking_execution_nanos: LONG_BLOCKING_EXECUTION_NANOS,
            cache_lookups: CACHE_LOOKUPS,
            cache_miss_percent: CACHE_MISS_PERCENT,
            max_category_findings: MAX_CATEGORY_FINDINGS,
            max_slow_poll_task_findings: MAX_SLOW_POLL_TASK_FINDINGS,
            max_findings: MAX_FINDINGS,
        }
    }
}

/// Returns whether slow polls cross the default strict frequency threshold.
#[must_use]
pub fn frequent_slow_polls(slow: u64, tracked: u64) -> bool {
    tracked != 0 && u128::from(slow) * 100 > u128::from(tracked) * u128::from(SLOW_TASK_POLL_PERCENT)
}

/// Returns whether a poll crosses the default asynchronous threshold.
#[must_use]
pub fn long_async_poll(max_poll_nanos: u64, samples: usize) -> bool {
    max_poll_nanos >= LONG_ASYNC_POLL_NANOS && (samples >= 3 || max_poll_nanos >= VERY_LONG_ASYNC_POLL_NANOS)
}

/// Returns whether a delay crosses the default scheduling threshold.
#[must_use]
pub fn long_scheduling_delay(max_delay_nanos: u64, samples: usize) -> bool {
    long_async_poll(max_delay_nanos, samples)
}

/// Returns whether a delay crosses the default blocking queue threshold.
#[must_use]
pub fn long_blocking_queue(max_queue_nanos: u64, executions: u64) -> bool {
    max_queue_nanos >= LONG_BLOCKING_QUEUE_NANOS && executions >= 3
}

/// Returns whether an execution crosses the default blocking threshold.
#[must_use]
pub const fn long_blocking_execution(execution_nanos: u64) -> bool {
    execution_nanos >= LONG_BLOCKING_EXECUTION_NANOS
}
