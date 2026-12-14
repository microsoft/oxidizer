// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Live counter deltas, separate from manually captured or filtered event data.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use seismograph_protocol::message::{EventClassCounts, RecorderActivity, ThreadRecorderStatistics};

pub(super) const CLASS_LABELS: [&str; 6] = ["Allocations", "General", "Arc deref", "Runtime", "I/O", "Cache"];
const HISTORY_LENGTH: usize = 120;

pub(super) type RecorderUpdate = RecorderActivity;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Availability {
    #[default]
    Waiting,
    Supported,
}

#[derive(Clone, Debug)]
pub(super) struct ClassRateSample {
    pub(super) captured_at: Instant,
    pub(super) rates: [u64; 6],
}

#[derive(Clone, Debug)]
pub(super) struct ThreadActivity {
    pub(super) statistics: ThreadRecorderStatistics,
    pub(super) rate: Option<u64>,
    pub(super) history: VecDeque<u64>,
}

#[derive(Default)]
pub(super) struct LiveActivity {
    pub(super) availability: Availability,
    pub(super) stale: bool,
    pub(super) samples: VecDeque<ClassRateSample>,
    pub(super) threads: Vec<ThreadActivity>,
    pub(super) hidden_internal_threads: usize,
    previous: Option<(u64, [u64; 6], Instant)>,
}

impl LiveActivity {
    /// Returns whether the counter epoch changed, invalidating aggregate rate baselines too.
    pub(super) fn record(&mut self, activity: RecorderActivity, now: Instant) -> bool {
        let counts = class_counts(activity.class_events);
        let reset = self.previous.is_some_and(|(session, previous, _)| {
            session != activity.session_id || counts.iter().zip(previous).any(|(current, previous)| *current < previous)
        });
        let prior_threads = if reset {
            self.samples.clear();
            self.previous = None;
            Vec::new()
        } else {
            std::mem::take(&mut self.threads)
        };
        let elapsed = self.previous.and_then(|(_, _, observed)| now.checked_duration_since(observed));
        if let Some((_, previous, _)) = self.previous
            && let Some(elapsed) = elapsed.filter(|duration| !duration.is_zero())
            && let Some(rates) = class_rates(previous, counts, elapsed)
        {
            self.samples.push_back(ClassRateSample { captured_at: now, rates });
            drop(self.samples.drain(..self.samples.len().saturating_sub(HISTORY_LENGTH)));
        }
        let mut previous = prior_threads
            .into_iter()
            .map(|thread| (thread.statistics.thread_id, thread))
            .collect::<BTreeMap<_, _>>();
        self.threads = activity
            .threads
            .into_iter()
            .map(|statistics| {
                let before = previous.remove(&statistics.thread_id);
                let current_rate = before
                    .as_ref()
                    .and_then(|before| rate(before.statistics.total_events, statistics.total_events, elapsed?));
                let mut history = before.map_or_else(VecDeque::new, |thread| thread.history);
                if let Some(rate) = current_rate {
                    history.push_back(rate);
                    drop(history.drain(..history.len().saturating_sub(HISTORY_LENGTH)));
                } else {
                    history.clear();
                }
                ThreadActivity {
                    statistics,
                    rate: current_rate,
                    history,
                }
            })
            .collect();
        self.hidden_internal_threads = self
            .threads
            .iter()
            .filter(|thread| Self::internal_thread(&thread.statistics))
            .count();
        self.threads.retain(|thread| !Self::internal_thread(&thread.statistics));
        self.threads.sort_unstable_by_key(|thread| thread.statistics.thread_id);
        self.previous = Some((activity.session_id, counts, now));
        self.availability = Availability::Supported;
        self.stale = false;
        reset
    }

    fn internal_thread(statistics: &ThreadRecorderStatistics) -> bool {
        statistics.name.starts_with("seismograph-monitor")
    }
}

const fn class_counts(counts: EventClassCounts) -> [u64; 6] {
    [
        counts.allocations,
        counts.general_events,
        counts.arc_dereferences,
        counts.runtime_tasks,
        counts.io,
        counts.cache,
    ]
}

fn rate(previous: u64, current: u64, elapsed: Duration) -> Option<u64> {
    let difference = current.checked_sub(previous)?;
    let per_second = (u128::from(difference) * 1_000_000_000).checked_div(elapsed.as_nanos())?;
    Some(u64::try_from(per_second).unwrap_or(u64::MAX))
}

fn class_rates(previous: [u64; 6], current: [u64; 6], elapsed: Duration) -> Option<[u64; 6]> {
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Each initial value is overwritten before the array is returned.")]
    let mut rates = [0; 6];
    for index in 0..rates.len() {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The caller rejects regressed counters and zero intervals before calculating class rates.")]
        rates[index] = rate(previous[index], current[index], elapsed)?;
    }
    Some(rates)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(session_id: u64, counts: [u64; 6], threads: &[(u64, u64)]) -> RecorderActivity {
        RecorderActivity {
            session_id,
            class_events: EventClassCounts {
                allocations: counts[0],
                general_events: counts[1],
                arc_dereferences: counts[2],
                runtime_tasks: counts[3],
                io: counts[4],
                cache: counts[5],
            },
            threads: threads
                .iter()
                .map(|&(thread_id, total_events)| ThreadRecorderStatistics {
                    thread_id,
                    total_events,
                    retained_events: total_events.min(64),
                    event_capacity: 64,
                    ..ThreadRecorderStatistics::default()
                })
                .collect(),
            ..RecorderActivity::default()
        }
    }

    #[test]
    fn class_rates_use_elapsed_time_and_thread_rates_use_identity_not_row_position() {
        let mut live = LiveActivity::default();
        let start = Instant::now();
        live.record(activity(1, [10, 20, 30, 40, 50, 60], &[(7, 100), (2, 5)]), start);
        assert!(live.samples.is_empty());
        assert!(live.threads.iter().all(|thread| thread.rate.is_none()));
        live.record(
            activity(1, [12, 24, 36, 48, 60, 72], &[(9, 80), (2, 9), (7, 112)]),
            start + Duration::from_secs(2),
        );
        assert_eq!(live.samples.back().unwrap().rates, [1, 2, 3, 4, 5, 6]);
        assert_eq!(
            live.threads
                .iter()
                .map(|thread| (thread.statistics.thread_id, thread.rate))
                .collect::<Vec<_>>(),
            [(2, Some(2)), (7, Some(6)), (9, None)]
        );
    }

    #[test]
    fn new_epochs_and_regressed_counters_do_not_spike_even_if_totals_overtake_old_values() {
        let mut live = LiveActivity::default();
        let start = Instant::now();
        live.record(activity(1, [10; 6], &[(1, 10)]), start);
        assert!(!live.record(activity(1, [20; 6], &[(1, 20)]), start + Duration::from_secs(1)));
        assert_eq!(live.threads[0].history, [10]);
        assert!(live.record(activity(2, [100; 6], &[(1, 100)]), start + Duration::from_secs(2)));
        assert!(live.samples.is_empty());
        assert_eq!(live.threads[0].rate, None);
        assert!(live.threads[0].history.is_empty());
        let reset_counts = [1, 100, 100, 100, 100, 100];
        assert!(live.record(activity(2, reset_counts, &[(1, 1)]), start + Duration::from_secs(3)));
        assert!(live.samples.is_empty());
        live.record(activity(2, reset_counts, &[(1, 1)]), start + Duration::from_secs(4));
        assert_eq!((live.samples.back().unwrap().rates, live.threads[0].rate), ([0; 6], Some(0)));
    }

    #[test]
    fn a_thread_sample_without_forward_time_discards_its_rate_history() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        for observed in [start, later] {
            let mut live = LiveActivity::default();
            live.record(activity(1, [10; 6], &[(1, 10)]), start);
            live.record(activity(1, [20; 6], &[(1, 20)]), later);
            assert_eq!(live.threads[0].history, [10]);
            live.stale = true;

            assert!(!live.record(activity(1, [30; 6], &[(1, 30)]), observed));
            assert_eq!(live.threads[0].rate, None);
            assert!(live.threads[0].history.is_empty());
            assert!(!live.stale);
        }
    }

    #[test]
    fn retired_threads_keep_rates_without_claiming_retained_events_after_ring_release() {
        let mut live = LiveActivity::default();
        let start = Instant::now();
        live.record(activity(1, [100; 6], &[(1, 100), (2, 100)]), start);
        let mut after = activity(1, [102; 6], &[(1, 100), (2, 112)]);
        after.threads[0].retired = true;
        after.threads[0].event_capacity = 0;
        after.threads[0].retained_events = 0;
        assert!(!live.record(after, start + Duration::from_secs(1)));
        assert_eq!(live.samples.back().unwrap().rates, [2; 6]);
        assert_eq!(
            live.threads.iter().map(|thread| thread.rate).collect::<Vec<_>>(),
            [Some(0), Some(12)]
        );
        assert_eq!(
            (
                live.threads[0].statistics.event_capacity,
                live.threads[0].statistics.retained_events
            ),
            (0, 0)
        );
    }

    #[test]
    fn rate_handles_zero_intervals_resets_large_counts_and_real_zeroes() {
        assert_eq!(
            [
                rate(0, 1, Duration::ZERO),
                rate(2, 1, Duration::from_secs(1)),
                rate(1, 1, Duration::from_secs(1)),
                rate(0, 1, Duration::from_nanos(1)),
                rate(0, u64::MAX, Duration::from_nanos(1))
            ],
            [None, None, Some(0), Some(1_000_000_000), Some(u64::MAX)],
        );
    }

    #[test]
    fn histories_are_bounded() {
        let mut live = LiveActivity::default();
        let start = Instant::now();
        for count in 0..130 {
            live.record(activity(1, [count; 6], &[(1, count)]), start + Duration::from_secs(count));
        }

        assert_eq!(
            (live.samples.len(), live.threads[0].history.len()),
            (HISTORY_LENGTH, HISTORY_LENGTH)
        );
    }

    #[test]
    fn telemetry_monitor_threads_are_summarized_instead_of_listed() {
        let mut live = LiveActivity::default();
        let start = Instant::now();
        live.record(
            RecorderActivity {
                session_id: 1,
                threads: vec![
                    ThreadRecorderStatistics {
                        thread_id: 1,
                        name: "arty-async-0".into(),
                        event_capacity: 64,
                        ..ThreadRecorderStatistics::default()
                    },
                    ThreadRecorderStatistics {
                        thread_id: 2,
                        name: "seismograph-monitor".into(),
                        event_capacity: 64,
                        ..ThreadRecorderStatistics::default()
                    },
                    ThreadRecorderStatistics {
                        thread_id: 3,
                        name: "seismograph-monitor-client".into(),
                        retired: true,
                        ..ThreadRecorderStatistics::default()
                    },
                ],
                ..RecorderActivity::default()
            },
            start,
        );

        assert_eq!(live.hidden_internal_threads, 2);
        assert_eq!(
            live.threads
                .iter()
                .map(|thread| thread.statistics.name.as_str())
                .collect::<Vec<_>>(),
            ["arty-async-0"]
        );
    }
}
