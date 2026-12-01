// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::OnceCell;

use nm::{Event, Magnitude, MetricsPusher, Push};

const MILLIS: &[Magnitude] = &[0, 1, 20, 50, 100, 1_000, 10_000];
const TASKS_TOUCHED: &[Magnitude] = &[0, 1, 10, 100, 1_000];
const TASKS_MANAGED: &[Magnitude] = &[0, 1, 10, 100, 1_000];

/// One registration per event and thread, shared by successive executors.
#[derive(Debug, Default)]
pub(crate) struct ExecutorMetrics {
    pusher: MetricsPusher,
    aborted: OnceCell<Event<Push>>,
    accepted: OnceCell<Event<Push>>,
    completed: OnceCell<Event<Push>>,
    inactivated: OnceCell<Event<Push>>,
    dropped: OnceCell<Event<Push>>,
    activated: OnceCell<Event<Push>>,
    duration: OnceCell<Event<Push>>,
    gap: OnceCell<Event<Push>>,
    continued: OnceCell<Event<Push>>,
    suspended: OnceCell<Event<Push>>,
}

impl ExecutorMetrics {
    fn event<'a>(&self, slot: &'a OnceCell<Event<Push>>, name: &'static str, buckets: Option<&'static [Magnitude]>) -> &'a Event<Push> {
        slot.get_or_init(|| {
            let builder = Event::builder().name(name);
            let builder = match buckets {
                Some(buckets) => builder.histogram(buckets),
                None => builder,
            };
            builder.pusher(&self.pusher).build()
        })
    }

    pub(crate) fn tasks_aborted_on_shutdown(&self) -> &Event<Push> {
        self.event(&self.aborted, "ae_tasks_aborted_on_shutdown", None)
    }

    pub(crate) fn initialize_abort_event(&self) {
        _ = self.tasks_aborted_on_shutdown();
    }

    pub(crate) fn tasks_accepted(&self) -> &Event<Push> {
        self.event(&self.accepted, "ae_tasks_accepted_per_cycle", Some(TASKS_MANAGED))
    }

    pub(crate) fn tasks_completed(&self) -> &Event<Push> {
        self.event(&self.completed, "ae_tasks_completed_per_cycle", Some(TASKS_TOUCHED))
    }

    pub(crate) fn tasks_inactivated(&self) -> &Event<Push> {
        self.event(&self.inactivated, "ae_tasks_inactivated_per_cycle", Some(TASKS_TOUCHED))
    }

    pub(crate) fn tasks_dropped(&self) -> &Event<Push> {
        self.event(&self.dropped, "ae_tasks_dropped_per_cycle", Some(TASKS_MANAGED))
    }

    pub(crate) fn tasks_activated_from_wakes(&self) -> &Event<Push> {
        self.event(&self.activated, "ae_tasks_activated_via_awakened_set", None)
    }

    pub(crate) fn record_poll_counts(&self, pending: usize, completed: usize) {
        if pending != 0 {
            self.tasks_inactivated().observe(pending);
        }
        if completed != 0 {
            self.tasks_completed().observe(completed);
            self.tasks_dropped().observe(completed);
        }
    }

    pub(crate) fn push(&self) {
        self.pusher.push();
    }

    #[cfg(test)]
    pub(crate) fn pusher(&self) -> &MetricsPusher {
        &self.pusher
    }

    pub(crate) fn cycle_duration_millis(&self) -> &Event<Push> {
        self.event(&self.duration, "ae_cycle_duration_millis", Some(MILLIS))
    }

    pub(crate) fn cycle_gap_millis(&self) -> &Event<Push> {
        self.event(&self.gap, "ae_cycle_gap_millis", Some(MILLIS))
    }

    pub(crate) fn cycle_outcome_continue(&self) -> &Event<Push> {
        self.event(&self.continued, "ae_cycle_outcome_continue", None)
    }

    pub(crate) fn cycle_outcome_suspend(&self) -> &Event<Push> {
        self.event(&self.suspended, "ae_cycle_outcome_suspend", None)
    }
}
