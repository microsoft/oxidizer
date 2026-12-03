// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

/// Thresholds and limits used by an analyzer.
///
/// Start with [`Self::default`] and override only the values that differ from
/// the standard policy. Deserialization fills omitted fields with defaults
/// and rejects unknown fields. Durations accept Jiff strings such as `"10ms"`
/// or `"PT0.01S"` through Jiff's Serde implementation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Minimum size in bytes for a large allocation finding.
    pub large_allocation_bytes: u64,
    /// Minimum size in bytes for a very large allocation finding.
    pub very_large_allocation_bytes: u64,
    /// Minimum allocation count for a churn finding.
    pub high_allocation_count: u64,
    /// Minimum allocated bytes for a churn finding.
    pub high_allocated_bytes: u64,
    /// Minimum retained events for an actionable contention finding.
    pub contention_events: u64,
    /// Minimum duration for a long asynchronous poll.
    pub long_async_poll: SignedDuration,
    /// Minimum duration for a very long asynchronous poll.
    pub very_long_async_poll: SignedDuration,
    /// Strict duration boundary for a slow task poll.
    pub slow_task_poll: SignedDuration,
    /// Strict percentage boundary for frequent slow task polls.
    pub slow_task_poll_percent: u64,
    /// Minimum blocking queue delay for a finding.
    pub long_blocking_queue: SignedDuration,
    /// Minimum blocking queue delay for a high-severity finding.
    pub very_long_blocking_queue: SignedDuration,
    /// Minimum blocking execution duration used by advice.
    pub long_blocking_execution: SignedDuration,
    /// Minimum recorded lookup hits and misses for a low-hit-rate finding. Errors do not count.
    pub cache_lookups: u64,
    /// Minimum percentage of misses among recorded lookup hits and misses.
    pub cache_miss_percent: u64,
    /// Maximum findings retained for one category.
    pub max_category_findings: usize,
    /// Maximum spawn sites reported for tasks with frequent slow polls.
    pub max_slow_poll_task_findings: usize,
    /// Maximum findings retained in one report.
    pub max_findings: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            large_allocation_bytes: 256 * 1024,
            very_large_allocation_bytes: 1024 * 1024,
            high_allocation_count: 1_000,
            high_allocated_bytes: 8 * 1024 * 1024,
            contention_events: 50,
            long_async_poll: SignedDuration::from_millis(10),
            very_long_async_poll: SignedDuration::from_millis(50),
            slow_task_poll: SignedDuration::from_micros(500),
            slow_task_poll_percent: 10,
            long_blocking_queue: SignedDuration::from_millis(50),
            very_long_blocking_queue: SignedDuration::from_millis(500),
            long_blocking_execution: SignedDuration::from_millis(250),
            cache_lookups: 100,
            cache_miss_percent: 50,
            max_category_findings: 8,
            max_slow_poll_task_findings: 5,
            max_findings: 20,
        }
    }
}

impl Config {
    /// Returns whether slow polls cross the strict frequency threshold.
    #[must_use]
    pub fn has_frequent_slow_polls(&self, slow: u64, tracked: u64) -> bool {
        tracked != 0 && u128::from(slow) * 100 > u128::from(tracked) * u128::from(self.slow_task_poll_percent)
    }

    /// Returns whether a poll or scheduling delay crosses the asynchronous threshold.
    #[must_use]
    pub fn is_long_async_poll(&self, maximum: SignedDuration, samples: u64) -> bool {
        maximum >= self.long_async_poll && (samples >= 3 || maximum >= self.very_long_async_poll)
    }

    /// Returns whether a delay crosses the blocking queue threshold.
    #[must_use]
    pub fn is_long_blocking_queue(&self, maximum: SignedDuration, executions: u64) -> bool {
        maximum >= self.long_blocking_queue && executions >= 3
    }

    /// Returns whether an execution crosses the blocking threshold.
    #[must_use]
    pub fn is_long_blocking_execution(&self, duration: SignedDuration) -> bool {
        duration >= self.long_blocking_execution
    }
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::Config;

    #[test]
    fn default_policy_and_threshold_boundaries_are_exact() {
        let config = Config::default();
        assert_eq!(
            (
                config.large_allocation_bytes,
                config.very_large_allocation_bytes,
                config.high_allocation_count,
                config.high_allocated_bytes,
                config.contention_events,
                config.slow_task_poll_percent,
                config.cache_lookups,
                config.cache_miss_percent,
                config.max_category_findings,
                config.max_slow_poll_task_findings,
                config.max_findings,
            ),
            (256 * 1_024, 1_024 * 1_024, 1_000, 8 * 1_024 * 1_024, 50, 10, 100, 50, 8, 5, 20)
        );
        assert_eq!(
            (
                config.long_async_poll,
                config.very_long_async_poll,
                config.slow_task_poll,
                config.long_blocking_queue,
                config.very_long_blocking_queue,
                config.long_blocking_execution,
            ),
            (
                SignedDuration::from_millis(10),
                SignedDuration::from_millis(50),
                SignedDuration::from_micros(500),
                SignedDuration::from_millis(50),
                SignedDuration::from_millis(500),
                SignedDuration::from_millis(250),
            )
        );

        assert!(!config.has_frequent_slow_polls(1, 0));
        assert!(!config.has_frequent_slow_polls(1, 10));
        assert!(config.has_frequent_slow_polls(2, 10));
        assert!(config.has_frequent_slow_polls(2, 19));
        let third = Config {
            slow_task_poll_percent: 33,
            ..config
        };
        assert!(third.has_frequent_slow_polls(1, 3));

        assert!(!config.is_long_async_poll(SignedDuration::from_millis(9), 3));
        assert!(!config.is_long_async_poll(SignedDuration::from_millis(10), 2));
        assert!(config.is_long_async_poll(SignedDuration::from_millis(10), 3));
        assert!(config.is_long_async_poll(SignedDuration::from_millis(50), 1));

        assert!(!config.is_long_blocking_queue(SignedDuration::from_millis(49), 3));
        assert!(!config.is_long_blocking_queue(SignedDuration::from_millis(50), 2));
        assert!(config.is_long_blocking_queue(SignedDuration::from_millis(50), 3));

        assert!(!config.is_long_blocking_execution(SignedDuration::from_millis(249)));
        assert!(config.is_long_blocking_execution(SignedDuration::from_millis(250)));
    }
}
