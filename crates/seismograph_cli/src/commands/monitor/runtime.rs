// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Terminal presentation data derived from the pure runtime model.

use super::runtime_timeline::{ExecutionMetrics, TimeWindow};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct TaskOutcomeSummary {
    pub(super) tasks: u64,
    pub(super) active: u64,
    pub(super) completed: u64,
    pub(super) canceled: u64,
    pub(super) panicked: u64,
    pub(super) workers: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct DurationSummary {
    pub(super) samples: u64,
    pub(super) total_nanos: u64,
    pub(super) max_nanos: Option<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct AsynchronousTaskGroupSummary {
    pub(super) type_descriptor_id: Option<u64>,
    pub(super) spawned_at: Option<String>,
    pub(super) body_size_bytes: Option<u64>,
    pub(super) outcomes: TaskOutcomeSummary,
    pub(super) polls: u64,
    pub(super) ready_time: DurationSummary,
    pub(super) poll_time: DurationSummary,
    pub(super) ready_samples: Vec<u64>,
    pub(super) poll_samples: Vec<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct BlockingTaskGroupSummary {
    pub(super) type_descriptor_id: Option<u64>,
    pub(super) spawned_at: Option<String>,
    pub(super) body_size_bytes: Option<u64>,
    pub(super) outcomes: TaskOutcomeSummary,
    pub(super) executions: u64,
    pub(super) queue_time: DurationSummary,
    pub(super) execution_time: DurationSummary,
    pub(super) queue_samples: Vec<u64>,
    pub(super) execution_samples: Vec<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct BlockingWorkerSummary {
    pub(super) executions: u64,
    pub(super) succeeded: u64,
    pub(super) canceled: u64,
    pub(super) panicked: u64,
    pub(super) queue_time: DurationSummary,
    pub(super) execution_time: DurationSummary,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RuntimeWorkerSummary {
    pub(super) runtime_id: u64,
    pub(super) runtime_name: String,
    pub(super) worker_id: Option<u64>,
    pub(super) role: String,
    pub(super) state: String,
    pub(super) thread_id: Option<u64>,
    pub(super) thread_name: String,
    pub(super) current_task: Option<u64>,
    pub(super) park_events: u64,
    pub(super) unpark_events: u64,
    pub(super) observed_tasks: usize,
    pub(super) task_types: usize,
    pub(super) metrics: ExecutionMetrics,
    pub(super) blocking: BlockingWorkerSummary,
    pub(super) scheduling_time: DurationSummary,
    pub(super) scheduling_samples: Vec<u64>,
    pub(super) ready_time: DurationSummary,
    pub(super) window: Option<TimeWindow>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RuntimeTaskSummary {
    pub(super) task_id: u64,
    pub(super) runtime_id: u64,
    pub(super) parent_id: Option<u64>,
    pub(super) origin_worker_id: Option<u64>,
    pub(super) type_descriptor_id: Option<u64>,
    pub(super) future_size_bytes: Option<u64>,
    pub(super) operations: u64,
    pub(super) state: String,
    pub(super) worker_ids: Vec<u64>,
    pub(super) kind: RuntimeTaskKind,
    pub(super) blocking: BlockingTaskSummary,
    pub(super) spawned_at: Option<String>,
    pub(super) spawn_stack: Vec<String>,
    pub(super) metrics: ExecutionMetrics,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum RuntimeTaskKind {
    Asynchronous,
    Blocking,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct BlockingTaskSummary {
    pub(super) started: bool,
    pub(super) queue_duration_nanos: Option<u64>,
    pub(super) execution_duration_nanos: Option<u64>,
}
