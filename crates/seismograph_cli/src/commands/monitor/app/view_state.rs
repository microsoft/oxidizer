// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Per-tab monitor view state, focus/sort enums, and capture step metadata.

use super::super::data::{AllocationSort, AllocationStackFilter, CapturedSnapshot, PrimitiveSort};
use super::super::{mimalloc_ui, native_ui};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in super::super) enum CaptureMode {
    #[default]
    Continue,
    Stop,
}

impl CaptureMode {
    pub(in super::super) const fn label(self) -> &'static str {
        match self {
            Self::Continue => "Record and continue",
            Self::Stop => "Record and stop",
        }
    }

    pub(super) const fn next(self) -> Self {
        match self {
            Self::Continue => Self::Stop,
            Self::Stop => Self::Continue,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum CaptureStep {
    Capture,
    Decode,
    Save,
}

impl CaptureStep {
    pub(in super::super) const ALL: [Self; 3] = [Self::Capture, Self::Decode, Self::Save];

    pub(in super::super) const fn index(self) -> usize {
        match self {
            Self::Capture => 0,
            Self::Decode => 1,
            Self::Save => 2,
        }
    }

    pub(in super::super) const fn label(self) -> &'static str {
        match self {
            Self::Capture => "Capture process snapshot",
            Self::Decode => "Decode telemetry",
            Self::Save => "Save snapshot file",
        }
    }

    pub(in super::super) fn progress(self) -> f64 {
        match self {
            Self::Capture => 1.0 / 6.0,
            Self::Decode => 1.0 / 2.0,
            Self::Save => 5.0 / 6.0,
        }
    }
}

pub(super) fn advance_selection(selected: usize, item_count: usize) -> usize {
    selected.saturating_add(1).min(item_count.saturating_sub(1))
}

pub(in super::super) fn cycle<T: Copy + Eq>(current: T, values: &[T], forward: bool) -> T {
    let index = values
        .iter()
        .position(|value| *value == current)
        .expect("the active sort column belongs to its table");
    let offset = if forward { 1 } else { values.len().saturating_sub(1) };
    values[(index + offset) % values.len()]
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct AllocationViewState {
    pub(in super::super) events: bool,
    pub(in super::super) sort: AllocationSort,
    pub(in super::super) descending: bool,
    pub(in super::super) selected: usize,
    pub(in super::super) stack_scroll: usize,
    pub(in super::super) stack_filter: AllocationStackFilter,
}

impl AllocationViewState {
    pub(super) const fn new() -> Self {
        Self {
            events: false,
            sort: AllocationSort::Allocations,
            descending: true,
            selected: 0,
            stack_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    pub(in super::super) fn reset_position(&mut self) {
        self.selected = 0;
        self.stack_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct PrimitiveViewState {
    pub(in super::super) focus: PrimitiveFocus,
    pub(in super::super) primitive_selected: usize,
    pub(in super::super) type_sort: PrimitiveTypeSort,
    pub(in super::super) type_descending: bool,
    pub(in super::super) operation_selected: usize,
    pub(in super::super) hotspot_selected: usize,
    pub(in super::super) hotspot_sort: PrimitiveHotspotSort,
    pub(in super::super) hotspot_descending: bool,
    pub(in super::super) stack_scroll: usize,
    pub(in super::super) sort: PrimitiveSort,
    pub(in super::super) descending: bool,
    pub(in super::super) stack_filter: AllocationStackFilter,
}

impl PrimitiveViewState {
    pub(super) const fn new() -> Self {
        Self {
            focus: PrimitiveFocus::Types,
            primitive_selected: 0,
            type_sort: PrimitiveTypeSort::Contentions,
            type_descending: true,
            operation_selected: 0,
            hotspot_selected: 0,
            hotspot_sort: PrimitiveHotspotSort::Events,
            hotspot_descending: true,
            stack_scroll: 0,
            sort: PrimitiveSort::Events,
            descending: true,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    pub(super) fn reset(&mut self) {
        self.focus = PrimitiveFocus::Types;
        self.primitive_selected = 0;
        self.reset_operations();
    }

    pub(in super::super) fn reset_operations(&mut self) {
        self.operation_selected = 0;
        self.reset_hotspots();
    }

    pub(super) fn reset_hotspots(&mut self) {
        self.hotspot_selected = 0;
        self.stack_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum PrimitiveFocus {
    Types,
    Operations,
    Hotspots,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum PrimitiveTypeSort {
    Type,
    Events,
    Objects,
    Contentions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum PrimitiveHotspotSort {
    Events,
    Location,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum AllocatorBackend {
    Snmalloc,
    Mimalloc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct HeapViewState {
    pub(in super::super) backend: AllocatorBackend,
    pub(in super::super) native: native_ui::Navigation,
    pub(in super::super) mimalloc: mimalloc_ui::Navigation,
}

impl HeapViewState {
    pub(super) const fn new() -> Self {
        Self {
            backend: AllocatorBackend::Snmalloc,
            native: native_ui::Navigation {
                root: 0,
                selected_owner: None,
                subsystem: 0,
                class: 0,
                memory: 0,
                scroll: 0,
                depth: native_ui::Depth::Root,
            },
            mimalloc: mimalloc_ui::Navigation {
                root: 0,
                selected_owner: None,
                class: 0,
                scroll: 0,
                depth: mimalloc_ui::Depth::Root,
            },
        }
    }

    pub(super) fn reset(&mut self) {
        self.native = native_ui::Navigation::default();
        self.mimalloc = mimalloc_ui::Navigation::default();
    }

    pub(in super::super) fn backend(self, snapshot: Option<&CapturedSnapshot>) -> AllocatorBackend {
        match snapshot {
            Some(snapshot) if snapshot.native_heaps().is_none() && snapshot.mimalloc_heaps().is_some() => AllocatorBackend::Mimalloc,
            Some(snapshot) if snapshot.mimalloc_heaps().is_none() => AllocatorBackend::Snmalloc,
            _ => self.backend,
        }
    }

    pub(super) fn refresh_native(&mut self, snapshot: &CapturedSnapshot) {
        self.native.reconcile(snapshot.native_heaps());
        if let Some(state) = snapshot.mimalloc_heaps() {
            self.mimalloc.reconcile(state);
        } else {
            // Both expressions dispatch to the same concrete Default implementation.
            // #[gamma::skip(assign_value.default)]
            self.mimalloc = mimalloc_ui::Navigation::default();
        }
        self.backend = self.backend(Some(snapshot));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each sort direction belongs to an independently focusable thread table"
)]
pub(in super::super) struct ThreadViewState {
    pub(in super::super) focus: ThreadFocus,
    pub(in super::super) thread_selected: usize,
    pub(in super::super) thread_sort: ThreadListSort,
    pub(in super::super) thread_descending: bool,
    pub(in super::super) operation_selected: usize,
    pub(in super::super) operation_sort: ThreadOperationSort,
    pub(in super::super) operation_descending: bool,
    pub(in super::super) participant_selected: usize,
    pub(in super::super) participant_sort: ThreadParticipantSort,
    pub(in super::super) participant_descending: bool,
    pub(in super::super) object_selected: usize,
    pub(in super::super) object_sort: ThreadObjectSort,
    pub(in super::super) object_descending: bool,
    pub(in super::super) stack_scroll: usize,
    pub(in super::super) stack_filter: AllocationStackFilter,
}

impl ThreadViewState {
    pub(super) const fn new() -> Self {
        Self {
            focus: ThreadFocus::Threads,
            thread_selected: 0,
            thread_sort: ThreadListSort::Retained,
            thread_descending: true,
            operation_selected: 0,
            operation_sort: ThreadOperationSort::Operation,
            operation_descending: false,
            participant_selected: 0,
            participant_sort: ThreadParticipantSort::Name,
            participant_descending: false,
            object_selected: 0,
            object_sort: ThreadObjectSort::Total,
            object_descending: true,
            stack_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    pub(super) fn reset(&mut self) {
        self.focus = ThreadFocus::Threads;
        self.thread_selected = 0;
        self.reset_operation();
    }

    pub(in super::super) fn reset_operation(&mut self) {
        self.operation_selected = 0;
        self.reset_participant();
    }

    pub(in super::super) fn reset_participant(&mut self) {
        self.participant_selected = 0;
        self.reset_object();
    }

    pub(in super::super) fn reset_object(&mut self) {
        self.object_selected = 0;
        self.stack_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum ThreadFocus {
    Threads,
    Operations,
    Participants,
    Objects,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum ThreadListSort {
    Id,
    Name,
    Retained,
    Overwritten,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum ThreadOperationSort {
    Operation,
    Events,
    Objects,
    Threads,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum ThreadParticipantSort {
    Id,
    Name,
    Objects,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum ThreadObjectSort {
    Object,
    Own,
    Related,
    Total,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "explicit selections and independent table sort directions preserve runtime navigation state"
)]
pub(in super::super) struct RuntimeViewState {
    pub(in super::super) runtime_selected: usize,
    pub(in super::super) focus: RuntimeWorkersFocus,
    pub(in super::super) section: RuntimeSectionFocus,
    pub(in super::super) asynchronous_selected: usize,
    pub(in super::super) asynchronous_worker_sort: RuntimeWorkerSort,
    pub(in super::super) asynchronous_worker_descending: bool,
    pub(in super::super) blocking_selected: usize,
    pub(in super::super) blocking_worker_sort: RuntimeWorkerSort,
    pub(in super::super) blocking_worker_descending: bool,
    pub(in super::super) asynchronous_task_selected: usize,
    pub(in super::super) blocking_task_selected: usize,
    pub(in super::super) group_selected_explicitly: bool,
    pub(in super::super) task_selected: usize,
    pub(in super::super) task_selected_explicitly: bool,
    pub(in super::super) busy_period_selected: usize,
    pub(in super::super) busy_period_sort: BusyPeriodSort,
    pub(in super::super) busy_period_descending: bool,
    pub(in super::super) cycle_selected: usize,
    pub(in super::super) selected_poll: Option<(u64, u64, usize)>,
    pub(in super::super) poll_sort: TaskPollSort,
    pub(in super::super) poll_descending: bool,
    pub(in super::super) activity_scroll: usize,
    pub(in super::super) group_histogram: GroupHistogram,
    pub(in super::super) task_type_sort: RuntimeTaskTypeSort,
    pub(in super::super) task_type_sort_descending: bool,
    pub(in super::super) task_sort: RuntimeTaskRowSort,
    pub(in super::super) task_sort_descending: bool,
    pub(in super::super) detail_mode: RuntimeDetailMode,
    pub(in super::super) events: TaskEventsViewState,
}

impl RuntimeViewState {
    pub(in super::super) const fn new() -> Self {
        Self {
            runtime_selected: 0,
            focus: RuntimeWorkersFocus::Asynchronous,
            section: RuntimeSectionFocus::Workers,
            asynchronous_selected: 0,
            asynchronous_worker_sort: RuntimeWorkerSort::ThreadId,
            asynchronous_worker_descending: false,
            blocking_selected: 0,
            blocking_worker_sort: RuntimeWorkerSort::ThreadId,
            blocking_worker_descending: false,
            asynchronous_task_selected: 0,
            blocking_task_selected: 0,
            group_selected_explicitly: false,
            task_selected: 0,
            task_selected_explicitly: false,
            busy_period_selected: 0,
            busy_period_sort: BusyPeriodSort::Order,
            busy_period_descending: false,
            cycle_selected: 0,
            selected_poll: None,
            poll_sort: TaskPollSort::Order,
            poll_descending: false,
            activity_scroll: 0,
            group_histogram: GroupHistogram::Primary,
            task_type_sort: RuntimeTaskTypeSort::PollsOrRuns,
            task_type_sort_descending: true,
            task_sort: RuntimeTaskRowSort::Task,
            task_sort_descending: false,
            detail_mode: RuntimeDetailMode::Group,
            events: TaskEventsViewState::new(),
        }
    }

    pub(super) fn reset(&mut self) {
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "Resetting selections still runs and returns unit.")]
        Self::reset_runtime_selections(self);
        self.runtime_selected = 0;
        self.focus = RuntimeWorkersFocus::Asynchronous;
        self.detail_mode = RuntimeDetailMode::Group;
    }

    pub(super) fn reset_runtime_selections(&mut self) {
        self.section = RuntimeSectionFocus::Workers;
        self.asynchronous_selected = 0;
        self.blocking_selected = 0;
        self.activity_scroll = 0;
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "Clearing the task selection still runs and returns unit.")]
        Self::clear_runtime_task_selection(self);
    }

    pub(in super::super) fn reset_runtime_group_selection(&mut self) {
        self.detail_mode = RuntimeDetailMode::Group;
        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "Clearing the task selection still runs and returns unit.")]
        Self::clear_runtime_task_selection(self);
    }

    fn clear_runtime_task_selection(&mut self) {
        self.asynchronous_task_selected = 0;
        self.blocking_task_selected = 0;
        self.group_selected_explicitly = false;
        self.task_selected = 0;
        self.task_selected_explicitly = false;
        self.busy_period_selected = 0;
        self.cycle_selected = 0;
        self.selected_poll = None;
        self.events.reset();
    }

    pub(in super::super) fn select_runtime_task(&mut self) {
        self.task_selected_explicitly = true;
        self.selected_poll = None;
        self.detail_mode = RuntimeDetailMode::Task;
    }

    pub(in super::super) fn selected_poll(self, runtime_id: u64, task_id: u64) -> Option<usize> {
        self.selected_poll
            .filter(|(selected_runtime, selected_task, _)| *selected_runtime == runtime_id && *selected_task == task_id)
            .map(|(_, _, selected)| selected)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum RuntimeWorkersFocus {
    Asynchronous,
    Blocking,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum RuntimeWorkerSort {
    ThreadId,
    State,
    Tasks,
    Polls,
    Parks,
    Unparks,
    MedianPoll,
    MaxPoll,
    AveragePollDelay,
    MaximumPollDelay,
    Runs,
    Succeeded,
    Canceled,
    Panicked,
    AverageQueue,
    MaximumQueue,
    AverageExecution,
    MaximumExecution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum RuntimeSectionFocus {
    Workers,
    TaskTypes,
    GroupTasks,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum RuntimeDetailMode {
    Worker,
    WorkerCycles,
    Group,
    Task,
    Polls,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum BusyPeriodSort {
    Order,
    Duration,
    Cycles,
    AverageCycle,
    NewTasks,
    WokenTasks,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum GroupHistogram {
    Primary,
    Secondary,
}

impl GroupHistogram {
    pub(super) const fn toggle(self) -> Self {
        match self {
            Self::Primary => Self::Secondary,
            Self::Secondary => Self::Primary,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum RuntimeTaskTypeSort {
    Location,
    BodySize,
    Total,
    Live,
    PollsOrRuns,
    AverageReadyOrQueue,
    MaximumReadyOrQueue,
    AverageDuration,
    MaximumDuration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum RuntimeTaskRowSort {
    Task,
    State,
    Operations,
    Polls,
    MaximumPoll,
    Queue,
    Execution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum TaskPollSort {
    Order,
    Duration,
    PollDelay,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct TaskEventsViewState {
    pub(in super::super) event_selected: usize,
    pub(in super::super) stack_scroll: usize,
    pub(in super::super) stack_horizontal_scroll: u16,
    pub(in super::super) stack_filter: AllocationStackFilter,
}

impl TaskEventsViewState {
    pub(super) const fn new() -> Self {
        Self {
            event_selected: 0,
            stack_scroll: 0,
            stack_horizontal_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    pub(in super::super) fn reset(&mut self) {
        self.event_selected = 0;
        self.stack_scroll = 0;
        self.stack_horizontal_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct IoViewState {
    pub(in super::super) focus: IoFocus,
    pub(in super::super) resource_selected: usize,
    pub(in super::super) operation_selected: usize,
    pub(in super::super) resource_sort: IoResourceSort,
    pub(in super::super) resource_descending: bool,
    pub(in super::super) operation_sort: IoOperationSort,
    pub(in super::super) operation_descending: bool,
}

impl IoViewState {
    pub(super) const fn new() -> Self {
        Self {
            focus: IoFocus::Resources,
            resource_selected: 0,
            operation_selected: 0,
            resource_sort: IoResourceSort::Completed,
            resource_descending: true,
            operation_sort: IoOperationSort::Duration,
            operation_descending: true,
        }
    }

    pub(super) fn reset(&mut self) {
        self.focus = IoFocus::Resources;
        self.resource_selected = 0;
        self.operation_selected = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum IoFocus {
    Resources,
    Operations,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum IoResourceSort {
    Resource,
    Kind,
    Reads,
    Writes,
    Requested,
    Completed,
    Errors,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum IoOperationSort {
    Operation,
    Type,
    Outcome,
    Thread,
    Requested,
    Completed,
    Duration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct CacheViewState {
    pub(in super::super) focus: CacheFocus,
    pub(in super::super) tier_selected: usize,
    pub(in super::super) operation_selected: usize,
    pub(in super::super) tier_sort: CacheTierSort,
    pub(in super::super) tier_descending: bool,
    pub(in super::super) operation_sort: CacheOperationSort,
    pub(in super::super) operation_descending: bool,
}

impl CacheViewState {
    pub(super) const fn new() -> Self {
        Self {
            focus: CacheFocus::Tiers,
            tier_selected: 0,
            operation_selected: 0,
            tier_sort: CacheTierSort::Events,
            tier_descending: true,
            operation_sort: CacheOperationSort::Events,
            operation_descending: true,
        }
    }

    pub(super) fn reset(&mut self) {
        self.focus = CacheFocus::Tiers;
        self.tier_selected = 0;
        self.operation_selected = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum CacheFocus {
    Tiers,
    Operations,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum CacheTierSort {
    Identity,
    Role,
    Events,
    Hits,
    Misses,
    Errors,
    HitRate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum CacheOperationSort {
    Outcome,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct HotspotViewState {
    pub(in super::super) selected: usize,
    pub(in super::super) sort: HotspotSort,
    pub(in super::super) descending: bool,
}

impl HotspotViewState {
    pub(super) const fn new() -> Self {
        Self {
            selected: 0,
            sort: HotspotSort::Severity,
            descending: true,
        }
    }

    pub(super) fn reset(&mut self) {
        self.selected = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum HotspotSort {
    Severity,
    Category,
    Finding,
    Location,
}

impl HotspotSort {
    pub(super) const fn next(self) -> Self {
        match self {
            Self::Severity => Self::Category,
            Self::Category => Self::Finding,
            Self::Finding => Self::Location,
            Self::Location => Self::Severity,
        }
    }

    pub(super) const fn previous(self) -> Self {
        match self {
            Self::Severity => Self::Location,
            Self::Category => Self::Severity,
            Self::Finding => Self::Category,
            Self::Location => Self::Finding,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) enum MonitorTab {
    Info,
    Heaps,
    Allocations,
    Primitives,
    Threads,
    Runtime,
    RuntimeTask,
    Io,
    Cache,
    Hotspots,
}

impl MonitorTab {
    pub(in super::super) const fn index(self) -> usize {
        match self {
            Self::Info => 0,
            Self::Hotspots => 1,
            Self::Heaps => 2,
            Self::Allocations => 3,
            Self::Primitives => 4,
            Self::Threads => 5,
            Self::Runtime => 6,
            Self::RuntimeTask => 7,
            Self::Io => 8,
            Self::Cache => 9,
        }
    }

    pub(super) const fn next(self) -> Self {
        match self {
            Self::Info => Self::Hotspots,
            Self::Hotspots => Self::Heaps,
            Self::Heaps => Self::Allocations,
            Self::Allocations => Self::Primitives,
            Self::Primitives => Self::Threads,
            Self::Threads => Self::Runtime,
            Self::Runtime => Self::RuntimeTask,
            Self::RuntimeTask => Self::Io,
            Self::Io => Self::Cache,
            Self::Cache => Self::Info,
        }
    }

    pub(super) const fn previous(self) -> Self {
        match self {
            Self::Info => Self::Cache,
            Self::Hotspots => Self::Info,
            Self::Heaps => Self::Hotspots,
            Self::Allocations => Self::Heaps,
            Self::Primitives => Self::Allocations,
            Self::Threads => Self::Primitives,
            Self::Runtime => Self::Threads,
            Self::RuntimeTask => Self::Runtime,
            Self::Io => Self::RuntimeTask,
            Self::Cache => Self::Io,
        }
    }
}
