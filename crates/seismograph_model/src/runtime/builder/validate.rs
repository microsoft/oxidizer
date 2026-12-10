// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;
use std::time::Duration;

use foldhash::{HashMap, HashMapExt};
use seismograph::recorder::event::{EventKind, EventPayload};
use seismograph::recorder::runtime::{RuntimeId, TaskId};
use seismograph_runtime::TaskOutcome;

use super::super::{DiagnosticKind, Diagnostics, DurationSummary, TaskKey, TaskState, WorkerKind};
use super::state::PollDraft;
use crate::capture::{CompactEvent, Storage};
use crate::{EventCollection, EventSummary};

pub(super) fn validate_poll_range(storage: &Storage, indices: &[usize]) -> Option<DiagnosticKind> {
    for pair in indices.windows(2) {
        let previous = &storage.events[pair[0]];
        let current = &storage.events[pair[1]];
        if previous.sequence.get().checked_add(1) != Some(current.sequence.get()) {
            return Some(DiagnosticKind::DiscontinuousPoll);
        }
        if previous.timestamp > current.timestamp {
            return Some(DiagnosticKind::ReversedPollTimestamp);
        }
    }
    None
}

pub(super) fn validate_execution_range(storage: &Storage, indices: &[usize], duration_nanos: u64) -> Option<DiagnosticKind> {
    for pair in indices.windows(2) {
        let previous = &storage.events[pair[0]];
        let current = &storage.events[pair[1]];
        if previous.sequence.get().checked_add(1) != Some(current.sequence.get()) {
            return Some(DiagnosticKind::DiscontinuousExecution);
        }
        if previous.timestamp > current.timestamp {
            return Some(DiagnosticKind::ReversedExecutionTimestamp);
        }
    }
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Every execution range contains its start and finish events.")]
    let start = &storage.events[*indices.first()?];
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Every execution range contains its start and finish events.")]
    let finish = &storage.events[*indices.last()?];
    if finish.timestamp.ticks().checked_sub(start.timestamp.ticks()) != Some(duration_nanos) {
        return Some(DiagnosticKind::ExecutionDurationMismatch);
    }
    None
}

pub(super) fn reject_concurrent_polls(candidates: &mut [(TaskKey, PollDraft)]) {
    let mut by_task = HashMap::<TaskKey, Vec<usize>>::new();
    for (index, (key, candidate)) in candidates.iter().enumerate() {
        if candidate.rejection.is_none() {
            by_task.entry(key.clone()).or_default().push(index);
        }
    }
    for mut indices in by_task.into_values() {
        indices.sort_by_key(|&index| candidates[index].1.started_at);
        // #[gamma::skip(range.exclusive_to_inclusive, reason = "The inclusive endpoint is indices.len(), which is not a valid candidate index and always panics before producing a verdict.")]
        for left in 0..indices.len() {
            // #[gamma::skip(arith.add_to_mul, literal.int_decrement, reason = "Starting at left only adds a self-comparison on the same thread, which cannot reject a poll.")]
            for right in left + 1..indices.len() {
                let left_index = indices[left];
                let right_index = indices[right];
                if candidates[right_index].1.started_at > candidates[left_index].1.finished_at {
                    // #[gamma::skip(loop.break_to_continue, reason = "Candidates are sorted by start time. Later candidates also cannot overlap this poll.")]
                    break;
                }
                if candidates[left_index].1.thread != candidates[right_index].1.thread {
                    candidates[left_index].1.rejection = Some(DiagnosticKind::ConcurrentPoll);
                    candidates[right_index].1.rejection = Some(DiagnosticKind::ConcurrentPoll);
                }
            }
        }
    }
}

pub(super) fn event_collection(storage: &Arc<Storage>, mut indices: Vec<usize>) -> EventCollection {
    indices.sort_unstable();
    // #[gamma::skip(iter.remove_dedup, reason = "Poll and execution ranges contain unique indexes, and task indexes come from a BTreeSet.")]
    indices.dedup();
    let retained = count(indices.len());
    EventCollection::new(
        Arc::clone(storage),
        indices,
        EventSummary {
            reported: None,
            retained,
            lost: None,
            selected: retained,
        },
    )
}

pub(super) fn duration_summary_slice(samples: &[Duration]) -> DurationSummary {
    // #[gamma::skip(match_arm.never_matches, tag = "equivalent", reason = "Empty and single-element arms are zero-allocation fast-paths; duration_summary computes the exact same summary.")]
    match samples {
        [] => DurationSummary::default(),
        [only] => DurationSummary {
            samples: 1,
            total: *only,
            minimum: Some(*only),
            mean: Some(*only),
            median: Some(*only),
            maximum: Some(*only),
        },
        _ => duration_summary(samples.to_vec()),
    }
}

pub(super) fn duration_summary(mut samples: Vec<Duration>) -> DurationSummary {
    if samples.is_empty() {
        return DurationSummary::default();
    }
    // #[gamma::skip(cond.always_false, literal.int_decrement, tag = "equivalent", reason = "The 1-element fast-path avoids sorting and dividing by one; the general path computes the exact same DurationSummary.")]
    if samples.len() == 1 {
        let only = samples[0];
        return DurationSummary {
            samples: 1,
            total: only,
            minimum: Some(only),
            mean: Some(only),
            median: Some(only),
            maximum: Some(only),
        };
    }
    samples.sort_unstable();
    let total = samples.iter().copied().fold(Duration::ZERO, Duration::saturating_add);
    let count = count(samples.len());
    let middle = samples.len() / 2;
    let median = if samples.len().is_multiple_of(2) {
        let lower = samples[middle - 1];
        let span = samples[middle]
            .checked_sub(lower)
            .expect("sorted samples make the upper middle duration at least the lower middle duration");
        lower
            .checked_add(span / 2)
            .expect("the midpoint cannot exceed the upper middle duration")
    } else {
        samples[middle]
    };
    DurationSummary {
        samples: count,
        total,
        minimum: samples.first().copied(),
        mean: divide_duration(total, count),
        median: Some(median),
        maximum: samples.last().copied(),
    }
}

pub(super) fn divide_duration(duration: Duration, divisor: u64) -> Option<Duration> {
    if divisor == 0 {
        return None;
    }
    let nanos = duration.as_nanos() / u128::from(divisor);
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Dividing a Duration by a positive value cannot exceed Duration::MAX seconds.")]
    let seconds = u64::try_from(nanos / 1_000_000_000).ok()?;
    let subsecond_nanos = u32::try_from(nanos % 1_000_000_000).expect("a nanosecond remainder is always less than one billion");
    Some(Duration::new(seconds, subsecond_nanos))
}

pub(super) fn diagnostics_for_runtime(diagnostics: &Diagnostics, runtime_id: RuntimeId) -> Diagnostics {
    let entries = diagnostics
        .entries
        .iter()
        .filter(|diagnostic| diagnostic.runtime_id == runtime_id)
        .cloned()
        .collect::<Vec<_>>();
    Diagnostics {
        skipped_polls: count(entries.iter().filter(|entry| is_poll_diagnostic(&entry.kind)).count()),
        skipped_executions: count(entries.iter().filter(|entry| is_execution_diagnostic(&entry.kind)).count()),
        entries: entries.into_boxed_slice(),
    }
}

fn is_poll_diagnostic(kind: &DiagnosticKind) -> bool {
    matches!(
        kind,
        DiagnosticKind::MissingPollStart
            | DiagnosticKind::MissingPollFinish
            | DiagnosticKind::NestedPoll
            | DiagnosticKind::ConflictingPoll
            | DiagnosticKind::DiscontinuousPoll
            | DiagnosticKind::ReversedPollTimestamp
            | DiagnosticKind::RuntimeEventsDisabled
            | DiagnosticKind::RuntimeEventsSampled
            | DiagnosticKind::ConcurrentPoll
    )
}

fn is_execution_diagnostic(kind: &DiagnosticKind) -> bool {
    matches!(
        kind,
        DiagnosticKind::MissingExecutionStart
            | DiagnosticKind::MissingExecutionFinish
            | DiagnosticKind::ConflictingExecution
            | DiagnosticKind::ExecutionEventsDisabled
            | DiagnosticKind::ExecutionEventsSampled
            | DiagnosticKind::DiscontinuousExecution
            | DiagnosticKind::ReversedExecutionTimestamp
            | DiagnosticKind::ExecutionDurationMismatch
    )
}

pub(super) fn poll_outcome(value: u64) -> Option<TaskOutcome> {
    match value {
        1 => Some(TaskOutcome::Completed),
        2 => Some(TaskOutcome::Cancelled),
        3 => Some(TaskOutcome::Panicked),
        _ => None,
    }
}

pub(super) fn adjacent_poll_outcome(finish: &CompactEvent, next: &CompactEvent) -> Option<TaskOutcome> {
    let (EventPayload::Runtime(poll), EventPayload::Runtime(terminal)) = (finish.payload, next.payload) else {
        return None;
    };
    if poll.runtime_id != terminal.runtime_id
        || poll.subject_id != terminal.subject_id
        || finish.sequence.get().checked_add(1) != Some(next.sequence.get())
        || finish.timestamp != next.timestamp
    {
        return None;
    }
    // Dropping a pending task also emits TaskCanceled, independent of its last poll.
    match next.kind {
        EventKind::TaskCompleted => Some(TaskOutcome::Completed),
        EventKind::TaskPanicked => Some(TaskOutcome::Panicked),
        _ => None,
    }
}

pub(super) fn outcome_from_kind(kind: EventKind) -> Option<TaskOutcome> {
    match kind {
        EventKind::TaskCompleted | EventKind::BlockingTaskCompleted => Some(TaskOutcome::Completed),
        EventKind::TaskCanceled | EventKind::BlockingTaskCanceled => Some(TaskOutcome::Cancelled),
        EventKind::TaskPanicked | EventKind::BlockingTaskPanicked => Some(TaskOutcome::Panicked),
        _ => None,
    }
}

pub(super) fn state_from_outcome(outcome: TaskOutcome) -> TaskState {
    // #[gamma::skip(collection.reverse_array, reason = "Each distinct outcome matches one tuple, so tuple order cannot change the result.")]
    [
        (TaskOutcome::Completed, TaskState::Completed),
        (TaskOutcome::Cancelled, TaskState::Cancelled),
        (TaskOutcome::Panicked, TaskState::Panicked),
    ]
    .into_iter()
    .find_map(|(candidate, state)| (outcome == candidate).then_some(state))
    .unwrap_or(TaskState::Unknown)
}

pub(super) fn worker_kind(kind: EventKind, duration_nanos: u64) -> Option<WorkerKind> {
    match kind {
        EventKind::TaskPollStarted | EventKind::TaskPollFinished | EventKind::WorkerCycleStarted | EventKind::WorkerCycleFinished => {
            Some(WorkerKind::Asynchronous)
        }
        EventKind::BlockingTaskStarted | EventKind::BlockingTaskCompleted | EventKind::BlockingTaskPanicked => Some(WorkerKind::Blocking),
        EventKind::BlockingTaskCanceled if duration_nanos != 0 => Some(WorkerKind::Blocking),
        _ => None,
    }
}

pub(super) fn is_worker_lifecycle(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::WorkerStarted | EventKind::WorkerStopped | EventKind::WorkerParked | EventKind::WorkerUnparked
    )
}

pub(super) fn task_id(kind: EventKind, subject: u64, related: u64) -> Option<TaskId> {
    let raw = match kind {
        EventKind::TaskSpawned
        | EventKind::TaskPollStarted
        | EventKind::TaskPollFinished
        | EventKind::TaskCompleted
        | EventKind::TaskCanceled
        | EventKind::TaskPanicked
        | EventKind::BlockingTaskSpawned
        | EventKind::BlockingTaskStarted
        | EventKind::BlockingTaskCompleted
        | EventKind::BlockingTaskCanceled
        | EventKind::BlockingTaskPanicked
        | EventKind::InstanceRelocated
        | EventKind::TaskReady => subject,
        EventKind::TransferStarted | EventKind::TransferFinished => related,
        _ => return None,
    };
    TaskId::from_raw(raw)
}

pub(super) fn count(value: usize) -> u64 {
    // #[gamma::skip(expr.decrement, reason = "usize always fits in u64 on supported Rust targets, so the fallback is unreachable.")]
    u64::try_from(value).unwrap_or(u64::MAX)
}
