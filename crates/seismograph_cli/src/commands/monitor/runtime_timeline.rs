// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Retained execution evidence. Gaps are unobserved, never proof of an idle executor.

use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TimeWindow {
    pub(super) start: u64,
    pub(super) end: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Interval {
    pub(super) start: u64,
    pub(super) end: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PollExecution {
    pub(super) interval: Interval,
    pub(super) poll_delay: Option<Duration>,
    pub(super) identity: Option<PollIdentity>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct PollIdentity {
    pub(super) thread_id: u64,
    pub(super) finish_sequence: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ExecutionMetrics {
    pub(super) poll_count: u64,
    pub(super) median_poll_nanos: Option<u64>,
    pub(super) max_poll_nanos: Option<u64>,
    pub(super) polls: Vec<Interval>,
    pub(super) poll_executions: Vec<PollExecution>,
    pub(super) ready: Arc<[Interval]>,
    pub(super) poll_samples: Vec<u64>,
    pub(super) ready_samples: Arc<[u64]>,
}

impl ExecutionMetrics {
    // #[gamma::skip(all, reason = "This private metrics finalizer sorts polls, merges activity, and derives summary statistics; model tests cover the resulting metrics")]
    pub(super) fn finish(&mut self, _window: Option<TimeWindow>) {
        self.poll_count = u64::try_from(self.poll_samples.len()).unwrap_or(u64::MAX);
        self.max_poll_nanos = self.poll_samples.iter().copied().max();
        self.median_poll_nanos = median_nanos(&mut self.poll_samples);
        self.poll_executions
            .sort_unstable_by_key(|poll| (poll.interval.start, poll.interval.end, poll.identity));
        self.polls = union(&self.polls);
    }
}

pub(super) fn median_nanos(samples: &mut [u64]) -> Option<u64> {
    if samples.is_empty() {
        return None;
    }
    let middle = samples.len() / 2;
    let even = samples.len().is_multiple_of(2);
    let (lower, upper, _) = samples.select_nth_unstable(middle);
    if even {
        let lower = lower
            .iter()
            .copied()
            .max()
            .expect("a nonempty even-length slice has at least one lower sample");
        Some(lower + (*upper - lower) / 2)
    } else {
        Some(*upper)
    }
}

pub(super) fn union(intervals: &[Interval]) -> Vec<Interval> {
    let mut ordered = intervals
        .iter()
        .copied()
        .filter(|interval| interval.start <= interval.end)
        .collect::<Vec<_>>();
    ordered.sort_unstable_by_key(|interval| (interval.start, interval.end));
    let mut merged: Vec<Interval> = Vec::new();
    for interval in ordered {
        if let Some(last) = merged.last_mut()
            && interval.start <= last.end
        {
            last.end = last.end.max(interval.end);
        } else {
            merged.push(interval);
        }
    }
    merged
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct HistogramBin {
    pub(super) lower: u64,
    pub(super) upper: u64,
    pub(super) count: u64,
}

pub(super) const HISTOGRAM_BINS: usize = 12;

/// Equal-width inclusive duration buckets across the observed minimum and maximum.
pub(super) fn histogram(samples: &[u64], count: usize) -> Vec<HistogramBin> {
    if count == 0 || samples.is_empty() {
        return Vec::new();
    }
    let minimum = *samples.iter().min().expect("nonempty samples checked above");
    let maximum = *samples.iter().max().expect("nonempty samples checked above");
    let span = u128::from(maximum) - u128::from(minimum) + 1;
    let requested = count.min(HISTOGRAM_BINS);
    let requested = u128::try_from(requested).expect("usize always fits in u128");
    let count = usize::try_from(span.min(requested)).expect("bucket count is at most HISTOGRAM_BINS");
    let count_u128 = u128::try_from(count).expect("bucket count is at most HISTOGRAM_BINS");
    let minimum_u128 = u128::from(minimum);
    let mut result = (0..count)
        .map(|index| {
            let index = u128::try_from(index).expect("bucket index is at most HISTOGRAM_BINS");
            let lower = minimum_u128 + index * span / count_u128;
            let upper = minimum_u128 + (index + 1) * span / count_u128 - 1;
            HistogramBin {
                lower: u64::try_from(lower).expect("bucket boundary does not exceed the observed maximum"),
                upper: u64::try_from(upper).expect("bucket boundary does not exceed the observed maximum"),
                count: 0,
            }
        })
        .collect::<Vec<_>>();
    for sample in samples {
        let index = result.partition_point(|bin| bin.upper < *sample);
        result[index].count += 1;
    }
    result
}

// #[gamma::skip(all, reason = "This private timeline helper filters empty histogram bins; histogram tests cover retained counts and zero-valued samples")]
pub(super) fn populated_histogram(samples: &[u64], count: usize) -> Vec<HistogramBin> {
    histogram(samples, count).into_iter().filter(|bin| bin.count != 0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_is_exact_not_average_and_distinguishes_zero() {
        assert_eq!(
            (
                median_nanos(&mut []),
                median_nanos(&mut [0]),
                median_nanos(&mut [0, 0]),
                median_nanos(&mut [1, 2, 900]),
                median_nanos(&mut [100, 1, 2]),
                median_nanos(&mut [9, 1, 4, 2]),
                median_nanos(&mut [100, 4, 1, 3]),
                median_nanos(&mut [u64::MAX]),
                median_nanos(&mut [u64::MAX, u64::MAX]),
                median_nanos(&mut [u64::MAX, u64::MAX - 1]),
                median_nanos(&mut [u64::MAX, 0]),
                median_nanos(&mut [u64::MAX, u64::MAX - 2]),
            ),
            (
                None,
                Some(0),
                Some(0),
                Some(2),
                Some(2),
                Some(3),
                Some(3),
                Some(u64::MAX),
                Some(u64::MAX),
                Some(u64::MAX - 1),
                Some(u64::MAX / 2),
                Some(u64::MAX - 1),
            )
        );
    }

    #[test]
    fn union_ignores_reversed_intervals_without_losing_valid_activity() {
        assert_eq!(
            union(&[
                Interval { start: 5, end: 9 },
                Interval { start: 1, end: 3 },
                Interval { start: 3, end: 4 },
                Interval { start: 11, end: 11 },
                Interval { start: 15, end: 12 },
            ]),
            [
                Interval { start: 1, end: 4 },
                Interval { start: 5, end: 9 },
                Interval { start: 11, end: 11 },
            ]
        );
    }

    #[test]
    fn finishing_metrics_preserves_ordered_poll_executions_before_merging_activity() {
        let mut metrics = ExecutionMetrics {
            polls: vec![Interval { start: 5, end: 10 }, Interval { start: 1, end: 6 }],
            poll_executions: vec![
                PollExecution {
                    interval: Interval { start: 5, end: 10 },
                    poll_delay: Some(Duration::from_nanos(2)),
                    identity: None,
                },
                PollExecution {
                    interval: Interval { start: 1, end: 6 },
                    poll_delay: None,
                    identity: None,
                },
            ],
            poll_samples: vec![5, 5],
            ..ExecutionMetrics::default()
        };

        metrics.finish(None);

        assert_eq!(
            metrics.poll_executions,
            [
                PollExecution {
                    interval: Interval { start: 1, end: 6 },
                    poll_delay: None,
                    identity: None,
                },
                PollExecution {
                    interval: Interval { start: 5, end: 10 },
                    poll_delay: Some(Duration::from_nanos(2)),
                    identity: None,
                }
            ]
        );
        assert_eq!(metrics.polls, [Interval { start: 1, end: 10 }]);
    }

    #[test]
    fn histogram_retains_zero_and_extreme_samples_once() {
        let samples = [0, 0, 1, 2, 3, 4, 1_000_000, u64::MAX];
        let bins = histogram(&samples, 12);
        assert_eq!(bins.iter().map(|bin| bin.count).sum::<u64>(), 8);
        assert_eq!(bins.first().unwrap().lower, 0);
        assert_eq!(bins.last().unwrap().upper, u64::MAX);
        assert!(bins.windows(2).all(|pair| pair[0].upper + 1 == pair[1].lower));
    }

    #[test]
    fn histogram_uses_observed_minimum_and_maximum_boundaries() {
        assert_eq!(
            histogram(&[100, 110, 120], 2),
            [
                HistogramBin {
                    lower: 100,
                    upper: 109,
                    count: 1
                },
                HistogramBin {
                    lower: 110,
                    upper: 120,
                    count: 2
                }
            ]
        );
        assert_eq!(
            histogram(&[42, 42], HISTOGRAM_BINS),
            [HistogramBin {
                lower: 42,
                upper: 42,
                count: 2
            }]
        );
    }

    #[test]
    fn histogram_adapts_to_small_ranges_and_narrow_panels() {
        assert_eq!(histogram(&[0], HISTOGRAM_BINS).len(), 1);
        assert_eq!(histogram(&[5, 6], usize::MAX).len(), 2);
        assert_eq!(histogram(&(0..20).collect::<Vec<_>>(), usize::MAX).len(), 12);
        assert_eq!(
            histogram(&[0, 10, u64::MAX], 1),
            [HistogramBin {
                lower: 0,
                upper: u64::MAX,
                count: 3
            }]
        );
        for width in 1..=HISTOGRAM_BINS {
            let bins = histogram(&[10, 20, 30, 40, 50], width);
            assert_eq!(bins.len(), width);
            assert_eq!(bins.iter().map(|bin| bin.count).sum::<u64>(), 5);
            assert_eq!(bins.first().unwrap().lower, 10);
            assert_eq!(bins.last().unwrap().upper, 50);
            assert!(bins.windows(2).all(|pair| pair[0].upper + 1 == pair[1].lower));
        }

        assert!(histogram(&[], HISTOGRAM_BINS).is_empty());
        assert!(histogram(&[1], 0).is_empty());
    }

    #[test]
    fn populated_histogram_removes_empty_buckets_but_keeps_measured_zero() {
        let bins = populated_histogram(&[0, 10, 1_000_000], HISTOGRAM_BINS);
        assert_eq!(bins.iter().map(|bin| bin.count).sum::<u64>(), 3);
        assert!(bins.iter().all(|bin| bin.count != 0));
        assert_eq!(bins[0].lower, 0);
    }
}
