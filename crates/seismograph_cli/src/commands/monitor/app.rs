// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers};
use performables::sync::channel::{Receiver, Sender, unbounded};
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecorderStatistics, RecordingConfiguration, SnapshotOptions};
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor};

use super::client::{
    Discovery, capture_snapshot, capture_snapshot_and_stop, clear_event_buffers, discover, handshake, recorder_activity, save_snapshot,
    set_recording,
};
use super::data::{AllocationSort, AllocationStackFilter, CapturedSnapshot, MemoryTier, MemoryTierData, PrimitiveSort};
use super::live_activity::{LiveActivity, RecorderUpdate};

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const MAX_ACTIVITY_SAMPLES: usize = 120;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum CaptureMode {
    #[default]
    Continue,
    Stop,
}

impl CaptureMode {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Continue => "Record and continue",
            Self::Stop => "Record and stop",
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Continue => Self::Stop,
            Self::Stop => Self::Continue,
        }
    }
}

#[cfg(test)]
fn connected_snapshot_ptr(screen: &Screen) -> Option<*const CapturedSnapshot> {
    match screen {
        Screen::Connected {
            snapshot: Some(snapshot), ..
        } => Some(std::ptr::from_ref(snapshot.as_ref())),
        Screen::Browse | Screen::Offline { .. } | Screen::Connected { snapshot: None, .. } => None,
    }
}

pub(super) const EVENT_BUFFER_CAPACITIES: [u32; 15] = [
    64, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576,
];
pub(super) const EVENT_SAMPLING_RATES: [u32; 19] = [
    1, 2, 4, 8, 16, 20, 32, 64, 100, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536,
];

pub(super) struct Instance {
    pub(super) descriptor: MonitorDescriptor,
    pub(super) recording: RecordingConfiguration,
    pub(super) server_version: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ActivitySample {
    pub(super) captured_at: Instant,
    pub(super) events_per_second: u64,
    pub(super) total_events: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RecordingConfigurationPopup {
    pub(super) draft: RecordingConfiguration,
    pub(super) selected: usize,
    modes: [RecordingMode; 6],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecordingMode {
    Off,
    On,
    Custom,
}

impl RecordingMode {
    const ALL: [Self; 3] = [Self::Off, Self::On, Self::Custom];

    const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Custom => "custom",
        }
    }

    fn adjusted(self, direction: isize) -> Self {
        let index = Self::ALL.iter().position(|mode| *mode == self).unwrap_or(0);
        Self::ALL[index.saturating_add_signed(direction).min(Self::ALL.len() - 1)]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecorderKind {
    Allocations,
    General,
    ArcDereferences,
    RuntimeTasks,
    Io,
    Cache,
}

impl RecorderKind {
    const ALL: [Self; 6] = [
        Self::Allocations,
        Self::General,
        Self::ArcDereferences,
        Self::RuntimeTasks,
        Self::Io,
        Self::Cache,
    ];

    const fn index(self) -> usize {
        match self {
            Self::Allocations => 0,
            Self::General => 1,
            Self::ArcDereferences => 2,
            Self::RuntimeTasks => 3,
            Self::Io => 4,
            Self::Cache => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecordingConfigurationField {
    AllocationRecording,
    AllocationBacktraces,
    AllocationSampling,
    GeneralRecording,
    GeneralBacktraces,
    GeneralSampling,
    ArcDereferenceRecording,
    ArcDereferenceBacktraces,
    ArcDereferenceSampling,
    RuntimeTaskRecording,
    RuntimeTaskBacktraces,
    IoRecording,
    IoBacktraces,
    IoSampling,
    CacheRecording,
    CacheBacktraces,
    CacheSampling,
    EventBufferCapacity,
}

impl RecordingConfigurationField {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::AllocationRecording => "Allocations",
            Self::GeneralRecording => "Events",
            Self::ArcDereferenceRecording => "Arc",
            Self::RuntimeTaskRecording => "Runtime tasks",
            Self::IoRecording => "I/O",
            Self::CacheRecording => "Cache",
            Self::AllocationBacktraces
            | Self::GeneralBacktraces
            | Self::ArcDereferenceBacktraces
            | Self::RuntimeTaskBacktraces
            | Self::IoBacktraces
            | Self::CacheBacktraces => "  Backtraces",
            Self::AllocationSampling | Self::GeneralSampling | Self::ArcDereferenceSampling | Self::IoSampling | Self::CacheSampling => {
                "  Sampling"
            }
            Self::EventBufferCapacity => "Event buffer capacity",
        }
    }

    const fn recorder(self) -> Option<RecorderKind> {
        match self {
            Self::AllocationRecording | Self::AllocationBacktraces | Self::AllocationSampling => Some(RecorderKind::Allocations),
            Self::GeneralRecording | Self::GeneralBacktraces | Self::GeneralSampling => Some(RecorderKind::General),
            Self::ArcDereferenceRecording | Self::ArcDereferenceBacktraces | Self::ArcDereferenceSampling => {
                Some(RecorderKind::ArcDereferences)
            }
            Self::RuntimeTaskRecording | Self::RuntimeTaskBacktraces => Some(RecorderKind::RuntimeTasks),
            Self::IoRecording | Self::IoBacktraces | Self::IoSampling => Some(RecorderKind::Io),
            Self::CacheRecording | Self::CacheBacktraces | Self::CacheSampling => Some(RecorderKind::Cache),
            Self::EventBufferCapacity => None,
        }
    }

    pub(super) fn value(self, popup: RecordingConfigurationPopup) -> String {
        let configuration = popup.draft;
        match self {
            Self::AllocationBacktraces => toggle_label(configuration.allocations.capture_backtraces),
            Self::AllocationSampling => sampling_label(configuration.allocations.sampling_one_in),
            Self::GeneralBacktraces => toggle_label(configuration.general_events.capture_backtraces),
            Self::GeneralSampling => sampling_label(configuration.general_events.sampling_one_in),
            Self::ArcDereferenceBacktraces => toggle_label(configuration.arc_dereferences.capture_backtraces),
            Self::ArcDereferenceSampling => sampling_label(configuration.arc_dereferences.sampling_one_in),
            Self::RuntimeTaskBacktraces => toggle_label(configuration.runtime_tasks.capture_backtraces),
            Self::IoBacktraces => toggle_label(configuration.io.capture_backtraces),
            Self::IoSampling => sampling_label(configuration.io.sampling_one_in),
            Self::CacheBacktraces => toggle_label(configuration.cache.capture_backtraces),
            Self::CacheSampling => sampling_label(configuration.cache.sampling_one_in),
            Self::EventBufferCapacity => format!("{} events / thread", configuration.event_capacity_per_thread),
            Self::AllocationRecording
            | Self::GeneralRecording
            | Self::ArcDereferenceRecording
            | Self::RuntimeTaskRecording
            | Self::IoRecording
            | Self::CacheRecording => popup
                .mode(self.recorder().expect("recording mode fields always identify a recorder"))
                .label()
                .to_owned(),
        }
    }

    fn adjust(self, popup: &mut RecordingConfigurationPopup, direction: isize) {
        let configuration = &mut popup.draft;
        match self {
            Self::AllocationBacktraces => {
                configuration.allocations.capture_backtraces = !configuration.allocations.capture_backtraces;
            }
            Self::AllocationSampling => {
                configuration.allocations.sampling_one_in =
                    adjusted_value(configuration.allocations.sampling_one_in, &EVENT_SAMPLING_RATES, direction);
            }
            Self::GeneralBacktraces => {
                configuration.general_events.capture_backtraces = !configuration.general_events.capture_backtraces;
            }
            Self::GeneralSampling => {
                configuration.general_events.sampling_one_in =
                    adjusted_value(configuration.general_events.sampling_one_in, &EVENT_SAMPLING_RATES, direction);
            }
            Self::ArcDereferenceBacktraces => {
                configuration.arc_dereferences.capture_backtraces = !configuration.arc_dereferences.capture_backtraces;
            }
            Self::ArcDereferenceSampling => {
                configuration.arc_dereferences.sampling_one_in =
                    adjusted_value(configuration.arc_dereferences.sampling_one_in, &EVENT_SAMPLING_RATES, direction);
            }
            Self::RuntimeTaskBacktraces => {
                configuration.runtime_tasks.capture_backtraces = !configuration.runtime_tasks.capture_backtraces;
            }
            Self::IoBacktraces => {
                configuration.io.capture_backtraces = !configuration.io.capture_backtraces;
            }
            Self::IoSampling => {
                configuration.io.sampling_one_in = adjusted_value(configuration.io.sampling_one_in, &EVENT_SAMPLING_RATES, direction);
            }
            Self::CacheBacktraces => {
                configuration.cache.capture_backtraces = !configuration.cache.capture_backtraces;
            }
            Self::CacheSampling => {
                configuration.cache.sampling_one_in = adjusted_value(configuration.cache.sampling_one_in, &EVENT_SAMPLING_RATES, direction);
            }
            Self::EventBufferCapacity => {
                configuration.event_capacity_per_thread =
                    adjusted_value(configuration.event_capacity_per_thread, &EVENT_BUFFER_CAPACITIES, direction);
            }
            Self::AllocationRecording
            | Self::GeneralRecording
            | Self::ArcDereferenceRecording
            | Self::RuntimeTaskRecording
            | Self::IoRecording
            | Self::CacheRecording => {
                let recorder = self.recorder().expect("recording mode fields always identify a recorder");
                popup.modes[recorder.index()] = popup.mode(recorder).adjusted(direction);
            }
        }
    }
}

impl RecordingConfigurationPopup {
    pub(super) fn new(draft: RecordingConfiguration) -> Self {
        let modes = RecorderKind::ALL.map(|recorder| recording_mode(recorder_policy(draft, recorder)));
        Self { draft, selected: 0, modes }
    }

    pub(super) fn field(self) -> RecordingConfigurationField {
        self.fields()[self.selected]
    }

    pub(super) fn fields(self) -> Vec<RecordingConfigurationField> {
        let mut fields = Vec::with_capacity(19);
        for (recorder, mode, group) in [
            (
                RecorderKind::Allocations,
                self.mode(RecorderKind::Allocations),
                [
                    RecordingConfigurationField::AllocationRecording,
                    RecordingConfigurationField::AllocationBacktraces,
                    RecordingConfigurationField::AllocationSampling,
                ]
                .as_slice(),
            ),
            (
                RecorderKind::General,
                self.mode(RecorderKind::General),
                [
                    RecordingConfigurationField::GeneralRecording,
                    RecordingConfigurationField::GeneralBacktraces,
                    RecordingConfigurationField::GeneralSampling,
                ]
                .as_slice(),
            ),
            (
                RecorderKind::ArcDereferences,
                self.mode(RecorderKind::ArcDereferences),
                [
                    RecordingConfigurationField::ArcDereferenceRecording,
                    RecordingConfigurationField::ArcDereferenceBacktraces,
                    RecordingConfigurationField::ArcDereferenceSampling,
                ]
                .as_slice(),
            ),
            (
                RecorderKind::RuntimeTasks,
                self.mode(RecorderKind::RuntimeTasks),
                [
                    RecordingConfigurationField::RuntimeTaskRecording,
                    RecordingConfigurationField::RuntimeTaskBacktraces,
                    RecordingConfigurationField::RuntimeTaskBacktraces,
                ]
                .as_slice(),
            ),
            (
                RecorderKind::Io,
                self.mode(RecorderKind::Io),
                [
                    RecordingConfigurationField::IoRecording,
                    RecordingConfigurationField::IoBacktraces,
                    RecordingConfigurationField::IoSampling,
                ]
                .as_slice(),
            ),
            (
                RecorderKind::Cache,
                self.mode(RecorderKind::Cache),
                [
                    RecordingConfigurationField::CacheRecording,
                    RecordingConfigurationField::CacheBacktraces,
                    RecordingConfigurationField::CacheSampling,
                ]
                .as_slice(),
            ),
        ] {
            fields.push(group[0]);
            if mode == RecordingMode::Custom {
                fields.push(group[1]);
                if recorder != RecorderKind::RuntimeTasks {
                    fields.push(group[2]);
                }
            }
        }
        fields.push(RecordingConfigurationField::EventBufferCapacity);
        fields
    }

    fn mode(self, recorder: RecorderKind) -> RecordingMode {
        self.modes[recorder.index()]
    }

    fn configuration(self) -> RecordingConfiguration {
        let mut configuration = self.draft;
        for recorder in RecorderKind::ALL {
            let policy = recorder_policy_mut(&mut configuration, recorder);
            match self.mode(recorder) {
                RecordingMode::Off => policy.enabled = false,
                RecordingMode::On => {
                    policy.enabled = true;
                    policy.capture_backtraces = true;
                    policy.sampling_one_in = 1;
                }
                RecordingMode::Custom => policy.enabled = true,
            }
        }
        configuration
    }
}

fn recorder_policy(configuration: RecordingConfiguration, recorder: RecorderKind) -> seismograph_protocol::message::RecordingPolicy {
    match recorder {
        RecorderKind::Allocations => configuration.allocations,
        RecorderKind::General => configuration.general_events,
        RecorderKind::ArcDereferences => configuration.arc_dereferences,
        RecorderKind::RuntimeTasks => configuration.runtime_tasks,
        RecorderKind::Io => configuration.io,
        RecorderKind::Cache => configuration.cache,
    }
}

fn recorder_policy_mut(
    configuration: &mut RecordingConfiguration,
    recorder: RecorderKind,
) -> &mut seismograph_protocol::message::RecordingPolicy {
    match recorder {
        RecorderKind::Allocations => &mut configuration.allocations,
        RecorderKind::General => &mut configuration.general_events,
        RecorderKind::ArcDereferences => &mut configuration.arc_dereferences,
        RecorderKind::RuntimeTasks => &mut configuration.runtime_tasks,
        RecorderKind::Io => &mut configuration.io,
        RecorderKind::Cache => &mut configuration.cache,
    }
}

const fn recording_mode(policy: seismograph_protocol::message::RecordingPolicy) -> RecordingMode {
    if !policy.enabled {
        RecordingMode::Off
    } else if !policy.capture_backtraces || policy.sampling_one_in != 1 {
        RecordingMode::Custom
    } else {
        RecordingMode::On
    }
}

pub(super) fn recording_policy_label(policy: seismograph_protocol::message::RecordingPolicy) -> &'static str {
    recording_mode(policy).label()
}

fn toggle_label(enabled: bool) -> String {
    if enabled { "on" } else { "off" }.to_owned()
}

fn sampling_label(sampling_one_in: u32) -> String {
    format!("1/{sampling_one_in} ({})", format_sampling_percentage(sampling_one_in))
}

fn adjusted_value(current: u32, values: &[u32], direction: isize) -> u32 {
    let last_index = values.len().saturating_sub(1);
    let index = values.iter().position(|candidate| *candidate >= current).unwrap_or(last_index);
    let adjusted = index.saturating_add_signed(direction).min(last_index);
    values[adjusted]
}

fn advance_selection(selected: usize, item_count: usize) -> usize {
    selected.saturating_add(1).min(item_count.saturating_sub(1))
}

pub(super) fn cycle<T: Copy + Eq>(current: T, values: &[T], forward: bool) -> T {
    let index = values
        .iter()
        .position(|value| *value == current)
        .expect("the active sort column belongs to its table");
    let offset = if forward { 1 } else { values.len().saturating_sub(1) };
    values[(index + offset) % values.len()]
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AllocationViewState {
    pub(super) events: bool,
    pub(super) sort: AllocationSort,
    pub(super) descending: bool,
    pub(super) selected: usize,
    pub(super) stack_scroll: usize,
    pub(super) stack_filter: AllocationStackFilter,
}

impl AllocationViewState {
    const fn new() -> Self {
        Self {
            events: false,
            sort: AllocationSort::Allocations,
            descending: true,
            selected: 0,
            stack_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    pub(super) fn reset_position(&mut self) {
        self.selected = 0;
        self.stack_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PrimitiveViewState {
    pub(super) focus: PrimitiveFocus,
    pub(super) primitive_selected: usize,
    pub(super) type_sort: PrimitiveTypeSort,
    pub(super) type_descending: bool,
    pub(super) operation_selected: usize,
    pub(super) hotspot_selected: usize,
    pub(super) hotspot_sort: PrimitiveHotspotSort,
    pub(super) hotspot_descending: bool,
    pub(super) stack_scroll: usize,
    pub(super) sort: PrimitiveSort,
    pub(super) descending: bool,
    pub(super) stack_filter: AllocationStackFilter,
}

impl PrimitiveViewState {
    const fn new() -> Self {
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

    pub(super) fn reset_operations(&mut self) {
        self.operation_selected = 0;
        self.reset_hotspots();
    }

    fn reset_hotspots(&mut self) {
        self.hotspot_selected = 0;
        self.stack_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrimitiveFocus {
    Types,
    Operations,
    Hotspots,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrimitiveTypeSort {
    Type,
    Events,
    Objects,
    Contentions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrimitiveHotspotSort {
    Events,
    Location,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AllocatorBackend {
    Snmalloc,
    Mimalloc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct HeapViewState {
    pub(super) backend: AllocatorBackend,
    pub(super) native: super::native_ui::Navigation,
    pub(super) mimalloc: super::mimalloc_ui::Navigation,
    pub(super) tier: MemoryTier,
    pub(super) focus: HeapFocus,
    pub(super) bucket_selected: usize,
    pub(super) hotspot_selected: usize,
    pub(super) stack_scroll: usize,
    pub(super) stack_filter: AllocationStackFilter,
}

impl HeapViewState {
    const fn new() -> Self {
        Self {
            backend: AllocatorBackend::Snmalloc,
            native: super::native_ui::Navigation {
                root: 0,
                selected_owner: None,
                subsystem: 0,
                class: 0,
                memory: 0,
                scroll: 0,
                depth: super::native_ui::Depth::Root,
            },
            mimalloc: super::mimalloc_ui::Navigation {
                root: 0,
                selected_owner: None,
                class: 0,
                scroll: 0,
                depth: super::mimalloc_ui::Depth::Root,
            },
            tier: MemoryTier::Small,
            focus: HeapFocus::Buckets,
            bucket_selected: 0,
            hotspot_selected: 0,
            stack_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    fn reset(&mut self) {
        self.native = super::native_ui::Navigation::default();
        self.mimalloc = super::mimalloc_ui::Navigation::default();
        self.focus = HeapFocus::Buckets;
        self.bucket_selected = 0;
        self.reset_hotspot();
    }

    pub(super) fn backend(self, snapshot: Option<&CapturedSnapshot>) -> AllocatorBackend {
        match snapshot {
            Some(snapshot) if snapshot.native_heaps().is_none() && snapshot.mimalloc_heaps().is_some() => AllocatorBackend::Mimalloc,
            Some(snapshot) if snapshot.mimalloc_heaps().is_none() => AllocatorBackend::Snmalloc,
            _ => self.backend,
        }
    }

    fn refresh_native(&mut self, snapshot: &CapturedSnapshot) {
        let mut native = self.native;
        native.reconcile(snapshot.native_heaps());
        let mut mimalloc = self.mimalloc;
        if let Some(state) = snapshot.mimalloc_heaps() {
            mimalloc.reconcile(state);
        } else {
            // Both expressions dispatch to the same concrete Default implementation.
            // #[gamma::skip(assign_value.default)]
            mimalloc = super::mimalloc_ui::Navigation::default();
        }
        self.backend = self.backend(Some(snapshot));
        self.reset();
        self.native = native;
        self.mimalloc = mimalloc;
    }

    fn reset_hotspot(&mut self) {
        self.hotspot_selected = 0;
        self.stack_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HeapFocus {
    Buckets,
    Hotspots,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each sort direction belongs to an independently focusable thread table"
)]
pub(super) struct ThreadViewState {
    pub(super) focus: ThreadFocus,
    pub(super) thread_selected: usize,
    pub(super) thread_sort: ThreadListSort,
    pub(super) thread_descending: bool,
    pub(super) operation_selected: usize,
    pub(super) operation_sort: ThreadOperationSort,
    pub(super) operation_descending: bool,
    pub(super) participant_selected: usize,
    pub(super) participant_sort: ThreadParticipantSort,
    pub(super) participant_descending: bool,
    pub(super) object_selected: usize,
    pub(super) object_sort: ThreadObjectSort,
    pub(super) object_descending: bool,
    pub(super) stack_scroll: usize,
    pub(super) stack_filter: AllocationStackFilter,
}

impl ThreadViewState {
    const fn new() -> Self {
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

    fn reset(&mut self) {
        self.focus = ThreadFocus::Threads;
        self.thread_selected = 0;
        self.reset_operation();
    }

    pub(super) fn reset_operation(&mut self) {
        self.operation_selected = 0;
        self.reset_participant();
    }

    pub(super) fn reset_participant(&mut self) {
        self.participant_selected = 0;
        self.reset_object();
    }

    pub(super) fn reset_object(&mut self) {
        self.object_selected = 0;
        self.stack_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ThreadFocus {
    Threads,
    Operations,
    Participants,
    Objects,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ThreadListSort {
    Id,
    Name,
    Retained,
    Overwritten,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ThreadOperationSort {
    Operation,
    Events,
    Objects,
    Threads,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ThreadParticipantSort {
    Id,
    Name,
    Objects,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ThreadObjectSort {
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
pub(super) struct RuntimeViewState {
    pub(super) runtime_selected: usize,
    pub(super) focus: RuntimeWorkersFocus,
    pub(super) section: RuntimeSectionFocus,
    pub(super) asynchronous_selected: usize,
    pub(super) asynchronous_worker_sort: RuntimeWorkerSort,
    pub(super) asynchronous_worker_descending: bool,
    pub(super) blocking_selected: usize,
    pub(super) blocking_worker_sort: RuntimeWorkerSort,
    pub(super) blocking_worker_descending: bool,
    pub(super) asynchronous_task_selected: usize,
    pub(super) blocking_task_selected: usize,
    pub(super) group_selected_explicitly: bool,
    pub(super) task_selected: usize,
    pub(super) task_selected_explicitly: bool,
    pub(super) selected_poll: Option<(u64, u64, usize)>,
    pub(super) poll_sort: TaskPollSort,
    pub(super) poll_descending: bool,
    pub(super) activity_scroll: usize,
    pub(super) group_histogram: GroupHistogram,
    pub(super) task_type_sort: RuntimeTaskTypeSort,
    pub(super) task_type_sort_descending: bool,
    pub(super) task_sort: RuntimeTaskRowSort,
    pub(super) task_sort_descending: bool,
    pub(super) detail_mode: RuntimeDetailMode,
    pub(super) events: TaskEventsViewState,
}

impl RuntimeViewState {
    pub(super) const fn new() -> Self {
        Self {
            runtime_selected: 0,
            focus: RuntimeWorkersFocus::Asynchronous,
            section: RuntimeSectionFocus::Workers,
            asynchronous_selected: 0,
            asynchronous_worker_sort: RuntimeWorkerSort::WorkerId,
            asynchronous_worker_descending: false,
            blocking_selected: 0,
            blocking_worker_sort: RuntimeWorkerSort::WorkerId,
            blocking_worker_descending: false,
            asynchronous_task_selected: 0,
            blocking_task_selected: 0,
            group_selected_explicitly: false,
            task_selected: 0,
            task_selected_explicitly: false,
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

    fn reset(&mut self) {
        self.runtime_selected = 0;
        self.focus = RuntimeWorkersFocus::Asynchronous;
        self.section = RuntimeSectionFocus::Workers;
        self.asynchronous_selected = 0;
        self.blocking_selected = 0;
        self.asynchronous_task_selected = 0;
        self.blocking_task_selected = 0;
        self.group_selected_explicitly = false;
        self.task_selected = 0;
        self.task_selected_explicitly = false;
        self.selected_poll = None;
        self.activity_scroll = 0;
        self.detail_mode = RuntimeDetailMode::Group;
        self.events.reset();
    }

    pub(super) fn selected_poll(self, runtime_id: u64, task_id: u64) -> Option<usize> {
        self.selected_poll
            .filter(|(selected_runtime, selected_task, _)| *selected_runtime == runtime_id && *selected_task == task_id)
            .map(|(_, _, selected)| selected)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RuntimeWorkersFocus {
    Asynchronous,
    Blocking,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RuntimeWorkerSort {
    WorkerId,
    State,
    Types,
    Tasks,
    Polls,
    Parks,
    Unparks,
    MedianPoll,
    MaxPoll,
    AverageScheduling,
    MaximumScheduling,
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
pub(super) enum RuntimeSectionFocus {
    Workers,
    TaskTypes,
    GroupTasks,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RuntimeDetailMode {
    Group,
    Task,
    Polls,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GroupHistogram {
    Primary,
    Secondary,
}

impl GroupHistogram {
    const fn toggle(self) -> Self {
        match self {
            Self::Primary => Self::Secondary,
            Self::Secondary => Self::Primary,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RuntimeTaskTypeSort {
    SpawnedAt,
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
pub(super) enum RuntimeTaskRowSort {
    Task,
    State,
    Spawn,
    Operations,
    Polls,
    MaximumPoll,
    Queue,
    Execution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TaskPollSort {
    Order,
    Duration,
    SchedulingDelay,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TaskEventsViewState {
    pub(super) focus: TaskEventsFocus,
    pub(super) operation_selected: usize,
    pub(super) operation_sort: TaskEventOperationSort,
    pub(super) operation_descending: bool,
    pub(super) event_selected: usize,
    pub(super) occurrence_sort: TaskOccurrenceSort,
    pub(super) occurrence_descending: bool,
    pub(super) stack_scroll: usize,
    pub(super) stack_horizontal_scroll: u16,
    pub(super) stack_filter: AllocationStackFilter,
}

impl TaskEventsViewState {
    const fn new() -> Self {
        Self {
            focus: TaskEventsFocus::Operations,
            operation_selected: 0,
            operation_sort: TaskEventOperationSort::Operation,
            operation_descending: false,
            event_selected: 0,
            occurrence_sort: TaskOccurrenceSort::Time,
            occurrence_descending: false,
            stack_scroll: 0,
            stack_horizontal_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    pub(super) fn reset(&mut self) {
        self.focus = TaskEventsFocus::Operations;
        self.operation_selected = 0;
        self.event_selected = 0;
        self.stack_scroll = 0;
        self.stack_horizontal_scroll = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TaskEventsFocus {
    Operations,
    Occurrences,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TaskEventOperationSort {
    Operation,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TaskOccurrenceSort {
    Time,
    Thread,
    Sequence,
    Object,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct IoViewState {
    pub(super) focus: IoFocus,
    pub(super) resource_selected: usize,
    pub(super) operation_selected: usize,
    pub(super) resource_sort: IoResourceSort,
    pub(super) resource_descending: bool,
    pub(super) operation_sort: IoOperationSort,
    pub(super) operation_descending: bool,
}

impl IoViewState {
    const fn new() -> Self {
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

    fn reset(&mut self) {
        self.focus = IoFocus::Resources;
        self.resource_selected = 0;
        self.operation_selected = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IoFocus {
    Resources,
    Operations,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IoResourceSort {
    Resource,
    Kind,
    Reads,
    Writes,
    Requested,
    Completed,
    Errors,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IoOperationSort {
    Operation,
    Type,
    Outcome,
    Thread,
    Requested,
    Completed,
    Duration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct CacheViewState {
    pub(super) focus: CacheFocus,
    pub(super) tier_selected: usize,
    pub(super) operation_selected: usize,
    pub(super) tier_sort: CacheTierSort,
    pub(super) tier_descending: bool,
    pub(super) operation_sort: CacheOperationSort,
    pub(super) operation_descending: bool,
}

impl CacheViewState {
    const fn new() -> Self {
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

    fn reset(&mut self) {
        self.focus = CacheFocus::Tiers;
        self.tier_selected = 0;
        self.operation_selected = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CacheFocus {
    Tiers,
    Operations,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CacheTierSort {
    Identity,
    Role,
    Events,
    Hits,
    Misses,
    Errors,
    HitRate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CacheOperationSort {
    Outcome,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct HotspotViewState {
    pub(super) selected: usize,
    pub(super) sort: HotspotSort,
    pub(super) descending: bool,
}

impl HotspotViewState {
    const fn new() -> Self {
        Self {
            selected: 0,
            sort: HotspotSort::Severity,
            descending: true,
        }
    }

    fn reset(&mut self) {
        self.selected = 0;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HotspotSort {
    Severity,
    Category,
    Finding,
    Location,
}

impl HotspotSort {
    const fn next(self) -> Self {
        match self {
            Self::Severity => Self::Category,
            Self::Category => Self::Finding,
            Self::Finding => Self::Location,
            Self::Location => Self::Severity,
        }
    }

    const fn previous(self) -> Self {
        match self {
            Self::Severity => Self::Location,
            Self::Category => Self::Severity,
            Self::Finding => Self::Category,
            Self::Location => Self::Finding,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MonitorTab {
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
    pub(super) const fn index(self) -> usize {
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

    const fn next(self) -> Self {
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

    const fn previous(self) -> Self {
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

pub(super) enum Screen {
    Browse,
    Offline {
        path: PathBuf,
        tab: MonitorTab,
        snapshot: Option<Box<CapturedSnapshot>>,
    },
    Connected {
        descriptor: MonitorDescriptor,
        recording: RecordingConfiguration,
        tab: MonitorTab,
        snapshot: Option<Box<CapturedSnapshot>>,
    },
}

pub(super) struct App {
    pub(super) io: MonitorIo,
    pub(super) instances: Vec<Instance>,
    pub(super) selected: usize,
    pub(super) screen: Screen,
    pub(super) server_version: Option<String>,
    pub(super) status: String,
    pub(super) allocation_view: AllocationViewState,
    pub(super) heap_view: HeapViewState,
    pub(super) primitive_view: PrimitiveViewState,
    pub(super) thread_view: ThreadViewState,
    pub(super) runtime_view: RuntimeViewState,
    pub(super) io_view: IoViewState,
    pub(super) cache_view: CacheViewState,
    pub(super) hotspot_view: HotspotViewState,
    pub(super) panels: super::panels::Panels,
    pub(super) activity_samples: VecDeque<ActivitySample>,
    pub(super) recorder_statistics: Option<RecorderStatistics>,
    pub(super) live_activity: LiveActivity,
    pub(super) info_thread_selected: usize,
    pub(super) capture_mode: CaptureMode,
    pub(super) recording_unknown: bool,
    pub(super) snapshot_error: Option<String>,
    pub(super) recording_configuration_popup: Option<RecordingConfigurationPopup>,
    pub(super) task_search_popup: Option<TaskSearchPopup>,
    pub(super) filters: super::filter_ui::Filters,
    pub(super) help: Option<super::help::Help>,
    activity_observed_at: Option<Instant>,
    pub(super) capture_started_at: Option<Instant>,
    pub(super) capture_step: Option<CaptureStep>,
    capture_instance_id: Option<InstanceId>,
    capture_generation: u64,
    clear_in_progress: bool,
    capture_receiver: Option<Receiver<CaptureMessage>>,
    discovery_receiver: Option<Receiver<Result<Discovery, String>>>,
    statistics_receiver: Option<Receiver<Result<RecorderUpdate, String>>>,
    recording_receiver: Option<Receiver<Result<RecordingUpdate, String>>>,
    connection_generation: u64,
    recording_generation: u64,
    next_refresh: Instant,
    pub(super) last_runtime_task_click: Option<(usize, Instant)>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct TaskSearchPopup {
    pub(super) task_id: String,
    pub(super) error: Option<String>,
    pub(super) allocation_address: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CaptureStep {
    Capture,
    Decode,
    Save,
}

impl CaptureStep {
    pub(super) const ALL: [Self; 3] = [Self::Capture, Self::Decode, Self::Save];

    pub(super) const fn index(self) -> usize {
        match self {
            Self::Capture => 0,
            Self::Decode => 1,
            Self::Save => 2,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Capture => "Capture process snapshot",
            Self::Decode => "Decode telemetry",
            Self::Save => "Save snapshot file",
        }
    }

    pub(super) fn progress(self) -> f64 {
        match self {
            Self::Capture => 1.0 / 6.0,
            Self::Decode => 1.0 / 2.0,
            Self::Save => 5.0 / 6.0,
        }
    }
}

enum CaptureMessage {
    Progress(CaptureStep),
    Recording(Result<RecordingConfiguration, String>),
    Cleared(Result<(), String>),
    Complete(Result<CaptureOutcome, String>),
}

struct CaptureOutcome {
    snapshot: Box<CapturedSnapshot>,
    status: String,
}

struct RecordingUpdate {
    descriptor: MonitorDescriptor,
    configuration: RecordingConfiguration,
}

impl App {
    pub(super) fn offline(path: PathBuf) -> Self {
        Self {
            screen: Screen::Offline {
                path,
                tab: MonitorTab::Info,
                snapshot: None,
            },
            status: "Loading snapshot…".into(),
            ..Self::new()
        }
    }

    pub(super) fn finish_offline_load(&mut self, loaded: Box<CapturedSnapshot>) {
        if let Screen::Offline { snapshot, .. } = &mut self.screen {
            self.status = loaded.heap_error.clone().unwrap_or_default();
            self.heap_view.refresh_native(&loaded);
            *snapshot = Some(loaded);
            self.filter_snapshot_arrived();
        }
    }

    pub(super) fn new() -> Self {
        Self::with_io(MonitorIo::new_native())
    }

    pub(super) fn with_io(io: MonitorIo) -> Self {
        let next_refresh = io.instant();
        Self {
            io,
            instances: Vec::new(),
            selected: 0,
            screen: Screen::Browse,
            server_version: None,
            status: String::new(),
            allocation_view: AllocationViewState::new(),
            heap_view: HeapViewState::new(),
            primitive_view: PrimitiveViewState::new(),
            thread_view: ThreadViewState::new(),
            runtime_view: RuntimeViewState::new(),
            io_view: IoViewState::new(),
            cache_view: CacheViewState::new(),
            hotspot_view: HotspotViewState::new(),
            panels: super::panels::Panels::default(),
            activity_samples: VecDeque::new(),
            recorder_statistics: None,
            live_activity: LiveActivity::default(),
            info_thread_selected: 0,
            capture_mode: CaptureMode::default(),
            recording_unknown: false,
            snapshot_error: None,
            recording_configuration_popup: None,
            task_search_popup: None,
            filters: super::filter_ui::Filters::default(),
            help: None,
            activity_observed_at: None,
            capture_started_at: None,
            capture_step: None,
            capture_instance_id: None,
            capture_generation: 0,
            clear_in_progress: false,
            capture_receiver: None,
            discovery_receiver: None,
            statistics_receiver: None,
            recording_receiver: None,
            connection_generation: 0,
            recording_generation: 0,
            next_refresh,
            last_runtime_task_click: None,
        }
    }

    pub(super) const fn next_refresh(&self) -> Instant {
        self.next_refresh
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    pub(super) fn refresh(&mut self) {
        let discovery_io = self.io.clone();
        let activity_io = self.io.clone();
        self.refresh_with(
            move || discover(&discovery_io),
            move |descriptor| recorder_activity(&activity_io, descriptor),
        );
    }

    fn refresh_with<D, S>(&mut self, discover: D, recorder_statistics: S)
    where
        D: FnOnce() -> Result<Discovery, super::Error> + Send + 'static,
        S: FnOnce(&MonitorDescriptor) -> Result<RecorderUpdate, super::Error> + Send + 'static,
    {
        self.next_refresh = self.io.instant().checked_add(REFRESH_INTERVAL).unwrap_or_else(|| self.io.instant());
        if matches!(self.screen, Screen::Offline { .. }) {
            return;
        }
        if let Screen::Connected { descriptor, .. } = &self.screen {
            if self.statistics_receiver.is_none() && self.recording_receiver.is_none() && self.capture_receiver.is_none() {
                self.start_recorder_statistics_with(descriptor.clone(), recorder_statistics);
            }
            return;
        }
        if self.discovery_receiver.is_none() {
            self.start_discovery_with(discover);
        }
    }

    fn native_back(&mut self, code: KeyCode) -> bool {
        let capture = match &self.screen {
            Screen::Connected { snapshot, .. } | Screen::Offline { snapshot, .. } => snapshot.as_deref(),
            Screen::Browse => None,
        };
        self.filters.popup.is_none()
            && self.recording_configuration_popup.is_none()
            && matches!(
                self.screen,
                Screen::Connected {
                    tab: MonitorTab::Heaps,
                    ..
                } | Screen::Offline {
                    tab: MonitorTab::Heaps,
                    ..
                }
            )
            && matches!(code, KeyCode::Esc | KeyCode::Backspace)
            && match self.heap_view.backend(capture) {
                AllocatorBackend::Snmalloc => self.heap_view.native.key(code, None),
                AllocatorBackend::Mimalloc => self.heap_view.mimalloc.key(code, None),
            }
    }

    fn open_task_search(&mut self) {
        if matches!(
            self.screen,
            Screen::Connected {
                tab: MonitorTab::Allocations,
                snapshot: Some(_),
                ..
            } | Screen::Offline {
                tab: MonitorTab::Allocations,
                snapshot: Some(_),
                ..
            }
        ) {
            self.task_search_popup = Some(TaskSearchPopup {
                allocation_address: true,
                ..Default::default()
            });
            return;
        }
        let available = matches!(
            self.screen,
            Screen::Connected {
                tab: MonitorTab::RuntimeTask,
                snapshot: Some(_),
                ..
            } | Screen::Offline {
                tab: MonitorTab::RuntimeTask,
                snapshot: Some(_),
                ..
            }
        );
        if available {
            self.task_search_popup = Some(TaskSearchPopup::default());
        } else {
            self.status = "Task ID search is available in Runtime Task after a snapshot is loaded.".into();
        }
    }

    fn handle_task_search_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.task_search_popup = None;
            }
            KeyCode::Backspace | KeyCode::Delete => {
                if let Some(popup) = &mut self.task_search_popup {
                    popup.task_id.pop();
                    popup.error = None;
                }
            }
            KeyCode::Char(digit)
                if digit.is_ascii_digit()
                    || self
                        .task_search_popup
                        .as_ref()
                        .is_some_and(|popup| popup.allocation_address && (digit.is_ascii_hexdigit() || digit == 'x' || digit == 'X')) =>
            {
                if let Some(popup) = &mut self.task_search_popup {
                    popup.task_id.push(digit);
                    popup.error = None;
                }
            }
            KeyCode::Enter => {
                if self.task_search_popup.as_ref().is_some_and(|popup| popup.allocation_address) {
                    let popup = self.task_search_popup.as_ref().expect("the address-search mode was checked above");
                    let text = popup.task_id.trim();
                    let result = text
                        .strip_prefix("0x")
                        .or_else(|| text.strip_prefix("0X"))
                        .map_or_else(|| text.parse::<u64>(), |hex| u64::from_str_radix(hex, 16))
                        .map_err(|error| format!("Enter a decimal address or a hexadecimal address with 0x: {error}"))
                        .and_then(|address| match &self.screen {
                            Screen::Connected {
                                snapshot: Some(snapshot), ..
                            }
                            | Screen::Offline {
                                snapshot: Some(snapshot), ..
                            } => super::allocation_ui::find_address(snapshot, address),
                            _ => Err("No allocation snapshot is loaded.".into()),
                        });
                    match result {
                        Ok(selected) => {
                            self.allocation_view.events = true;
                            self.allocation_view.selected = selected;
                            self.allocation_view.stack_scroll = 0;
                            self.task_search_popup = None;
                        }
                        Err(error) => {
                            if let Some(popup) = &mut self.task_search_popup {
                                popup.error = Some(error);
                            }
                        }
                    }
                    return;
                }
                let task_id = self.task_search_popup.as_ref().and_then(|popup| popup.task_id.parse::<u64>().ok());
                let Some(task_id) = task_id else {
                    if let Some(popup) = &mut self.task_search_popup {
                        popup.error = Some("Enter a valid numeric task ID.".into());
                    }
                    return;
                };
                let result = match &self.screen {
                    Screen::Connected {
                        snapshot: Some(snapshot), ..
                    }
                    | Screen::Offline {
                        snapshot: Some(snapshot), ..
                    } => super::runtime_model_ui::find_task(snapshot, self.runtime_view, task_id),
                    Screen::Browse | Screen::Connected { snapshot: None, .. } | Screen::Offline { snapshot: None, .. } => {
                        Err("No runtime snapshot is loaded.".into())
                    }
                };
                match result {
                    Ok(view) => {
                        self.runtime_view = view;
                        match &mut self.screen {
                            Screen::Connected { tab, .. } | Screen::Offline { tab, .. } => *tab = MonitorTab::RuntimeTask,
                            Screen::Browse => {}
                        }
                        self.task_search_popup = None;
                    }
                    Err(error) => {
                        if let Some(popup) = &mut self.task_search_popup {
                            popup.error = Some(error);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn handle_key(&mut self, code: KeyCode) -> bool {
        self.handle_key_with_modifiers(code, KeyModifiers::NONE)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the top-level key dispatcher enforces modal precedence before routing each monitor tab"
    )]
    pub(super) fn handle_key_with_modifiers(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if self.handle_help_key(code) || self.native_back(code) {
            return false;
        }
        if self.task_search_popup.is_some() {
            self.handle_task_search_key(code);
            return false;
        }
        if self.filters.popup.is_some() {
            self.handle_filter_key(code);
            return false;
        }
        let offline = matches!(self.screen, Screen::Offline { .. });
        if matches!(code, KeyCode::Char('q' | 'Q')) || (offline && code == KeyCode::Esc) {
            return true;
        }
        if offline && matches!(code, KeyCode::Char('s' | 'c' | 'd' | 'C')) {
            return false;
        }
        let capture_in_progress = self.capture_receiver.is_some();
        if self.recording_configuration_popup.is_some() {
            self.handle_recording_configuration_key(code);
            return false;
        }
        if code == KeyCode::Char('F') {
            self.open_filter_popup();
            return false;
        }
        if code == KeyCode::Char('f') && modifiers.contains(KeyModifiers::CONTROL) {
            self.open_task_search();
            return false;
        }
        if matches!(code, KeyCode::Char('s' | 'C')) {
            if capture_in_progress || self.recording_receiver.is_some() {
                return false;
            }
            let capture = match &self.screen {
                Screen::Connected { descriptor, .. } => Some(descriptor.clone()),
                Screen::Browse | Screen::Offline { .. } => None,
            };
            if let Some(descriptor) = capture {
                if code == KeyCode::Char('C') {
                    self.start_clear_buffers(descriptor);
                } else {
                    self.start_snapshot_capture(descriptor, self.capture_mode);
                }
            }
            return false;
        }
        match &mut self.screen {
            Screen::Browse => match code {
                KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down => {
                    self.selected = advance_selection(self.selected, self.instances.len());
                }
                KeyCode::Enter => self.connect_selected_instance(),
                KeyCode::Char('r') => self.refresh(),
                _ => {}
            },
            Screen::Connected { tab, snapshot, .. } | Screen::Offline { tab, snapshot, .. } => {
                let scroll_limit = self.panels.rows.native_scroll_limit.get();
                let handled_by_tab = match *tab {
                    MonitorTab::Heaps => handle_heap_key(code, &mut self.heap_view, snapshot.as_deref(), scroll_limit),
                    MonitorTab::Allocations => handle_allocation_key(code, &mut self.allocation_view, snapshot.as_deref()),
                    MonitorTab::Primitives => handle_primitive_key(code, &mut self.primitive_view, snapshot.as_deref()),
                    MonitorTab::Threads => handle_thread_key(code, &mut self.thread_view, snapshot.as_deref()),
                    MonitorTab::Runtime => handle_runtime_key(code, &mut self.runtime_view, snapshot.as_deref()),
                    MonitorTab::RuntimeTask => handle_runtime_task_key(code, &mut self.runtime_view, snapshot.as_deref()),
                    MonitorTab::Io => handle_io_key(code, &mut self.io_view, snapshot.as_deref()),
                    MonitorTab::Cache => handle_cache_key(code, &mut self.cache_view, snapshot.as_deref()),
                    MonitorTab::Hotspots => handle_hotspot_key(code, &mut self.hotspot_view, snapshot.as_deref()),
                    MonitorTab::Info => handle_info_key(code, &mut self.info_thread_selected, self.live_activity.threads.len()),
                };
                if handled_by_tab {
                    return false;
                }
                match code {
                    KeyCode::Esc => {
                        self.filters.invalidate();
                        self.connection_generation += 1;
                        self.statistics_receiver = None;
                        self.screen = Screen::Browse;
                        self.server_version = None;
                        self.refresh();
                    }
                    KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => *tab = tab.previous(),
                    KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => *tab = tab.next(),
                    KeyCode::Char('1') => *tab = MonitorTab::Info,
                    KeyCode::Char('2') => *tab = MonitorTab::Heaps,
                    KeyCode::Char('3') => *tab = MonitorTab::Allocations,
                    KeyCode::Char('4') => *tab = MonitorTab::Primitives,
                    KeyCode::Char('5') => *tab = MonitorTab::Threads,
                    KeyCode::Char('6') => *tab = MonitorTab::Runtime,
                    KeyCode::Char('7') => *tab = MonitorTab::RuntimeTask,
                    KeyCode::Char('8') => *tab = MonitorTab::Io,
                    KeyCode::Char('9') => *tab = MonitorTab::Cache,
                    KeyCode::Char('0') => *tab = MonitorTab::Hotspots,
                    KeyCode::Char('d') => {
                        self.capture_mode = self.capture_mode.next();
                        self.status = format!("{} selected (s to capture)", self.capture_mode.label());
                    }
                    KeyCode::Char('c') if self.recording_receiver.is_none() && !capture_in_progress && !self.recording_unknown => {
                        if let Screen::Connected { recording, .. } = &self.screen {
                            self.recording_configuration_popup = Some(RecordingConfigurationPopup::new(*recording));
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }

    fn connect_selected_instance(&mut self) {
        if let Some(instance) = self.instances.get(self.selected) {
            self.filters.invalidate();
            self.connection_generation += 1;
            self.statistics_receiver = None;
            self.discovery_receiver = None;
            self.next_refresh = self.io.instant();
            self.activity_samples.clear();
            self.recorder_statistics = None;
            self.live_activity = LiveActivity::default();
            self.info_thread_selected = 0;
            self.activity_observed_at = None;
            self.recording_unknown = false;
            self.server_version.clone_from(&instance.server_version);
            self.screen = Screen::Connected {
                descriptor: instance.descriptor.clone(),
                recording: instance.recording,
                tab: MonitorTab::Info,
                snapshot: None,
            };
            self.snapshot_error = None;
            self.status.clear();
        }
    }

    fn handle_recording_configuration_key(&mut self, code: KeyCode) {
        if code == KeyCode::Enter {
            if let Some(popup) = self.recording_configuration_popup {
                self.apply_recording_configuration(popup.configuration());
            }
            return;
        }
        let Some(popup) = &mut self.recording_configuration_popup else {
            return;
        };
        match code {
            KeyCode::Up => popup.selected = popup.selected.saturating_sub(1),
            KeyCode::Down => {
                popup.selected = advance_selection(popup.selected, popup.fields().len());
            }
            KeyCode::Left => {
                popup.field().adjust(popup, -1);
                popup.selected = popup.selected.min(popup.fields().len().saturating_sub(1));
            }
            KeyCode::Right | KeyCode::Char(' ') => {
                popup.field().adjust(popup, 1);
                popup.selected = popup.selected.min(popup.fields().len().saturating_sub(1));
            }
            KeyCode::Esc => self.recording_configuration_popup = None,
            _ => {}
        }
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn apply_recording_configuration(&mut self, configuration: RecordingConfiguration) {
        let io = self.io.clone();
        self.apply_recording_configuration_with(configuration, move |descriptor, configuration| {
            set_recording(&io, descriptor, configuration)
        });
    }

    fn apply_recording_configuration_with<F>(&mut self, configuration: RecordingConfiguration, set_recording: F)
    where
        F: FnOnce(&MonitorDescriptor, RecordingConfiguration) -> Result<RecordingConfiguration, super::Error> + Send + 'static,
    {
        if self.recording_receiver.is_some() || self.capture_receiver.is_some() || self.recording_unknown {
            return;
        }
        let Screen::Connected { descriptor, .. } = &self.screen else {
            self.recording_configuration_popup = None;
            return;
        };
        let descriptor = descriptor.clone();
        self.recording_configuration_popup = None;
        self.start_recording_configuration_with(descriptor, configuration, set_recording);
    }

    pub(super) fn poll_recording_configuration(&mut self) {
        let Some(result) = receive_worker_result(self.recording_receiver.as_ref(), "Recording configuration") else {
            return;
        };
        self.recording_receiver = None;
        // A failed multi-command update can still have changed part of the configuration.
        self.next_refresh = self.io.instant();
        if self.recording_generation != self.connection_generation {
            return;
        }
        match result {
            Ok(update) => {
                if let Screen::Connected { descriptor, recording, .. } = &mut self.screen
                    && descriptor.instance_id == update.descriptor.instance_id
                {
                    *recording = update.configuration;
                    if let Some(statistics) = &mut self.recorder_statistics {
                        statistics.recording = update.configuration;
                        statistics.event_capacity_per_thread = u64::from(update.configuration.event_capacity_per_thread);
                    }
                }
                self.status = "Recording configuration applied".into();
            }
            Err(error) => self.status = error,
        }
    }

    pub(super) fn poll_snapshot_capture(&mut self) {
        loop {
            let message = match receive_capture_message(self.capture_receiver.as_ref()) {
                Ok(Some(message)) => message,
                Ok(None) => return,
                Err(error) => {
                    if self.clear_in_progress {
                        self.finish_clear_buffers(Err(error));
                    } else {
                        self.finish_snapshot_capture(Err(error));
                    }
                    return;
                }
            };
            match message {
                CaptureMessage::Recording(result) => {
                    if self.capture_is_current() {
                        self.reconcile_recording(result);
                    }
                }
                CaptureMessage::Cleared(result) => {
                    self.finish_clear_buffers(result);
                    return;
                }
                CaptureMessage::Progress(step) => {
                    if self.capture_is_current() {
                        self.capture_step = Some(step);
                    }
                }
                CaptureMessage::Complete(result) => {
                    self.finish_snapshot_capture(result);
                    return;
                }
            }
        }
    }

    pub(super) fn poll_discovery(&mut self) {
        let Some(result) = receive_worker_result(self.discovery_receiver.as_ref(), "Monitor discovery") else {
            return;
        };
        self.discovery_receiver = None;
        if !matches!(self.screen, Screen::Browse) {
            return;
        }
        match result {
            Ok(discovery) => {
                let selected_id = self.instances.get(self.selected).map(|instance| instance.descriptor.instance_id);
                self.instances = discovery.instances;
                self.selected = selected_id
                    .and_then(|id| self.instances.iter().position(|instance| instance.descriptor.instance_id == id))
                    .unwrap_or(0)
                    .min(self.instances.len().saturating_sub(1));
                self.status = if self.instances.is_empty() {
                    "No reachable Seismograph monitors found".into()
                } else {
                    format!("{} application(s) available", self.instances.len())
                };
                if !discovery.warnings.is_empty() {
                    self.status = format!(
                        "{}; {} discovery warning(s): {}",
                        self.status,
                        discovery.warnings.len(),
                        discovery.warnings.join("; ")
                    );
                }
            }
            Err(error) => self.status = error,
        }
    }

    pub(super) fn poll_recorder_statistics(&mut self) {
        let Some(result) = receive_worker_result(self.statistics_receiver.as_ref(), "Recorder statistics") else {
            return;
        };
        self.statistics_receiver = None;
        if !matches!(self.screen, Screen::Connected { .. }) || self.recording_receiver.is_some() || self.capture_receiver.is_some() {
            return;
        }
        match result {
            Ok(update) => {
                let statistics = update.statistics;
                self.recording_unknown = false;
                if let Screen::Connected { recording, .. } = &mut self.screen {
                    *recording = statistics.recording;
                }
                // The popup is a draft, not another copy of the live configuration.
                self.record_recorder_update(update);
            }
            Err(error) => {
                self.live_activity.stale = true;
                self.status = error;
            }
        }
    }

    fn finish_snapshot_capture(&mut self, result: Result<CaptureOutcome, String>) {
        let current = self.capture_is_current();
        self.capture_receiver = None;
        self.capture_started_at = None;
        self.capture_step = None;
        let capture_instance_id = self.capture_instance_id.take();
        if !current {
            return;
        }
        match result {
            Ok(outcome) => {
                self.snapshot_error = None;
                self.status = outcome.status;
                if let Screen::Connected { descriptor, snapshot, .. } = &mut self.screen
                    && capture_instance_id == Some(descriptor.instance_id)
                {
                    self.heap_view.refresh_native(&outcome.snapshot);
                    *snapshot = Some(outcome.snapshot);
                    self.allocation_view.reset_position();
                    self.thread_view.reset();
                    self.runtime_view.reset();
                    self.io_view.reset();
                    self.cache_view.reset();
                    self.hotspot_view.reset();
                    self.filter_snapshot_arrived();
                }
            }

            Err(error) => {
                self.snapshot_error = Some(error.clone());
                self.status = error;
            }
        }
    }

    fn finish_clear_buffers(&mut self, result: Result<(), String>) {
        if self.capture_is_current() {
            self.status = match result {
                Ok(()) => "Server buffers cleared; recording policy, captured view and saved files preserved".into(),
                Err(error) => format!("Clear failed: {error}"),
            };
        }
        self.capture_receiver = None;
        self.capture_instance_id = None;
        self.clear_in_progress = false;
    }

    pub(super) fn reset_filtered_views(&mut self) {
        self.heap_view.reset();
        self.allocation_view.reset_position();
        self.primitive_view.focus = PrimitiveFocus::Types;
        self.primitive_view.primitive_selected = 0;
        self.primitive_view.reset_operations();
        self.thread_view.reset();
        self.runtime_view.reset();
        self.io_view.reset();
        self.cache_view.reset();
        self.hotspot_view.reset();
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn start_snapshot_capture(&mut self, descriptor: MonitorDescriptor, mode: CaptureMode) {
        let (sender, receiver) = unbounded();
        let instance_id = descriptor.instance_id;
        let io = self.io.clone();
        match thread::Builder::new().name("seismograph-snapshot".into()).spawn(move || {
            let result = capture_connected_snapshot(&io, &descriptor, mode, &sender);
            let _receiver_closed = sender.send(CaptureMessage::Complete(result));
        }) {
            Ok(_worker) => {
                self.snapshot_error = None;
                self.capture_started_at = Some(self.io.instant());
                self.capture_step = Some(CaptureStep::Capture);
                self.capture_instance_id = Some(instance_id);
                self.capture_generation = self.connection_generation;
                self.statistics_receiver = None;
                self.capture_receiver = Some(receiver);
                if mode == CaptureMode::Stop {
                    self.recording_unknown = true;
                }
                self.status.clear();
            }
            Err(error) => self.status = format!("failed to start snapshot capture: {error}"),
        }
    }

    fn capture_is_current(&self) -> bool {
        self.capture_generation == self.connection_generation
            && matches!(&self.screen, Screen::Connected { descriptor, .. }
                        if Some(descriptor.instance_id) == self.capture_instance_id)
    }

    fn reconcile_recording(&mut self, result: Result<RecordingConfiguration, String>) {
        self.statistics_receiver = None;
        self.activity_samples.clear();
        self.activity_observed_at = None;
        self.recorder_statistics = None;
        self.live_activity = LiveActivity::default();
        self.info_thread_selected = 0;
        match result {
            Ok(configuration) => {
                self.recording_unknown = false;
                if let Screen::Connected { recording, .. } = &mut self.screen {
                    *recording = configuration;
                }
            }
            Err(error) => {
                self.recording_unknown = true;
                self.status = format!("Recording state unknown; refresh required: {error}");
            }
        }
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn start_clear_buffers(&mut self, descriptor: MonitorDescriptor) {
        let (sender, receiver) = unbounded();
        let instance_id = descriptor.instance_id;
        let io = self.io.clone();
        match thread::Builder::new().name("seismograph-clear".into()).spawn(move || {
            let result = clear_event_buffers(&io, &descriptor).map_err(|error| error.to_string());
            let recording = handshake(&io, &descriptor).map_err(|error| error.to_string());
            if sender.send(CaptureMessage::Recording(recording)).is_ok() {
                let _receiver_closed = sender.send(CaptureMessage::Cleared(result));
            }
        }) {
            Ok(_worker) => {
                self.capture_generation = self.connection_generation;
                self.capture_instance_id = Some(instance_id);
                self.capture_receiver = Some(receiver);
                self.statistics_receiver = None;
                self.clear_in_progress = true;
                self.status = "Clearing server buffers (no snapshot)...".into();
            }
            Err(error) => self.status = format!("failed to start clear worker: {error}"),
        }
    }
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn start_discovery_with<F>(&mut self, discover: F)
    where
        F: FnOnce() -> Result<Discovery, super::Error> + Send + 'static,
    {
        let (sender, receiver) = unbounded();
        match thread::Builder::new().name("seismograph-discovery".into()).spawn(move || {
            let result = discover().map_err(|error| error.to_string());
            let _receiver_closed = sender.send(result);
        }) {
            Ok(_worker) => self.discovery_receiver = Some(receiver),
            Err(error) => self.status = format!("failed to start monitor discovery worker: {error}"),
        }
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn start_recorder_statistics_with<F>(&mut self, descriptor: MonitorDescriptor, recorder_statistics: F)
    where
        F: FnOnce(&MonitorDescriptor) -> Result<RecorderUpdate, super::Error> + Send + 'static,
    {
        let (sender, receiver) = unbounded();
        match thread::Builder::new().name("seismograph-statistics".into()).spawn(move || {
            let result = recorder_statistics(&descriptor).map_err(|error| error.to_string());
            let _receiver_closed = sender.send(result);
        }) {
            Ok(_worker) => self.statistics_receiver = Some(receiver),
            Err(error) => self.status = format!("failed to start recorder statistics worker: {error}"),
        }
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn start_recording_configuration_with<F>(
        &mut self,
        descriptor: MonitorDescriptor,
        configuration: RecordingConfiguration,
        set_recording: F,
    ) where
        F: FnOnce(&MonitorDescriptor, RecordingConfiguration) -> Result<RecordingConfiguration, super::Error> + Send + 'static,
    {
        let (sender, receiver) = unbounded();
        match thread::Builder::new().name("seismograph-recording".into()).spawn(move || {
            let result = set_recording(&descriptor, configuration)
                .map(|configuration| RecordingUpdate { descriptor, configuration })
                .map_err(|error| error.to_string());
            let _receiver_closed = sender.send(result);
        }) {
            Ok(_worker) => self.finish_start_recording_configuration(receiver, Ok(())),
            Err(error) => self.finish_start_recording_configuration(receiver, Err(error)),
        }
    }

    fn finish_start_recording_configuration(&mut self, receiver: Receiver<Result<RecordingUpdate, String>>, result: std::io::Result<()>) {
        match result {
            Ok(()) => {
                // Dropping this receiver invalidates reads started before this write.
                self.statistics_receiver = None;
                self.discovery_receiver = None;
                self.recording_generation = self.connection_generation;
                self.recording_receiver = Some(receiver);
                self.status = "Applying recording configuration...".into();
            }
            Err(error) => self.status = format!("failed to start recording configuration worker: {error}"),
        }
    }

    fn record_recorder_update(&mut self, update: RecorderUpdate) {
        let statistics = update.statistics;
        let selected = self
            .live_activity
            .threads
            .get(self.info_thread_selected)
            .map(|thread| thread.statistics.thread_id);
        if self.live_activity.record(update, self.io.instant()) {
            self.activity_samples.clear();
            self.activity_observed_at = None;
        }
        self.info_thread_selected = selected
            .and_then(|id| {
                self.live_activity
                    .threads
                    .iter()
                    .position(|thread| thread.statistics.thread_id == id)
            })
            .unwrap_or_else(|| self.info_thread_selected.min(self.live_activity.threads.len().saturating_sub(1)));
        self.record_activity(statistics);
    }

    fn record_activity(&mut self, statistics: RecorderStatistics) {
        let captured_at = self.io.instant();
        if let Some((previous, observed_at)) = self.recorder_statistics.as_ref().zip(self.activity_observed_at) {
            let elapsed = captured_at.saturating_duration_since(observed_at);
            self.activity_samples.push_back(ActivitySample {
                captured_at,
                events_per_second: activity_rate(previous.total_events, statistics.total_events, elapsed),
                total_events: statistics.total_events,
            });
        }
        let excess = self.activity_samples.len().saturating_sub(MAX_ACTIVITY_SAMPLES);
        drop(self.activity_samples.drain(..excess));
        self.activity_observed_at = Some(captured_at);
        self.recorder_statistics = Some(statistics);
    }
}

fn handle_info_key(code: KeyCode, selected: &mut usize, count: usize) -> bool {
    let last = count.saturating_sub(1);
    match code {
        KeyCode::Up => *selected = selected.saturating_sub(1).min(last),
        KeyCode::Down => *selected = selected.saturating_add(1).min(last),
        KeyCode::PageUp => *selected = selected.saturating_sub(8).min(last),
        KeyCode::PageDown => *selected = selected.saturating_add(8).min(last),
        KeyCode::Home => *selected = 0,
        KeyCode::End => *selected = last,
        _ => return false,
    }
    true
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn receive_capture_message(receiver: Option<&Receiver<CaptureMessage>>) -> Result<Option<CaptureMessage>, String> {
    match receiver.map(Receiver::try_recv) {
        Some(Ok(message)) => Ok(Some(message)),
        Some(Err(error)) if error.is_empty() => Ok(None),
        None => Ok(None),
        Some(Err(_)) => Err("Snapshot capture worker stopped unexpectedly".into()),
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn receive_worker_result<T>(receiver: Option<&Receiver<Result<T, String>>>, worker: &str) -> Option<Result<T, String>> {
    match receiver.map(Receiver::try_recv) {
        Some(Ok(result)) => Some(result),
        Some(Err(error)) if error.is_empty() => None,
        None => None,
        Some(Err(_)) => Some(Err(format!("{worker} worker stopped unexpectedly"))),
    }
}

#[cfg(test)]
const fn workers_are_idle(capturing: bool, fetching_statistics: bool, updating_recording: bool) -> bool {
    !capturing && !fetching_statistics && !updating_recording
}

fn activity_rate(previous_total: u64, current_total: u64, elapsed: Duration) -> u64 {
    let elapsed_millis = elapsed.as_millis();
    if elapsed_millis == 0 {
        return 0;
    }
    let event_delta = current_total.saturating_sub(previous_total);
    let rate = u128::from(event_delta).saturating_mul(1_000) / elapsed_millis;
    u64::try_from(rate).unwrap_or(u64::MAX)
}

fn handle_allocation_key(code: KeyCode, view: &mut AllocationViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let total = snapshot.map_or(0, |snapshot| super::allocation_ui::total(snapshot, view.events));
    if matches!(code, KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End) {
        super::grid::navigate(code, &mut view.selected, total);
        view.stack_scroll = 0;
        return true;
    }
    match code {
        KeyCode::PageUp => view.stack_scroll = view.stack_scroll.saturating_sub(1),
        KeyCode::PageDown => view.stack_scroll = view.stack_scroll.saturating_add(1),
        KeyCode::Char('[') => {
            view.sort = view.sort.previous();
            view.reset_position();
        }
        KeyCode::Char(']') => {
            view.sort = view.sort.next();
            view.reset_position();
        }
        KeyCode::Char('r') => {
            view.descending = !view.descending;
            view.reset_position();
        }
        KeyCode::Char('f') => {
            view.stack_filter = view.stack_filter.toggle();
            view.stack_scroll = 0;
        }
        KeyCode::Char('e') => {
            view.events = !view.events;
            view.reset_position();
        }
        _ => return false,
    }
    true
}

fn tier_with_kind(tiers: &[MemoryTierData], kind: MemoryTier) -> Option<&MemoryTierData> {
    tiers.iter().find(|tier| tier.kind == kind)
}

fn handle_heap_key(code: KeyCode, view: &mut HeapViewState, snapshot: Option<&CapturedSnapshot>, scroll_limit: usize) -> bool {
    view.backend = view.backend(snapshot);
    if code == KeyCode::Char('b') && snapshot.is_some_and(|capture| capture.native_heaps().is_some() && capture.mimalloc_heaps().is_some())
    {
        view.backend = match view.backend {
            AllocatorBackend::Snmalloc => AllocatorBackend::Mimalloc,
            AllocatorBackend::Mimalloc => AllocatorBackend::Snmalloc,
        };
        return true;
    }
    if view.backend == AllocatorBackend::Mimalloc
        && let Some(state) = snapshot.and_then(CapturedSnapshot::mimalloc_heaps)
    {
        view.mimalloc.scroll = view.mimalloc.scroll.min(scroll_limit);
        return view.mimalloc.key(code, Some(state));
    }
    view.native.scroll = view.native.scroll.min(scroll_limit);
    if let Some(native) = snapshot.and_then(CapturedSnapshot::native_heaps) {
        return view.native.key(code, Some(native));
    }
    let native_handled = view.native.key(code, None);
    let memory = snapshot.and_then(CapturedSnapshot::memory);
    let tier = memory.and_then(|memory| tier_with_kind(&memory.tiers, view.tier));
    let bucket = tier.and_then(|tier| tier.buckets.get(view.bucket_selected));
    match code {
        KeyCode::Char('[') => {
            view.tier = view.tier.previous();
            view.reset();
        }

        KeyCode::Char(']') => {
            view.tier = view.tier.next();
            view.reset();
        }
        KeyCode::Up => match view.focus {
            HeapFocus::Buckets => {
                view.bucket_selected = view.bucket_selected.saturating_sub(1);
                view.reset_hotspot();
            }
            HeapFocus::Hotspots => {
                view.hotspot_selected = view.hotspot_selected.saturating_sub(1);
                view.stack_scroll = 0;
            }
        },
        KeyCode::Down => match view.focus {
            HeapFocus::Buckets => {
                let count = tier.map_or(0, |tier| tier.buckets.len());
                view.bucket_selected = advance_selection(view.bucket_selected, count);
                view.reset_hotspot();
            }
            HeapFocus::Hotspots => {
                let count = bucket.map_or(0, |bucket| bucket.hotspots.len());
                view.hotspot_selected = advance_selection(view.hotspot_selected, count);
                view.stack_scroll = 0;
            }
        },
        KeyCode::Enter => view.focus = HeapFocus::Hotspots,
        KeyCode::Backspace => {
            if view.focus == HeapFocus::Buckets {
                return false;
            }
            view.focus = HeapFocus::Buckets;
        }
        KeyCode::PageUp => view.stack_scroll = view.stack_scroll.saturating_sub(1),
        KeyCode::PageDown => view.stack_scroll = view.stack_scroll.saturating_add(1),
        KeyCode::Char('f') => {
            view.stack_filter = view.stack_filter.toggle();
            view.stack_scroll = 0;
        }
        _ => return native_handled,
    }
    true
}

fn handle_primitive_key(code: KeyCode, view: &mut PrimitiveViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let total = snapshot.map_or(0, |snapshot| super::primitive_ui::total(snapshot, *view));
    if matches!(code, KeyCode::Home | KeyCode::End) {
        match view.focus {
            PrimitiveFocus::Types => {
                super::grid::navigate(code, &mut view.primitive_selected, total);
                view.reset_operations();
            }
            PrimitiveFocus::Operations => {
                super::grid::navigate(code, &mut view.operation_selected, total);
                view.reset_hotspots();
            }
            PrimitiveFocus::Hotspots => {
                super::grid::navigate(code, &mut view.hotspot_selected, total);
                view.stack_scroll = 0;
            }
        }
        return true;
    }
    match code {
        KeyCode::Up => match view.focus {
            PrimitiveFocus::Types => {
                view.primitive_selected = view.primitive_selected.saturating_sub(1);
                view.reset_operations();
            }
            PrimitiveFocus::Operations => {
                view.operation_selected = view.operation_selected.saturating_sub(1);
                view.reset_hotspots();
            }
            PrimitiveFocus::Hotspots => {
                view.hotspot_selected = view.hotspot_selected.saturating_sub(1);
                view.stack_scroll = 0;
            }
        },
        KeyCode::Down => match view.focus {
            PrimitiveFocus::Types => {
                view.primitive_selected = advance_selection(view.primitive_selected, total);
                view.reset_operations();
            }
            PrimitiveFocus::Operations => {
                view.operation_selected = advance_selection(view.operation_selected, total);
                view.reset_hotspots();
            }
            PrimitiveFocus::Hotspots => {
                view.hotspot_selected = advance_selection(view.hotspot_selected, total);
                view.stack_scroll = 0;
            }
        },
        KeyCode::Enter => {
            view.focus = match view.focus {
                PrimitiveFocus::Types => PrimitiveFocus::Operations,
                PrimitiveFocus::Operations | PrimitiveFocus::Hotspots => PrimitiveFocus::Hotspots,
            };
        }
        KeyCode::Backspace => {
            view.focus = match view.focus {
                PrimitiveFocus::Types => return false,
                PrimitiveFocus::Operations => PrimitiveFocus::Types,
                PrimitiveFocus::Hotspots => PrimitiveFocus::Operations,
            };
        }
        KeyCode::PageUp => view.stack_scroll = view.stack_scroll.saturating_sub(1),
        KeyCode::PageDown => view.stack_scroll = view.stack_scroll.saturating_add(1),
        KeyCode::Char('[' | ']') => {
            let forward = code == KeyCode::Char(']');
            match view.focus {
                PrimitiveFocus::Types => {
                    view.type_sort = cycle(
                        view.type_sort,
                        &[
                            PrimitiveTypeSort::Type,
                            PrimitiveTypeSort::Events,
                            PrimitiveTypeSort::Objects,
                            PrimitiveTypeSort::Contentions,
                        ],
                        forward,
                    );
                    view.primitive_selected = 0;
                    view.reset_operations();
                }
                PrimitiveFocus::Operations => {
                    view.sort = if forward { view.sort.next() } else { view.sort.previous() };
                    view.reset_operations();
                }
                PrimitiveFocus::Hotspots => {
                    view.hotspot_sort = cycle(
                        view.hotspot_sort,
                        &[PrimitiveHotspotSort::Events, PrimitiveHotspotSort::Location],
                        forward,
                    );
                    view.reset_hotspots();
                }
            }
        }
        KeyCode::Char('r') => match view.focus {
            PrimitiveFocus::Types => {
                view.type_descending = !view.type_descending;
                view.primitive_selected = 0;
                view.reset_operations();
            }
            PrimitiveFocus::Operations => {
                view.descending = !view.descending;
                view.reset_operations();
            }
            PrimitiveFocus::Hotspots => {
                view.hotspot_descending = !view.hotspot_descending;
                view.reset_hotspots();
            }
        },
        KeyCode::Char('f') => {
            view.stack_filter = view.stack_filter.toggle();
            view.stack_scroll = 0;
        }
        _ => return false,
    }
    true
}

fn handle_thread_key(code: KeyCode, view: &mut ThreadViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let count = snapshot.map_or(0, |snapshot| super::thread_ui::total(snapshot, view.focus));
    match code {
        KeyCode::Enter => {
            view.focus = match view.focus {
                ThreadFocus::Threads => ThreadFocus::Operations,
                ThreadFocus::Operations => ThreadFocus::Participants,
                ThreadFocus::Participants | ThreadFocus::Objects => ThreadFocus::Objects,
            };
        }
        KeyCode::Backspace => {
            view.focus = match view.focus {
                ThreadFocus::Threads => return false,
                ThreadFocus::Operations => ThreadFocus::Threads,
                ThreadFocus::Participants => ThreadFocus::Operations,
                ThreadFocus::Objects => ThreadFocus::Participants,
            };
        }
        KeyCode::PageUp => view.stack_scroll = view.stack_scroll.saturating_sub(1),
        KeyCode::PageDown => view.stack_scroll = view.stack_scroll.saturating_add(1),
        KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
            let selected = match view.focus {
                ThreadFocus::Threads => &mut view.thread_selected,
                ThreadFocus::Operations => &mut view.operation_selected,
                ThreadFocus::Participants => &mut view.participant_selected,
                ThreadFocus::Objects => &mut view.object_selected,
            };
            super::grid::navigate(code, selected, count);
            match view.focus {
                ThreadFocus::Threads => view.reset_operation(),
                ThreadFocus::Operations => view.reset_participant(),
                ThreadFocus::Participants => view.reset_object(),
                ThreadFocus::Objects => view.stack_scroll = 0,
            }
        }
        KeyCode::Char('f') => {
            view.stack_filter = view.stack_filter.toggle();
            view.stack_scroll = 0;
        }
        KeyCode::Char('[' | ']') => {
            let forward = code == KeyCode::Char(']');
            match view.focus {
                ThreadFocus::Threads => {
                    view.thread_sort = cycle(
                        view.thread_sort,
                        &[
                            ThreadListSort::Id,
                            ThreadListSort::Name,
                            ThreadListSort::Retained,
                            ThreadListSort::Overwritten,
                        ],
                        forward,
                    );
                    view.thread_selected = 0;
                    view.reset_operation();
                }
                ThreadFocus::Operations => {
                    view.operation_sort = cycle(
                        view.operation_sort,
                        &[
                            ThreadOperationSort::Operation,
                            ThreadOperationSort::Events,
                            ThreadOperationSort::Objects,
                            ThreadOperationSort::Threads,
                        ],
                        forward,
                    );
                    view.reset_operation();
                }
                ThreadFocus::Participants => {
                    view.participant_sort = cycle(
                        view.participant_sort,
                        &[
                            ThreadParticipantSort::Id,
                            ThreadParticipantSort::Name,
                            ThreadParticipantSort::Objects,
                            ThreadParticipantSort::Events,
                        ],
                        forward,
                    );
                    view.reset_participant();
                }
                ThreadFocus::Objects => {
                    view.object_sort = cycle(
                        view.object_sort,
                        &[
                            ThreadObjectSort::Object,
                            ThreadObjectSort::Own,
                            ThreadObjectSort::Related,
                            ThreadObjectSort::Total,
                        ],
                        forward,
                    );
                    view.reset_object();
                }
            }
        }
        KeyCode::Char('r') => {
            match view.focus {
                ThreadFocus::Threads => view.thread_descending = !view.thread_descending,
                ThreadFocus::Operations => view.operation_descending = !view.operation_descending,
                ThreadFocus::Participants => view.participant_descending = !view.participant_descending,
                ThreadFocus::Objects => view.object_descending = !view.object_descending,
            }
            match view.focus {
                ThreadFocus::Threads => {
                    view.thread_selected = 0;
                    view.reset_operation();
                }
                ThreadFocus::Operations => view.reset_operation(),
                ThreadFocus::Participants => view.reset_participant(),
                ThreadFocus::Objects => view.reset_object(),
            }
        }
        _ => return false,
    }
    true
}

#[expect(
    clippy::too_many_lines,
    reason = "one key dispatcher keeps dependent runtime selections and drilldown resets atomic"
)]
fn handle_runtime_key(code: KeyCode, view: &mut RuntimeViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let runtime_count = snapshot.map_or(0, super::runtime_model_ui::runtime_count);
    let count = snapshot.map_or(0, |snapshot| super::runtime_model_ui::total(snapshot, *view, view.section));
    match code {
        KeyCode::Char('[') if runtime_count > 1 => {
            view.runtime_selected = view.runtime_selected.saturating_sub(1);
            reset_runtime_selections(view);
        }
        KeyCode::Char(']') if runtime_count > 1 => {
            view.runtime_selected = advance_selection(view.runtime_selected, runtime_count);
            reset_runtime_selections(view);
        }
        KeyCode::Char('{' | '}') => {
            cycle_runtime_sort(view, code == KeyCode::Char('}'));
        }
        KeyCode::Char('r') => {
            toggle_runtime_sort_direction(view);
        }
        KeyCode::Char('a') => {
            view.focus = RuntimeWorkersFocus::Asynchronous;
            reset_runtime_group_selection(view);
        }
        KeyCode::Char('b') => {
            view.focus = RuntimeWorkersFocus::Blocking;
            reset_runtime_group_selection(view);
        }
        KeyCode::Enter => {
            view.activity_scroll = 0;
            view.section = match view.section {
                RuntimeSectionFocus::Workers => RuntimeSectionFocus::TaskTypes,
                RuntimeSectionFocus::TaskTypes => {
                    view.task_selected = 0;
                    view.selected_poll = None;
                    view.group_selected_explicitly = count != 0;
                    view.task_selected_explicitly = false;
                    view.detail_mode = RuntimeDetailMode::Group;
                    RuntimeSectionFocus::GroupTasks
                }
                RuntimeSectionFocus::GroupTasks => {
                    if count == 0 {
                        return true;
                    }
                    view.task_selected_explicitly = true;
                    view.selected_poll = None;
                    view.detail_mode = RuntimeDetailMode::Task;
                    RuntimeSectionFocus::GroupTasks
                }
            };
        }
        KeyCode::Backspace => {
            view.section = match view.section {
                RuntimeSectionFocus::Workers => return false,
                RuntimeSectionFocus::TaskTypes => RuntimeSectionFocus::Workers,
                RuntimeSectionFocus::GroupTasks => RuntimeSectionFocus::TaskTypes,
            };
        }
        KeyCode::Up => {
            view.activity_scroll = 0;
            let group_tasks = view.section == RuntimeSectionFocus::GroupTasks;
            {
                let selected = runtime_selection(view);
                *selected = selected.saturating_sub(1);
            }
            if group_tasks {
                view.task_selected_explicitly = true;
                view.selected_poll = None;
                view.detail_mode = RuntimeDetailMode::Task;
            } else if view.section == RuntimeSectionFocus::TaskTypes {
                view.group_selected_explicitly = count != 0;
                view.task_selected_explicitly = false;
                view.detail_mode = RuntimeDetailMode::Group;
            } else if view.section == RuntimeSectionFocus::Workers {
                reset_runtime_group_selection(view);
            }
        }
        KeyCode::Down => {
            view.activity_scroll = 0;
            let group_tasks = view.section == RuntimeSectionFocus::GroupTasks;
            {
                let selected = runtime_selection(view);
                *selected = advance_selection(*selected, count);
            }
            if group_tasks && count != 0 {
                view.task_selected_explicitly = true;
                view.selected_poll = None;
                view.detail_mode = RuntimeDetailMode::Task;
            } else if view.section == RuntimeSectionFocus::TaskTypes {
                view.group_selected_explicitly = count != 0;
                view.task_selected_explicitly = false;
                view.detail_mode = RuntimeDetailMode::Group;
            } else if view.section == RuntimeSectionFocus::Workers {
                reset_runtime_group_selection(view);
            }
        }
        KeyCode::Home => {
            view.activity_scroll = 0;
            *runtime_selection(view) = 0;
            if view.section == RuntimeSectionFocus::TaskTypes {
                view.group_selected_explicitly = count != 0;
                view.task_selected_explicitly = false;
                view.detail_mode = RuntimeDetailMode::Group;
            } else if view.section == RuntimeSectionFocus::Workers {
                reset_runtime_group_selection(view);
            }
        }
        KeyCode::End => {
            view.activity_scroll = 0;
            *runtime_selection(view) = count.saturating_sub(1);
            if view.section == RuntimeSectionFocus::TaskTypes {
                view.group_selected_explicitly = count != 0;
                view.task_selected_explicitly = false;
                view.detail_mode = RuntimeDetailMode::Group;
            } else if view.section == RuntimeSectionFocus::Workers {
                reset_runtime_group_selection(view);
            }
        }
        KeyCode::PageUp => view.activity_scroll = view.activity_scroll.saturating_sub(5),
        KeyCode::PageDown => view.activity_scroll = view.activity_scroll.saturating_add(5).min(usize::from(u16::MAX)),
        KeyCode::Char('t') if view.detail_mode != RuntimeDetailMode::Task && view.focus == RuntimeWorkersFocus::Blocking => {
            view.group_histogram = view.group_histogram.toggle();
        }
        _ => return false,
    }
    true
}

fn reset_runtime_selections(view: &mut RuntimeViewState) {
    view.section = RuntimeSectionFocus::Workers;
    view.asynchronous_selected = 0;
    view.blocking_selected = 0;
    view.asynchronous_task_selected = 0;
    view.blocking_task_selected = 0;
    view.group_selected_explicitly = false;
    view.task_selected = 0;
    view.task_selected_explicitly = false;
    view.selected_poll = None;
    view.activity_scroll = 0;
    view.events.reset();
}

fn reset_runtime_group_selection(view: &mut RuntimeViewState) {
    view.asynchronous_task_selected = 0;
    view.blocking_task_selected = 0;
    view.group_selected_explicitly = false;
    view.task_selected = 0;
    view.task_selected_explicitly = false;
    view.selected_poll = None;
    view.detail_mode = RuntimeDetailMode::Group;
    view.events.reset();
}

fn runtime_selection(view: &mut RuntimeViewState) -> &mut usize {
    match (view.focus, view.section) {
        (RuntimeWorkersFocus::Asynchronous, RuntimeSectionFocus::Workers) => &mut view.asynchronous_selected,
        (RuntimeWorkersFocus::Blocking, RuntimeSectionFocus::Workers) => &mut view.blocking_selected,
        (RuntimeWorkersFocus::Asynchronous, RuntimeSectionFocus::TaskTypes) => &mut view.asynchronous_task_selected,
        (RuntimeWorkersFocus::Blocking, RuntimeSectionFocus::TaskTypes) => &mut view.blocking_task_selected,
        (_, RuntimeSectionFocus::GroupTasks) => &mut view.task_selected,
    }
}

fn cycle_runtime_sort(view: &mut RuntimeViewState, forward: bool) {
    match view.section {
        RuntimeSectionFocus::Workers => {
            let current = if view.focus == RuntimeWorkersFocus::Asynchronous {
                &mut view.asynchronous_worker_sort
            } else {
                &mut view.blocking_worker_sort
            };
            *current = cycle(
                *current,
                &[
                    RuntimeWorkerSort::WorkerId,
                    RuntimeWorkerSort::State,
                    RuntimeWorkerSort::Types,
                    RuntimeWorkerSort::Tasks,
                    RuntimeWorkerSort::Polls,
                    RuntimeWorkerSort::Parks,
                    RuntimeWorkerSort::Unparks,
                    RuntimeWorkerSort::MedianPoll,
                    RuntimeWorkerSort::MaxPoll,
                    RuntimeWorkerSort::AverageScheduling,
                    RuntimeWorkerSort::MaximumScheduling,
                    RuntimeWorkerSort::Runs,
                    RuntimeWorkerSort::Succeeded,
                    RuntimeWorkerSort::Canceled,
                    RuntimeWorkerSort::Panicked,
                    RuntimeWorkerSort::AverageQueue,
                    RuntimeWorkerSort::MaximumQueue,
                    RuntimeWorkerSort::AverageExecution,
                    RuntimeWorkerSort::MaximumExecution,
                ],
                forward,
            );
        }
        RuntimeSectionFocus::TaskTypes => {
            view.task_type_sort = cycle(
                view.task_type_sort,
                &[
                    RuntimeTaskTypeSort::SpawnedAt,
                    RuntimeTaskTypeSort::BodySize,
                    RuntimeTaskTypeSort::Total,
                    RuntimeTaskTypeSort::Live,
                    RuntimeTaskTypeSort::PollsOrRuns,
                    RuntimeTaskTypeSort::AverageReadyOrQueue,
                    RuntimeTaskTypeSort::MaximumReadyOrQueue,
                    RuntimeTaskTypeSort::AverageDuration,
                    RuntimeTaskTypeSort::MaximumDuration,
                ],
                forward,
            );
        }
        RuntimeSectionFocus::GroupTasks => {
            view.task_sort = cycle(
                view.task_sort,
                &[
                    RuntimeTaskRowSort::Task,
                    RuntimeTaskRowSort::State,
                    RuntimeTaskRowSort::Spawn,
                    RuntimeTaskRowSort::Operations,
                    RuntimeTaskRowSort::Polls,
                    RuntimeTaskRowSort::MaximumPoll,
                    RuntimeTaskRowSort::Queue,
                    RuntimeTaskRowSort::Execution,
                ],
                forward,
            );
        }
    }
    *runtime_selection(view) = 0;
    view.activity_scroll = 0;
    view.selected_poll = None;
}

fn toggle_runtime_sort_direction(view: &mut RuntimeViewState) {
    match view.section {
        RuntimeSectionFocus::Workers if view.focus == RuntimeWorkersFocus::Asynchronous => {
            view.asynchronous_worker_descending = !view.asynchronous_worker_descending;
        }
        RuntimeSectionFocus::Workers => {
            view.blocking_worker_descending = !view.blocking_worker_descending;
        }
        RuntimeSectionFocus::TaskTypes => {
            view.task_type_sort_descending = !view.task_type_sort_descending;
        }
        RuntimeSectionFocus::GroupTasks => {
            view.task_sort_descending = !view.task_sort_descending;
        }
    }
    *runtime_selection(view) = 0;
    view.activity_scroll = 0;
    view.selected_poll = None;
}

pub(super) fn sorted_task_poll_orders(task: &super::data::RuntimeTaskSummary, view: RuntimeViewState) -> Vec<usize> {
    let mut polls = task.metrics.poll_executions.iter().enumerate().collect::<Vec<_>>();
    polls.sort_unstable_by(|(left_order, left), (right_order, right)| {
        let ordering = match view.poll_sort {
            TaskPollSort::Order => left_order.cmp(right_order),
            TaskPollSort::Duration => left
                .interval
                .end
                .saturating_sub(left.interval.start)
                .cmp(&right.interval.end.saturating_sub(right.interval.start)),
            TaskPollSort::SchedulingDelay => match (left.scheduling_delay_nanos, right.scheduling_delay_nanos) {
                (Some(left), Some(right)) => left.cmp(&right),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            },
        };
        let ordering = if view.poll_descending { ordering.reverse() } else { ordering };
        ordering.then_with(|| left_order.cmp(right_order))
    });
    polls.into_iter().map(|(order, _)| order).collect()
}

fn handle_runtime_task_key(code: KeyCode, view: &mut RuntimeViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    if code == KeyCode::Char('g') && view.group_selected_explicitly {
        view.detail_mode = RuntimeDetailMode::Group;
        if view.focus == RuntimeWorkersFocus::Blocking {
            view.group_histogram = view.group_histogram.toggle();
        }
        view.activity_scroll = 0;
        return true;
    }
    if view.detail_mode == RuntimeDetailMode::Events {
        if code == KeyCode::Backspace && view.events.focus == TaskEventsFocus::Operations {
            view.detail_mode = RuntimeDetailMode::Task;
            return true;
        }
        return snapshot.is_some_and(|snapshot| super::task_events_model_ui::handle_key(code, &mut view.events, snapshot));
    }
    // Group scrolling does not need task details or formatted event histories.
    let task = if view.detail_mode == RuntimeDetailMode::Group && code != KeyCode::Char('e') {
        None
    } else {
        snapshot.and_then(|snapshot| super::runtime_model_ui::detail_task(snapshot, *view))
    };
    let task = task.as_ref().map(|detail| &detail.task);
    if view.detail_mode == RuntimeDetailMode::Group && !view.group_selected_explicitly {
        return false;
    }
    if view.detail_mode == RuntimeDetailMode::Polls
        && let Some(task) = task
        && handle_task_polls_key(code, view, task)
    {
        return true;
    }
    if task.is_none() && view.detail_mode != RuntimeDetailMode::Group {
        return false;
    }
    match code {
        KeyCode::Char('t') if view.detail_mode == RuntimeDetailMode::Group && view.focus == RuntimeWorkersFocus::Blocking => {
            view.group_histogram = view.group_histogram.toggle();
        }
        KeyCode::Char('e') if task.is_some() => {
            view.detail_mode = RuntimeDetailMode::Events;
            view.events.reset();
        }
        KeyCode::Left => view.activity_scroll = view.activity_scroll.saturating_sub(1),
        KeyCode::Right => view.activity_scroll = view.activity_scroll.saturating_add(1).min(usize::from(u16::MAX)),
        KeyCode::PageUp => view.activity_scroll = view.activity_scroll.saturating_sub(5),
        KeyCode::PageDown => view.activity_scroll = view.activity_scroll.saturating_add(5).min(usize::from(u16::MAX)),
        _ => return false,
    }
    true
}

fn handle_task_polls_key(code: KeyCode, view: &mut RuntimeViewState, task: &super::data::RuntimeTaskSummary) -> bool {
    if code == KeyCode::Backspace {
        view.selected_poll = None;
        view.detail_mode = RuntimeDetailMode::Task;
        return true;
    }
    let orders = sorted_task_poll_orders(task, *view);
    if orders.is_empty() {
        return false;
    }
    if matches!(code, KeyCode::Char('[' | ']')) {
        view.poll_sort = cycle(
            view.poll_sort,
            &[TaskPollSort::Order, TaskPollSort::Duration, TaskPollSort::SchedulingDelay],
            code == KeyCode::Char(']'),
        );
        view.poll_descending = false;
        view.selected_poll = None;
        view.events.reset();
        return true;
    }
    if code == KeyCode::Char('r') {
        view.poll_descending = !view.poll_descending;
        view.selected_poll = None;
        view.events.reset();
        return true;
    }
    let selected = view
        .selected_poll(task.runtime_id, task.task_id)
        .and_then(|selected| orders.iter().position(|order| *order == selected));
    let position = match code {
        KeyCode::Up => selected.unwrap_or(0).saturating_sub(1),
        KeyCode::Down => selected.map_or(0, |selected| advance_selection(selected, orders.len())),
        KeyCode::PageUp => selected.unwrap_or(0).saturating_sub(super::grid::PAGE_SIZE),
        KeyCode::PageDown => selected.unwrap_or(0).saturating_add(super::grid::PAGE_SIZE).min(orders.len() - 1),
        KeyCode::Home => 0,
        KeyCode::End => orders.len() - 1,
        _ => return false,
    };
    view.selected_poll = Some((task.runtime_id, task.task_id, orders[position]));
    view.events.reset();
    true
}

fn handle_io_key(code: KeyCode, view: &mut IoViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let selected = match view.focus {
        IoFocus::Resources => &mut view.resource_selected,
        IoFocus::Operations => &mut view.operation_selected,
    };
    let count = snapshot.map_or(0, |snapshot| super::io_ui::total(snapshot, view.focus));
    if super::grid::navigate(code, selected, count) {
        if view.focus == IoFocus::Resources {
            view.operation_selected = 0;
        }
        return true;
    }
    match code {
        KeyCode::Enter => view.focus = IoFocus::Operations,
        KeyCode::Backspace => {
            if view.focus == IoFocus::Resources {
                return false;
            }
            view.focus = IoFocus::Resources;
        }
        KeyCode::Char('[' | ']') => {
            let forward = code == KeyCode::Char(']');
            match view.focus {
                IoFocus::Resources => {
                    view.resource_sort = cycle(
                        view.resource_sort,
                        &[
                            IoResourceSort::Resource,
                            IoResourceSort::Kind,
                            IoResourceSort::Reads,
                            IoResourceSort::Writes,
                            IoResourceSort::Requested,
                            IoResourceSort::Completed,
                            IoResourceSort::Errors,
                        ],
                        forward,
                    );
                    view.resource_selected = 0;
                    view.operation_selected = 0;
                }
                IoFocus::Operations => {
                    view.operation_sort = cycle(
                        view.operation_sort,
                        &[
                            IoOperationSort::Operation,
                            IoOperationSort::Type,
                            IoOperationSort::Outcome,
                            IoOperationSort::Thread,
                            IoOperationSort::Requested,
                            IoOperationSort::Completed,
                            IoOperationSort::Duration,
                        ],
                        forward,
                    );
                    view.operation_selected = 0;
                }
            }
        }
        KeyCode::Char('r') => match view.focus {
            IoFocus::Resources => {
                view.resource_descending = !view.resource_descending;
                view.resource_selected = 0;
                view.operation_selected = 0;
            }
            IoFocus::Operations => {
                view.operation_descending = !view.operation_descending;
                view.operation_selected = 0;
            }
        },
        _ => return false,
    }
    true
}

fn handle_cache_key(code: KeyCode, view: &mut CacheViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let selected = match view.focus {
        CacheFocus::Tiers => &mut view.tier_selected,
        CacheFocus::Operations => &mut view.operation_selected,
    };
    let count = snapshot.map_or(0, |snapshot| super::cache_ui::total(snapshot, view.focus));
    if super::grid::navigate(code, selected, count) {
        if view.focus == CacheFocus::Tiers {
            view.operation_selected = 0;
        }
        return true;
    }
    match code {
        KeyCode::Enter => view.focus = CacheFocus::Operations,
        KeyCode::Backspace => {
            if view.focus == CacheFocus::Tiers {
                return false;
            }
            view.focus = CacheFocus::Tiers;
        }
        KeyCode::Char('[' | ']') => {
            let forward = code == KeyCode::Char(']');
            match view.focus {
                CacheFocus::Tiers => {
                    view.tier_sort = cycle(
                        view.tier_sort,
                        &[
                            CacheTierSort::Identity,
                            CacheTierSort::Role,
                            CacheTierSort::Events,
                            CacheTierSort::Hits,
                            CacheTierSort::Misses,
                            CacheTierSort::Errors,
                            CacheTierSort::HitRate,
                        ],
                        forward,
                    );
                    view.tier_selected = 0;
                    view.operation_selected = 0;
                }
                CacheFocus::Operations => {
                    view.operation_sort = cycle(
                        view.operation_sort,
                        &[CacheOperationSort::Outcome, CacheOperationSort::Events],
                        forward,
                    );
                    view.operation_selected = 0;
                }
            }
        }
        KeyCode::Char('r') => match view.focus {
            CacheFocus::Tiers => {
                view.tier_descending = !view.tier_descending;
                view.tier_selected = 0;
                view.operation_selected = 0;
            }
            CacheFocus::Operations => {
                view.operation_descending = !view.operation_descending;
                view.operation_selected = 0;
            }
        },
        _ => return false,
    }
    true
}

fn handle_hotspot_key(code: KeyCode, view: &mut HotspotViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let count = snapshot.map_or(0, |snapshot| snapshot.hotspots().map_or(0, |report| report.findings.len()));
    if super::grid::navigate(code, &mut view.selected, count) {
        return true;
    }
    match code {
        KeyCode::Char('[') => {
            view.sort = view.sort.previous();
            view.selected = 0;
        }
        KeyCode::Char(']') => {
            view.sort = view.sort.next();
            view.selected = 0;
        }
        KeyCode::Char('r') => {
            view.descending = !view.descending;
            view.selected = 0;
        }
        _ => return false,
    }
    true
}

#[cfg_attr(coverage_nightly, coverage(off))]
// #[gamma::skip(fn_value.err_default, tag = "timeout", reason = "November 6 campaign 539dc359dfa6: replacing capture with Err(Default::default()) exceeded the timeout")]
fn capture_connected_snapshot(
    io: &MonitorIo,
    descriptor: &MonitorDescriptor,
    mode: CaptureMode,
    progress: &Sender<CaptureMessage>,
) -> Result<CaptureOutcome, String> {
    report_capture_step(progress, CaptureStep::Capture)?;
    let captured = match mode {
        CaptureMode::Continue => capture_snapshot(io, descriptor, SnapshotOptions::default()),
        CaptureMode::Stop => {
            let result = capture_snapshot_and_stop(io, descriptor);
            // Cleanup can succeed even when subsequent source capture/encoding fails.
            // Always reconcile, including after a lost response or remote error.
            let recording = handshake(io, descriptor).map_err(|error| error.to_string());
            progress
                .send(CaptureMessage::Recording(recording))
                .map_err(|_send_error| "snapshot progress receiver closed".to_owned())?;
            result
        }
    };
    let bytes = captured.map_err(|error| error.to_string())?;
    report_capture_step(progress, CaptureStep::Decode)?;
    let decoded = seismograph::snapshot::decode(&bytes).map_err(|error| format!("invalid Seismograph snapshot: {error}"))?;
    let mut snapshot = super::snapshot::prepare(decoded)?;
    snapshot.captured_at = Some(io.system_time());
    snapshot.captured_instant = Some(io.instant());
    let mut status = snapshot.heap_error.clone().unwrap_or_else(|| match mode {
        CaptureMode::Continue => "Captured; server buffers and recording policy preserved".into(),
        CaptureMode::Stop => "Captured; recording stopped and server ring buffers deallocated".into(),
    });
    report_capture_step(progress, CaptureStep::Save)?;
    if let Err(error) = save_snapshot(io, descriptor, &bytes) {
        status = error.to_string();
    }
    Ok(CaptureOutcome { snapshot, status })
}

fn report_capture_step(progress: &Sender<CaptureMessage>, step: CaptureStep) -> Result<(), String> {
    progress
        .send(CaptureMessage::Progress(step))
        .map_err(|_send_error| "snapshot progress receiver closed".to_owned())
}

pub(super) fn format_sampling_percentage(sampling_one_in: u32) -> String {
    let percentage = 100.0 / f64::from(sampling_one_in.max(1));
    let precision = if percentage >= 10.0 {
        1
    } else if percentage >= 1.0 {
        2
    } else if percentage >= 0.1 {
        3
    } else if percentage >= 0.01 {
        4
    } else {
        6
    };
    let formatted = format!("{percentage:.precision$}");
    format!("{}%", formatted.trim_end_matches('0').trim_end_matches('.'))
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    #[test]
    fn gamma_survivor_sampling_percentage_uses_precision_for_each_scale() {
        for (sampling, expected) in [
            (0, "100%"),
            (1, "100%"),
            (3, "33.3%"),
            (9, "11.1%"),
            (11, "9.09%"),
            (99, "1.01%"),
            (101, "0.99%"),
            (123, "0.813%"),
            (143, "0.699%"),
            (999, "0.1%"),
            (1001, "0.0999%"),
            (1234, "0.081%"),
            (9999, "0.01%"),
            (10001, "0.009999%"),
            (1_000_000, "0.0001%"),
        ] {
            assert_eq!(format_sampling_percentage(sampling), expected, "{sampling}");
        }
    }

    #[test]
    fn runtime_keys_switch_worker_category_and_section() {
        let mut view = RuntimeViewState::new();
        assert!(handle_runtime_key(KeyCode::Char('b'), &mut view, None));
        assert_eq!(view.focus, RuntimeWorkersFocus::Blocking);
        assert!(handle_runtime_key(KeyCode::Enter, &mut view, None));
        assert_eq!(view.section, RuntimeSectionFocus::TaskTypes);
        assert!(handle_runtime_key(KeyCode::Char('a'), &mut view, None));
        assert_eq!(view.focus, RuntimeWorkersFocus::Asynchronous);
        assert!(handle_runtime_key(KeyCode::Enter, &mut view, None));
        assert_eq!(view.section, RuntimeSectionFocus::GroupTasks);
        assert!(handle_runtime_key(KeyCode::Backspace, &mut view, None));
        assert_eq!(view.section, RuntimeSectionFocus::TaskTypes);
        assert!(!handle_runtime_key(KeyCode::Char('x'), &mut view, None));
    }

    #[test]
    fn gamma_survivor_top_level_keys_respect_read_only_and_pending_capture() {
        let (io, control) = MonitorIo::new_mocked();
        let mut app = App::with_io(io);
        app.screen = Screen::Offline {
            path: "offline.seismograph".into(),
            tab: MonitorTab::Info,
            snapshot: None,
        };
        let mode = app.capture_mode;
        for code in ['s', 'c', 'd', 'C'] {
            assert!(!app.handle_key(KeyCode::Char(code)));
            assert_eq!(app.capture_mode, mode);
            assert!(app.capture_receiver.is_none());
            assert!(app.recording_configuration_popup.is_none());
        }
        app.screen = Screen::Browse;
        app.selected = 3;
        assert!(!app.handle_key(KeyCode::Up));
        assert_eq!(app.selected, 2);
        app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
        assert!(!app.handle_key(KeyCode::Up));
        app.recording_configuration_popup = None;
        let (_sender, receiver) = unbounded();
        app.capture_receiver = Some(receiver);
        assert!(!app.handle_key(KeyCode::Char('s')));
        assert!(app.capture_receiver.is_some());
        let owner = seismograph_protocol::monitor::MonitorOwner::WindowsSid("S-1-5-21-1-2-3-1001".into());
        let instance_id = seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]);
        app.screen = Screen::Connected {
            descriptor: MonitorDescriptor {
                name: "worker".into(),
                instance: None,
                process_id: 42,
                instance_id,
                endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                    std::path::Path::new(r"C:\registry"),
                    &owner,
                    42,
                    instance_id,
                ),
                owner,
            },
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Info,
            snapshot: None,
        };
        app.capture_receiver = None;
        let next = app.capture_mode.next();
        assert!(!app.handle_key(KeyCode::Char('d')));
        assert_eq!(app.capture_mode, next);
        assert!(app.status.starts_with(next.label()));
        assert_eq!(control.operations(), [seismograph_protocol::io::IoOperation::Instant]);
    }

    #[test]
    fn gamma_survivor_nested_navigation_resets_only_dependent_selection() {
        let mut primitive = PrimitiveViewState {
            primitive_selected: 3,
            operation_selected: 4,
            hotspot_selected: 5,
            stack_scroll: 6,
            ..PrimitiveViewState::new()
        };
        handle_primitive_key(KeyCode::Up, &mut primitive, None);
        assert_eq!(
            (
                primitive.primitive_selected,
                primitive.operation_selected,
                primitive.hotspot_selected,
                primitive.stack_scroll
            ),
            (2, 0, 0, 0)
        );
        primitive.focus = PrimitiveFocus::Operations;
        primitive.operation_selected = 3;
        primitive.hotspot_selected = 4;
        primitive.stack_scroll = 6;
        handle_primitive_key(KeyCode::Up, &mut primitive, None);
        assert_eq!(
            (primitive.operation_selected, primitive.hotspot_selected, primitive.stack_scroll),
            (2, 0, 0)
        );
        primitive.focus = PrimitiveFocus::Hotspots;
        primitive.hotspot_selected = 3;
        primitive.stack_scroll = 6;
        handle_primitive_key(KeyCode::Up, &mut primitive, None);
        assert_eq!((primitive.hotspot_selected, primitive.stack_scroll), (2, 0));
        let mut thread = ThreadViewState {
            thread_selected: 3,
            operation_selected: 4,
            participant_selected: 5,
            object_selected: 6,
            stack_scroll: 7,
            ..ThreadViewState::new()
        };
        handle_thread_key(KeyCode::Up, &mut thread, None);
        assert_eq!(
            (
                thread.thread_selected,
                thread.operation_selected,
                thread.participant_selected,
                thread.object_selected,
                thread.stack_scroll
            ),
            (2, 0, 0, 0, 0)
        );
        thread.focus = ThreadFocus::Operations;
        thread.operation_selected = 3;
        thread.participant_selected = 4;
        thread.object_selected = 5;
        thread.stack_scroll = 6;
        handle_thread_key(KeyCode::Up, &mut thread, None);
        assert_eq!(
            (
                thread.operation_selected,
                thread.participant_selected,
                thread.object_selected,
                thread.stack_scroll
            ),
            (2, 0, 0, 0)
        );
        thread.focus = ThreadFocus::Participants;
        thread.participant_selected = 3;
        thread.object_selected = 4;
        thread.stack_scroll = 5;
        handle_thread_key(KeyCode::Up, &mut thread, None);
        assert_eq!(
            (thread.participant_selected, thread.object_selected, thread.stack_scroll),
            (2, 0, 0)
        );
        assert!(handle_thread_key(KeyCode::Enter, &mut thread, None));
        assert_eq!(thread.focus, ThreadFocus::Objects);
        thread.focus = ThreadFocus::Objects;
        thread.stack_scroll = 3;
        handle_thread_key(KeyCode::PageUp, &mut thread, None);
        assert_eq!(thread.stack_scroll, 2);
        let mut allocation = AllocationViewState {
            selected: 3,
            stack_scroll: 4,
            ..AllocationViewState::new()
        };
        handle_allocation_key(KeyCode::Up, &mut allocation, None);
        assert_eq!((allocation.selected, allocation.stack_scroll), (2, 0));
    }

    fn populated_navigation_fixture() -> (crate::allocator_view::Snapshot, CapturedSnapshot) {
        use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
        use seismograph::recorder::thread::ThreadId;
        use seismograph_rallocator::callers::{Callers, CallersFields, EventFields};
        let decoded = seismograph::snapshot::DecodedSnapshot {
            capture_duration_nanos: 0,
            sources: Vec::new(),
            symbols: Vec::new(),
            events: Events {
                events: (1..=4)
                    .map(|id| Event {
                        thread_id: ThreadId::new(id),
                        sequence: EventSequence::new(1),
                        timestamp: EventTimestamp::from_ticks(id),
                        kind: EventKind::ArcDeref,
                        payload: EventPayload::Object(ObjectId::new(42)),
                        call_stack: vec![Address::new(id)],
                    })
                    .collect(),
                ..Events::default()
            },
        };
        let mut source = crate::allocator_view::Snapshot::event_only();
        source.callers = Some(Callers::from_fields(CallersFields {
            session_id: 1,
            total_events: 4,
            lost_events: 0,
            threads: Vec::new(),
            thread_names: Vec::new(),
            events: (1..=4)
                .map(|id| {
                    seismograph_rallocator::callers::Event::from_fields(EventFields {
                        thread_log_id: 1,
                        event_thread_id: 1,
                        sequence: id,
                        allocation_id: id,
                        kind: if id <= 2 {
                            seismograph_rallocator::callers::EventKind::Allocated
                        } else {
                            seismograph_rallocator::callers::EventKind::Deallocated
                        },
                        heap_id: 1,
                        heap_kind: seismograph_rallocator::callers::HeapKind::General,
                        freed_after_heap_release: false,
                        address: id,
                        size: if id == 2 { 64 } else { 16 },
                        align: 8,
                        call_stack: vec![id],
                    })
                })
                .collect(),
        }));
        let index = std::sync::Arc::new(super::super::filter_index::FilterIndex::new(
            decoded,
            Some(source.clone()),
            None,
            Vec::new(),
            std::collections::HashSet::new(),
        ));
        let capture = *index.capture();
        (source, capture)
    }

    fn recorded_navigation_capture(source: &crate::allocator_view::Snapshot) -> Box<CapturedSnapshot> {
        super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
            events: seismograph::recorder::event::Events {
                events: source
                    .callers
                    .as_ref()
                    .unwrap()
                    .events
                    .iter()
                    .map(|event| {
                        use seismograph::recorder::{alloc, event as raw, thread};
                        raw::Event {
                            thread_id: thread::ThreadId::new(event.thread_log_id),
                            sequence: raw::EventSequence::new(event.sequence),
                            timestamp: raw::EventTimestamp::from_ticks(event.sequence),
                            kind: if event.kind == seismograph_rallocator::callers::EventKind::Allocated {
                                raw::EventKind::Allocation
                            } else {
                                raw::EventKind::Deallocation
                            },
                            payload: raw::EventPayload::Allocation(alloc::Allocation {
                                allocation_id: alloc::AllocationId::new(event.allocation_id),
                                event_thread_id: alloc::EventThreadId::new(event.event_thread_id),
                                heap_id: alloc::HeapId::new(event.heap_id),
                                heap_kind: alloc::HeapKind::General,
                                freed_after_heap_release: false,
                                address: raw::Address::new(event.address),
                                size: event.size,
                                alignment: event.align,
                            }),
                            call_stack: event.call_stack.iter().copied().map(raw::Address::new).collect(),
                        }
                    })
                    .collect(),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap()
    }

    #[test]
    fn gamma_survivor_populated_navigation_counts_rows_and_clears_dependent_state() {
        let (source, capture) = populated_navigation_fixture();
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 60)).unwrap();
        terminal
            .draw(|frame| {
                super::super::primitive_ui::draw(
                    frame,
                    &super::super::mouse::MouseRows::default(),
                    [
                        ratatui::layout::Rect::new(0, 0, 180, 9),
                        ratatui::layout::Rect::new(0, 9, 180, 10),
                        ratatui::layout::Rect::new(0, 19, 80, 41),
                        ratatui::layout::Rect::new(80, 19, 100, 41),
                    ],
                    Some(&capture),
                    None,
                    PrimitiveViewState::new(),
                );
            })
            .unwrap();
        assert_eq!(
            (
                capture.allocations().unwrap().records.len(),
                capture.allocations().unwrap().hotspots.len()
            ),
            (4, 2)
        );
        let allocation_capture = recorded_navigation_capture(&source);
        for (events, expected) in [(false, 1), (true, 2)] {
            let mut view = AllocationViewState {
                events,
                ..AllocationViewState::new()
            };
            terminal
                .draw(|frame| {
                    super::super::allocation_ui::draw(
                        frame,
                        &super::super::mouse::MouseRows::default(),
                        [frame.area(), ratatui::layout::Rect::default()],
                        Some(&allocation_capture),
                        None,
                        view,
                    );
                })
                .unwrap();
            assert!(handle_allocation_key(KeyCode::Down, &mut view, Some(&allocation_capture)));
            assert!(handle_allocation_key(KeyCode::Down, &mut view, Some(&allocation_capture)));
            assert_eq!(view.selected, expected);
        }
        let mut primitive = PrimitiveViewState {
            focus: PrimitiveFocus::Hotspots,
            hotspot_selected: 1,
            stack_scroll: 4,
            ..PrimitiveViewState::new()
        };
        assert!(handle_primitive_key(KeyCode::Down, &mut primitive, Some(&capture)));
        assert_eq!((primitive.hotspot_selected, primitive.stack_scroll), (2, 0));
        for focus in [PrimitiveFocus::Types, PrimitiveFocus::Operations] {
            primitive.focus = focus;
            primitive.primitive_selected = 0;
            primitive.operation_selected = 0;
            primitive.hotspot_selected = 4;
            primitive.stack_scroll = 5;
            assert!(handle_primitive_key(KeyCode::Down, &mut primitive, Some(&capture)));
            assert_eq!((primitive.hotspot_selected, primitive.stack_scroll), (0, 0));
            match focus {
                PrimitiveFocus::Types => assert_eq!((primitive.primitive_selected, primitive.operation_selected), (0, 0)),
                PrimitiveFocus::Operations => assert_eq!(primitive.operation_selected, 0),
                PrimitiveFocus::Hotspots => unreachable!(),
            }
        }
    }

    #[test]
    fn gamma_survivor_populated_thread_and_heap_navigation_counts_and_resets() {
        let (_source, capture) = populated_navigation_fixture();
        let operation_index = capture.threads().threads[0]
            .operations
            .iter()
            .position(|operation| operation.events > 0)
            .unwrap();
        let mut thread = ThreadViewState {
            focus: ThreadFocus::Participants,
            operation_selected: operation_index,
            participant_selected: 1,
            object_selected: 4,
            stack_scroll: 5,
            ..ThreadViewState::new()
        };
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 60)).unwrap();
        terminal
            .draw(|frame| {
                super::super::thread_ui::draw(
                    frame,
                    &super::super::mouse::MouseRows::default(),
                    [frame.area(); 5],
                    Some(&capture),
                    None,
                    thread,
                );
            })
            .unwrap();
        assert!(handle_thread_key(KeyCode::Down, &mut thread, Some(&capture)));
        assert_eq!(
            (thread.participant_selected, thread.object_selected, thread.stack_scroll),
            (2, 0, 0)
        );
        for focus in [ThreadFocus::Threads, ThreadFocus::Operations] {
            thread.focus = focus;
            thread.thread_selected = 0;
            thread.operation_selected = 0;
            thread.participant_selected = 3;
            thread.object_selected = 4;
            thread.stack_scroll = 5;
            assert!(handle_thread_key(KeyCode::Down, &mut thread, Some(&capture)));
            assert_eq!(
                (thread.participant_selected, thread.object_selected, thread.stack_scroll),
                (0, 0, 0)
            );
            match focus {
                ThreadFocus::Threads => assert_eq!((thread.thread_selected, thread.operation_selected), (1, 0)),
                ThreadFocus::Operations => {
                    assert_eq!(
                        thread.operation_selected,
                        capture.threads().threads[0].operations.len().saturating_sub(1).min(1)
                    );
                }
                _ => unreachable!(),
            }
        }
        let native = crate::mimalloc_view::fixture::source(&crate::native_view::fixture::snapshot().into());
        let capture = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
            sources: vec![native],
            ..Default::default()
        })
        .unwrap();
        let mut heap = HeapViewState::new();
        assert!(handle_heap_key(KeyCode::Down, &mut heap, Some(&capture), usize::MAX));
        assert_eq!(heap.native.root, 1);
        assert!(handle_heap_key(KeyCode::Down, &mut heap, Some(&capture), usize::MAX));
        assert_eq!(heap.native.root, 2);
    }

    fn descriptor(id: u8) -> MonitorDescriptor {
        MonitorDescriptor {
            name: format!("test-{id}"),
            instance: None,
            process_id: u32::from(id),
            instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([id; 16]),

            owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

            endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                &std::env::temp_dir(),
                &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                u32::from(id),
                seismograph_protocol::monitor::InstanceId::from_bytes([id; 16]),
            ),
        }
    }

    fn empty_capture() -> Box<CapturedSnapshot> {
        let mut capture = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
        capture.captured_at = Some(SystemTime::UNIX_EPOCH);
        capture.captured_instant = Some(Instant::now());
        capture
    }

    fn connected_app(tab: MonitorTab) -> App {
        let mut app = App::new();
        app.screen = Screen::Connected {
            descriptor: descriptor(1),
            recording: RecordingConfiguration::default(),
            tab,
            snapshot: Some(empty_capture()),
        };
        app
    }

    fn connected_fields(screen: &Screen) -> Option<(seismograph_protocol::monitor::InstanceId, RecordingConfiguration, MonitorTab, bool)> {
        match screen {
            Screen::Browse | Screen::Offline { .. } => None,
            Screen::Connected {
                descriptor,
                recording,
                tab,
                snapshot,
            } => Some((descriptor.instance_id, *recording, *tab, snapshot.is_some())),
        }
    }

    #[test]
    fn recording_fields_have_stable_labels_and_values() {
        let mut configuration = RecordingConfiguration::default();
        configuration.allocations.enabled = true;
        configuration.allocations.capture_backtraces = true;
        configuration.allocations.sampling_one_in = 8;
        configuration.general_events.enabled = true;
        configuration.general_events.capture_backtraces = true;
        configuration.general_events.sampling_one_in = 20;
        configuration.arc_dereferences.enabled = true;
        configuration.arc_dereferences.capture_backtraces = true;
        configuration.arc_dereferences.sampling_one_in = 100;
        configuration.runtime_tasks.enabled = true;
        configuration.runtime_tasks.capture_backtraces = true;
        configuration.io.enabled = true;
        configuration.io.capture_backtraces = true;
        configuration.io.sampling_one_in = 4;
        configuration.cache.enabled = true;
        configuration.cache.capture_backtraces = true;
        configuration.cache.sampling_one_in = 10;
        configuration.event_capacity_per_thread = 1_024;

        let popup = RecordingConfigurationPopup::new(configuration);
        assert_eq!(RecordingConfigurationField::RuntimeTaskBacktraces.value(popup), "on");
        assert_eq!(
            popup
                .fields()
                .into_iter()
                .map(|field| (field.label(), field.value(popup)))
                .collect::<Vec<_>>(),
            vec![
                ("Allocations", "custom".into()),
                ("  Backtraces", "on".into()),
                ("  Sampling", "1/8 (12.5%)".into()),
                ("Events", "custom".into()),
                ("  Backtraces", "on".into()),
                ("  Sampling", "1/20 (5%)".into()),
                ("Arc", "custom".into()),
                ("  Backtraces", "on".into()),
                ("  Sampling", "1/100 (1%)".into()),
                ("Runtime tasks", "on".into()),
                ("I/O", "custom".into()),
                ("  Backtraces", "on".into()),
                ("  Sampling", "1/4 (25%)".into()),
                ("Cache", "custom".into()),
                ("  Backtraces", "on".into()),
                ("  Sampling", "1/10 (10%)".into()),
                ("Event buffer capacity", "1024 events / thread".into()),
            ]
        );
    }

    #[test]
    fn recording_modes_expand_custom_fields_and_normalize_on_apply() {
        let mut popup = RecordingConfigurationPopup::new(RecordingConfiguration::default());
        RecordingConfigurationField::AllocationRecording.adjust(&mut popup, 1);
        let on_fields = popup.fields();
        RecordingConfigurationField::AllocationRecording.adjust(&mut popup, 1);
        let custom_fields = popup.fields();
        RecordingConfigurationField::AllocationBacktraces.adjust(&mut popup, 1);
        RecordingConfigurationField::AllocationSampling.adjust(&mut popup, 1);
        let configuration = popup.configuration();
        assert_eq!(
            (on_fields, custom_fields, configuration.allocations,),
            (
                vec![
                    RecordingConfigurationField::AllocationRecording,
                    RecordingConfigurationField::GeneralRecording,
                    RecordingConfigurationField::ArcDereferenceRecording,
                    RecordingConfigurationField::RuntimeTaskRecording,
                    RecordingConfigurationField::IoRecording,
                    RecordingConfigurationField::CacheRecording,
                    RecordingConfigurationField::EventBufferCapacity,
                ],
                vec![
                    RecordingConfigurationField::AllocationRecording,
                    RecordingConfigurationField::AllocationBacktraces,
                    RecordingConfigurationField::AllocationSampling,
                    RecordingConfigurationField::GeneralRecording,
                    RecordingConfigurationField::ArcDereferenceRecording,
                    RecordingConfigurationField::RuntimeTaskRecording,
                    RecordingConfigurationField::IoRecording,
                    RecordingConfigurationField::CacheRecording,
                    RecordingConfigurationField::EventBufferCapacity,
                ],
                seismograph_protocol::message::RecordingPolicy {
                    enabled: true,
                    capture_backtraces: true,
                    sampling_one_in: 2,
                },
            )
        );
    }

    #[test]
    fn view_state_resets_restore_navigation_origins() {
        let mut allocation = AllocationViewState::new();
        allocation.selected = 3;
        allocation.stack_scroll = 4;
        allocation.reset_position();
        let mut primitive = PrimitiveViewState::new();
        primitive.operation_selected = 3;
        primitive.hotspot_selected = 4;
        primitive.stack_scroll = 5;
        primitive.reset_operations();
        let mut heap = HeapViewState::new();
        heap.focus = HeapFocus::Hotspots;
        heap.bucket_selected = 3;
        heap.hotspot_selected = 4;
        heap.stack_scroll = 5;
        heap.mimalloc.root = 2;
        heap.mimalloc.selected_owner = Some(11);
        heap.mimalloc.class = 73;
        heap.mimalloc.scroll = 9;
        heap.mimalloc.depth = super::super::mimalloc_ui::Depth::Detail;
        heap.reset();
        let mut thread = ThreadViewState::new();
        thread.focus = ThreadFocus::Objects;
        thread.thread_selected = 2;
        thread.operation_selected = 3;
        thread.participant_selected = 4;
        thread.object_selected = 5;
        thread.stack_scroll = 6;
        thread.reset();
        let mut runtime = RuntimeViewState::new();
        runtime.runtime_selected = 2;
        runtime.focus = RuntimeWorkersFocus::Blocking;
        runtime.section = RuntimeSectionFocus::GroupTasks;
        runtime.blocking_selected = 2;
        runtime.blocking_task_selected = 3;
        runtime.task_selected = 3;
        runtime.task_selected_explicitly = true;
        runtime.activity_scroll = 4;
        runtime.reset();
        let mut io = IoViewState {
            focus: IoFocus::Operations,
            resource_selected: 2,
            operation_selected: 3,
            ..IoViewState::new()
        };
        io.reset();
        let mut cache = CacheViewState {
            focus: CacheFocus::Operations,
            tier_selected: 2,
            operation_selected: 3,
            ..CacheViewState::new()
        };
        cache.reset();
        let mut hotspot = HotspotViewState {
            selected: 3,
            ..HotspotViewState::new()
        };
        hotspot.reset();

        assert_eq!(
            (allocation, primitive, heap, thread, runtime, io, cache, hotspot),
            (
                AllocationViewState::new(),
                PrimitiveViewState::new(),
                HeapViewState::new(),
                ThreadViewState::new(),
                RuntimeViewState::new(),
                IoViewState::new(),
                CacheViewState::new(),
                HotspotViewState::new(),
            )
        );
    }

    #[test]
    fn event_buffer_capacity_is_not_associated_with_a_recorder() {
        assert_eq!(RecordingConfigurationField::EventBufferCapacity.recorder(), None);
    }

    macro_rules! recording_configuration_regressions {
        ($cycle:ident, $backtraces:ident, $policy:ident, $mode:ident, $trace_field:ident, $sampling:expr) => {
            #[test]
            fn $cycle() {
                let mut configuration = RecordingConfiguration::default();
                configuration.$policy.enabled = true;
                configuration.$policy.capture_backtraces = $sampling != 1;
                configuration.$policy.sampling_one_in = $sampling;
                let mut app = connected_app(MonitorTab::Info);
                let mut popup = RecordingConfigurationPopup::new(configuration);
                popup.selected = popup
                    .fields()
                    .iter()
                    .position(|field| *field == RecordingConfigurationField::$mode)
                    .unwrap();
                app.recording_configuration_popup = Some(popup);

                app.handle_key(KeyCode::Left);
                let on = app.recording_configuration_popup.unwrap();
                app.handle_key(KeyCode::Left);
                let off = app.recording_configuration_popup.unwrap();
                app.handle_key(KeyCode::Left);
                let lower_bound = app.recording_configuration_popup.unwrap();
                app.handle_key(KeyCode::Char(' '));
                app.handle_key(KeyCode::Right);
                let restored = app.recording_configuration_popup.unwrap();
                app.handle_key(KeyCode::Right);
                let upper_bound = app.recording_configuration_popup.unwrap();

                let mut enabled = configuration;
                enabled.$policy.capture_backtraces = true;
                enabled.$policy.sampling_one_in = 1;
                let mut disabled = configuration;
                disabled.$policy.enabled = false;
                assert_eq!(
                    (
                        on.configuration(),
                        off.configuration(),
                        lower_bound,
                        restored,
                        upper_bound,
                        on.field(),
                        off.field(),
                    ),
                    (
                        enabled,
                        disabled,
                        off,
                        popup,
                        popup,
                        RecordingConfigurationField::$mode,
                        RecordingConfigurationField::$mode,
                    )
                );
            }

            #[test]
            fn $backtraces() {
                let mut configuration = RecordingConfiguration::default();
                configuration.$policy.enabled = true;
                configuration.$policy.capture_backtraces = true;
                let mut app = connected_app(MonitorTab::Info);
                let mut popup = RecordingConfigurationPopup::new(configuration);
                RecordingConfigurationField::$mode.adjust(&mut popup, 1);
                popup.selected = popup
                    .fields()
                    .iter()
                    .position(|field| *field == RecordingConfigurationField::$trace_field)
                    .unwrap();
                app.recording_configuration_popup = Some(popup);

                app.handle_key(KeyCode::Right);
                let toggled = app.recording_configuration_popup.unwrap();
                app.handle_key(KeyCode::Left);
                let restored = app.recording_configuration_popup.unwrap();

                let mut expected = configuration;
                expected.$policy.capture_backtraces = false;
                assert_eq!(
                    (toggled.configuration(), toggled.fields(), restored),
                    (expected, popup.fields(), popup)
                );
            }
        };
    }

    recording_configuration_regressions!(
        allocation_modes_preserve_custom_draft,
        allocation_backtraces_toggle_without_collapsing_custom_fields,
        allocations,
        AllocationRecording,
        AllocationBacktraces,
        8
    );
    recording_configuration_regressions!(
        general_modes_preserve_custom_draft,
        general_backtraces_toggle_without_collapsing_custom_fields,
        general_events,
        GeneralRecording,
        GeneralBacktraces,
        8
    );
    recording_configuration_regressions!(
        arc_modes_preserve_custom_draft,
        arc_backtraces_toggle_without_collapsing_custom_fields,
        arc_dereferences,
        ArcDereferenceRecording,
        ArcDereferenceBacktraces,
        8
    );
    recording_configuration_regressions!(
        runtime_modes_preserve_custom_draft,
        runtime_backtraces_toggle_without_collapsing_custom_fields,
        runtime_tasks,
        RuntimeTaskRecording,
        RuntimeTaskBacktraces,
        1
    );
    recording_configuration_regressions!(
        io_modes_preserve_custom_draft,
        io_backtraces_toggle_without_collapsing_custom_fields,
        io,
        IoRecording,
        IoBacktraces,
        8
    );
    recording_configuration_regressions!(
        cache_modes_preserve_custom_draft,
        cache_backtraces_toggle_without_collapsing_custom_fields,
        cache,
        CacheRecording,
        CacheBacktraces,
        8
    );

    macro_rules! recording_sampling_regression {
        ($name:ident, $policy:ident, $field:ident) => {
            #[test]
            fn $name() {
                let mut configuration = RecordingConfiguration::default();
                configuration.$policy.enabled = true;
                configuration.$policy.sampling_one_in = 8;
                let mut app = connected_app(MonitorTab::Info);
                let mut popup = RecordingConfigurationPopup::new(configuration);
                popup.selected = popup
                    .fields()
                    .iter()
                    .position(|field| *field == RecordingConfigurationField::$field)
                    .unwrap();
                app.recording_configuration_popup = Some(popup);

                app.handle_key(KeyCode::Right);
                let increased = app.recording_configuration_popup.unwrap().configuration();
                app.handle_key(KeyCode::Left);
                let restored = app.recording_configuration_popup.unwrap();
                let mut expected = configuration;
                expected.$policy.sampling_one_in = 16;
                assert_eq!((increased, restored), (expected, popup));
            }
        };
    }

    recording_sampling_regression!(allocation_sampling_edits_only_allocations, allocations, AllocationSampling);
    recording_sampling_regression!(general_sampling_edits_only_events, general_events, GeneralSampling);
    recording_sampling_regression!(arc_sampling_edits_only_arc, arc_dereferences, ArcDereferenceSampling);
    recording_sampling_regression!(io_sampling_edits_only_io, io, IoSampling);
    recording_sampling_regression!(cache_sampling_edits_only_cache, cache, CacheSampling);

    #[test]
    fn configuration_keyboard_navigation_clamps_and_edits_capacity() {
        let mut app = connected_app(MonitorTab::Info);
        app.handle_key(KeyCode::Char('c'));
        let original = app.recording_configuration_popup.unwrap();
        app.handle_key(KeyCode::Up);
        let at_start = app.recording_configuration_popup.unwrap();
        for _ in 0..original.fields().len() {
            app.handle_key(KeyCode::Down);
        }
        app.handle_key(KeyCode::Right);
        let increased = app.recording_configuration_popup.unwrap();
        app.handle_key(KeyCode::Left);
        let restored = app.recording_configuration_popup.unwrap();
        app.handle_key(KeyCode::Up);
        let previous = app.recording_configuration_popup.unwrap().field();

        let mut expected = original.draft;
        expected.event_capacity_per_thread = 131_072;
        assert_eq!(
            (
                at_start,
                increased.configuration(),
                restored.configuration(),
                restored.field(),
                previous
            ),
            (
                original,
                expected,
                original.draft,
                RecordingConfigurationField::EventBufferCapacity,
                RecordingConfigurationField::CacheRecording,
            )
        );
    }

    #[test]
    fn tabs_cover_every_variant() {
        assert_eq!(
            [
                MonitorTab::Info,
                MonitorTab::Hotspots,
                MonitorTab::Heaps,
                MonitorTab::Allocations,
                MonitorTab::Primitives,
                MonitorTab::Threads,
                MonitorTab::Runtime,
                MonitorTab::RuntimeTask,
                MonitorTab::Io,
                MonitorTab::Cache,
            ]
            .map(|tab| (tab.index(), tab.next(), tab.previous())),
            [
                (0, MonitorTab::Hotspots, MonitorTab::Cache),
                (1, MonitorTab::Heaps, MonitorTab::Info),
                (2, MonitorTab::Allocations, MonitorTab::Hotspots),
                (3, MonitorTab::Primitives, MonitorTab::Heaps),
                (4, MonitorTab::Threads, MonitorTab::Allocations),
                (5, MonitorTab::Runtime, MonitorTab::Primitives),
                (6, MonitorTab::RuntimeTask, MonitorTab::Threads),
                (7, MonitorTab::Io, MonitorTab::Runtime),
                (8, MonitorTab::Cache, MonitorTab::RuntimeTask),
                (9, MonitorTab::Info, MonitorTab::Io),
            ]
        );
    }

    #[test]
    fn next_tab_wraps_to_info() {
        assert_eq!(MonitorTab::Cache.next(), MonitorTab::Info);
    }

    #[test]
    fn previous_tab_wraps_to_cache() {
        assert_eq!(MonitorTab::Info.previous(), MonitorTab::Cache);
    }

    #[test]
    fn recording_mode_changes_preserve_custom_values_until_apply() {
        let mut configuration = RecordingConfiguration::default();
        configuration.allocations.enabled = true;
        configuration.allocations.capture_backtraces = true;
        configuration.allocations.sampling_one_in = 8;
        let mut popup = RecordingConfigurationPopup::new(configuration);
        RecordingConfigurationField::AllocationRecording.adjust(&mut popup, -1);

        assert_eq!(
            (
                popup.mode(RecorderKind::Allocations),
                popup.draft.allocations.capture_backtraces,
                popup.configuration().allocations,
            ),
            (
                RecordingMode::On,
                true,
                seismograph_protocol::message::RecordingPolicy {
                    enabled: true,
                    capture_backtraces: true,
                    sampling_one_in: 1,
                }
            )
        );
    }

    #[test]
    fn backtrace_toggle_preserves_recording() {
        let mut popup = RecordingConfigurationPopup::new(RecordingConfiguration::default());
        RecordingConfigurationField::GeneralRecording.adjust(&mut popup, 1);
        RecordingConfigurationField::GeneralRecording.adjust(&mut popup, 1);
        RecordingConfigurationField::GeneralBacktraces.adjust(&mut popup, 1);

        assert_eq!(
            (
                popup.configuration().general_events.enabled,
                popup.configuration().general_events.capture_backtraces
            ),
            (true, true)
        );
    }

    #[test]
    fn configuration_choices_cover_protocol_bounds() {
        assert_eq!(
            (
                EVENT_BUFFER_CAPACITIES.first().copied(),
                EVENT_BUFFER_CAPACITIES.last().copied(),
                adjusted_value(1, &EVENT_BUFFER_CAPACITIES, -1),
                adjusted_value(1_000, &EVENT_BUFFER_CAPACITIES, 0),
                adjusted_value(u32::MAX, &EVENT_BUFFER_CAPACITIES, 1),
                EVENT_SAMPLING_RATES.first().copied(),
                EVENT_SAMPLING_RATES.last().copied(),
                adjusted_value(20, &EVENT_SAMPLING_RATES, -1),
                adjusted_value(1_000, &EVENT_SAMPLING_RATES, 0),
                advance_selection(0, 0),
                advance_selection(0, 3),
                advance_selection(2, 3),
            ),
            (
                Some(64),
                Some(1_048_576),
                64,
                1_024,
                1_048_576,
                Some(1),
                Some(65_536),
                16,
                1_024,
                0,
                1,
                2,
            )
        );
    }

    #[test]
    fn configuration_popup_uses_arrow_keys_and_escape() {
        let mut app = App::new();
        app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
        app.handle_key(KeyCode::Down);
        let moved = app.recording_configuration_popup;
        app.handle_key(KeyCode::Esc);

        assert_eq!(moved.map(|popup| popup.selected), Some(1));
        assert_eq!(app.recording_configuration_popup, None);
    }

    #[test]
    fn idle_polling_and_popup_keys_are_noops() {
        let mut app = App::new();
        assert!(connected_fields(&app.screen).is_none());
        let refresh = app.next_refresh();
        app.handle_recording_configuration_key(KeyCode::Char('x'));
        app.poll_snapshot_capture();
        app.poll_discovery();
        app.poll_recorder_statistics();
        app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
        app.handle_recording_configuration_key(KeyCode::Char('x'));

        assert_eq!((app.next_refresh(), app.status), (refresh, String::new()));
    }

    #[test]
    fn configuration_popup_handles_modes_custom_settings_and_disconnected_apply() {
        let mut app = App::new();
        app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
        app.handle_key(KeyCode::Right);
        let after_right = app.recording_configuration_popup.unwrap();
        app.handle_key(KeyCode::Right);
        let after_custom = app.recording_configuration_popup.unwrap();
        app.handle_key(KeyCode::Down);
        app.handle_key(KeyCode::Right);
        let backtraces = app.recording_configuration_popup.unwrap().draft.allocations.capture_backtraces;
        app.handle_key(KeyCode::Enter);

        assert_eq!(
            (
                after_right.mode(RecorderKind::Allocations),
                after_custom.mode(RecorderKind::Allocations),
                backtraces,
                app.recording_configuration_popup,
            ),
            (RecordingMode::On, RecordingMode::Custom, true, None)
        );
    }

    #[test]
    fn configuration_popup_opens_with_current_configuration() {
        let mut app = App::new();
        let mut recording = RecordingConfiguration::default();
        recording.allocations.enabled = true;
        app.screen = Screen::Connected {
            descriptor: MonitorDescriptor {
                name: "test".into(),
                instance: None,
                process_id: 1,
                instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),

                owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

                endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                    &std::env::temp_dir(),
                    &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                    1,
                    seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),
                ),
            },
            recording,
            tab: MonitorTab::Info,
            snapshot: None,
        };

        app.handle_key(KeyCode::Char('c'));

        assert_eq!(app.recording_configuration_popup, Some(RecordingConfigurationPopup::new(recording)));
    }

    #[test]
    fn sampling_percentages_remain_readable_across_the_picker_range() {
        assert_eq!(
            (
                format_sampling_percentage(1),
                format_sampling_percentage(20),
                format_sampling_percentage(100),
                format_sampling_percentage(1_000),
                format_sampling_percentage(10_000),
                format_sampling_percentage(65_536),
            ),
            (
                "100%".into(),
                "5%".into(),
                "1%".into(),
                "0.1%".into(),
                "0.01%".into(),
                "0.001526%".into()
            )
        );
    }

    #[test]
    fn cancelling_configuration_popup_discards_draft_changes() {
        let mut app = App::new();
        app.screen = Screen::Connected {
            descriptor: MonitorDescriptor {
                name: "unreachable".into(),
                instance: None,
                process_id: 1,
                instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),

                owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

                endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                    &std::env::temp_dir(),
                    &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                    1,
                    seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),
                ),
            },
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Info,
            snapshot: None,
        };
        app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
        app.handle_key(KeyCode::Esc);

        assert_eq!(
            (connected_fields(&app.screen).unwrap().1, app.recording_configuration_popup),
            (RecordingConfiguration::default(), None)
        );
    }

    #[test]
    fn capture_mode_has_two_actions_and_defaults_to_continue() {
        assert_eq!(
            (CaptureMode::default(), CaptureMode::Continue.next(), CaptureMode::Stop.next()),
            (CaptureMode::Continue, CaptureMode::Stop, CaptureMode::Continue)
        );
    }

    #[test]
    fn runtime_details_scroll_beyond_histogram_bins_and_keep_group_selection() {
        let mut view = RuntimeViewState {
            group_selected_explicitly: true,
            focus: RuntimeWorkersFocus::Blocking,
            ..RuntimeViewState::new()
        };
        for _ in 0..3 {
            assert!(handle_runtime_task_key(KeyCode::PageDown, &mut view, None));
        }

        assert_eq!(view.activity_scroll, 15);
        assert!(handle_runtime_task_key(KeyCode::Char('t'), &mut view, None));
        assert_eq!(view.detail_mode, RuntimeDetailMode::Group);
        assert_eq!(view.group_histogram, GroupHistogram::Secondary);
        assert_eq!(view.activity_scroll, 15);
        assert!(!handle_runtime_task_key(KeyCode::Char('e'), &mut view, None));
        assert!(handle_runtime_task_key(KeyCode::PageUp, &mut view, None));
        assert_eq!(view.activity_scroll, 10);
        assert!(handle_runtime_key(KeyCode::PageDown, &mut view, None));
        assert_eq!(view.activity_scroll, 15);
        assert!(handle_runtime_key(KeyCode::Up, &mut view, None));
        assert_eq!(view.activity_scroll, 0);
        view.detail_mode = RuntimeDetailMode::Task;
        view.focus = RuntimeWorkersFocus::Blocking;
        assert!(!handle_runtime_key(KeyCode::Char('t'), &mut view, None));
    }

    #[test]
    fn io_keyboard_navigation_uses_the_visible_resource_order() {
        use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
        use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
        use seismograph::recorder::thread::ThreadId;

        let index = std::sync::Arc::new(super::super::filter_index::FilterIndex::new(
            seismograph::snapshot::DecodedSnapshot {
                events: Events {
                    events: [(1, 1, 1), (2, 2, 10), (3, 2, 10), (4, 2, 10)]
                        .map(|(operation, resource, bytes)| Event {
                            thread_id: ThreadId::new(1),
                            sequence: EventSequence::new(operation),
                            timestamp: EventTimestamp::from_ticks(operation),
                            kind: EventKind::IoReadFinished,
                            payload: EventPayload::Io(IoEvent {
                                operation_id: IoOperationId::from_raw(operation).unwrap(),
                                resource_id: IoResourceId::from_raw(resource).unwrap(),
                                buffer_id: None,
                                requested_bytes: bytes,
                                completed_bytes: bytes,
                                buffer_len: bytes,
                                buffer_span_count: 1,
                                resource_kind: IoResourceKind::File,
                                outcome: IoOutcome::Success,
                            }),
                            call_stack: vec![],
                        })
                        .into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
            vec![],
            std::collections::HashSet::default(),
        ));
        let mut app = App::offline("io-fixture.seismograph".into());
        app.finish_offline_load(index.capture());
        app.handle_key(KeyCode::Char('8'));
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let Screen::Offline {
            snapshot: Some(capture), ..
        } = &app.screen
        else {
            panic!("offline fixture");
        };
        let mut view = IoViewState {
            focus: IoFocus::Operations,
            resource_sort: IoResourceSort::Completed,
            resource_descending: true,
            ..IoViewState::new()
        };

        assert!(handle_io_key(KeyCode::Down, &mut view, Some(capture)));
        assert!(handle_io_key(KeyCode::Down, &mut view, Some(capture)));

        assert_eq!(view.operation_selected, 2);
    }

    #[test]
    fn browser_and_connected_keys_update_screen_state() {
        let mut app = App::new();
        app.instances = vec![
            Instance {
                descriptor: descriptor(1),
                recording: RecordingConfiguration::default(),
                server_version: None,
            },
            Instance {
                descriptor: descriptor(2),
                recording: RecordingConfiguration::default(),
                server_version: None,
            },
        ];
        assert!(app.handle_key(KeyCode::Char('q')));
        assert!(app.handle_key(KeyCode::Char('Q')));
        assert!(!app.handle_key(KeyCode::Char('x')));
        app.handle_key(KeyCode::Down);
        assert_eq!(app.selected, 1);
        app.handle_key(KeyCode::Down);
        assert_eq!(app.selected, 1);
        app.handle_key(KeyCode::Up);
        assert_eq!(app.selected, 0);
        app.handle_key(KeyCode::Enter);
        assert_eq!(connected_fields(&app.screen).unwrap().0, descriptor(1).instance_id);

        for (key, expected) in [
            (KeyCode::Char('2'), MonitorTab::Heaps),
            (KeyCode::Char('3'), MonitorTab::Allocations),
            (KeyCode::Char('4'), MonitorTab::Primitives),
            (KeyCode::Char('5'), MonitorTab::Threads),
            (KeyCode::Char('6'), MonitorTab::Runtime),
            (KeyCode::Char('7'), MonitorTab::RuntimeTask),
            (KeyCode::Char('8'), MonitorTab::Io),
            (KeyCode::Char('9'), MonitorTab::Cache),
            (KeyCode::Char('0'), MonitorTab::Hotspots),
            (KeyCode::Char('1'), MonitorTab::Info),
            (KeyCode::Left, MonitorTab::Cache),
            (KeyCode::Right, MonitorTab::Info),
            (KeyCode::Char('h'), MonitorTab::Cache),
            (KeyCode::Char('l'), MonitorTab::Info),
            (KeyCode::BackTab, MonitorTab::Cache),
            (KeyCode::Tab, MonitorTab::Info),
        ] {
            app.handle_key(key);
            assert_eq!(connected_fields(&app.screen).unwrap().2, expected);
        }
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(app.capture_mode, CaptureMode::Stop);
        app.handle_key(KeyCode::Char('x'));
        app.handle_key(KeyCode::Esc);
        assert!(matches!(app.screen, Screen::Browse));

        let mut browser = App::new();
        browser.handle_key(KeyCode::Char('r'));
        assert!(browser.discovery_receiver.is_some());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one regression proves that every tab changes only its own navigation state"
    )]
    fn connected_tab_dispatch_updates_only_the_active_view() {
        let cases = [
            (MonitorTab::Heaps, KeyCode::Char(']')),
            (MonitorTab::Allocations, KeyCode::Char(']')),
            (MonitorTab::Primitives, KeyCode::Char(']')),
            (MonitorTab::Threads, KeyCode::Char('f')),
            (MonitorTab::Runtime, KeyCode::Char('b')),
            (MonitorTab::Io, KeyCode::Enter),
            (MonitorTab::Cache, KeyCode::Enter),
            (MonitorTab::Hotspots, KeyCode::Char(']')),
        ];

        let actual = cases.map(|(tab, key)| {
            let mut app = connected_app(tab);
            app.handle_key(key);
            (
                app.heap_view.tier,
                app.allocation_view.sort,
                app.primitive_view.type_sort,
                app.thread_view.stack_filter,
                app.runtime_view.focus,
                app.io_view.focus,
                app.cache_view.focus,
                app.hotspot_view.sort,
                connected_fields(&app.screen).unwrap().2,
            )
        });

        assert_eq!(
            actual,
            [
                (
                    MemoryTier::Medium,
                    AllocationSort::Allocations,
                    PrimitiveTypeSort::Contentions,
                    AllocationStackFilter::Application,
                    RuntimeWorkersFocus::Asynchronous,
                    IoFocus::Resources,
                    CacheFocus::Tiers,
                    HotspotSort::Severity,
                    MonitorTab::Heaps,
                ),
                (
                    MemoryTier::Small,
                    AllocationSort::AllocatedBytes,
                    PrimitiveTypeSort::Contentions,
                    AllocationStackFilter::Application,
                    RuntimeWorkersFocus::Asynchronous,
                    IoFocus::Resources,
                    CacheFocus::Tiers,
                    HotspotSort::Severity,
                    MonitorTab::Allocations,
                ),
                (
                    MemoryTier::Small,
                    AllocationSort::Allocations,
                    PrimitiveTypeSort::Type,
                    AllocationStackFilter::Application,
                    RuntimeWorkersFocus::Asynchronous,
                    IoFocus::Resources,
                    CacheFocus::Tiers,
                    HotspotSort::Severity,
                    MonitorTab::Primitives,
                ),
                (
                    MemoryTier::Small,
                    AllocationSort::Allocations,
                    PrimitiveTypeSort::Contentions,
                    AllocationStackFilter::All,
                    RuntimeWorkersFocus::Asynchronous,
                    IoFocus::Resources,
                    CacheFocus::Tiers,
                    HotspotSort::Severity,
                    MonitorTab::Threads,
                ),
                (
                    MemoryTier::Small,
                    AllocationSort::Allocations,
                    PrimitiveTypeSort::Contentions,
                    AllocationStackFilter::Application,
                    RuntimeWorkersFocus::Blocking,
                    IoFocus::Resources,
                    CacheFocus::Tiers,
                    HotspotSort::Severity,
                    MonitorTab::Runtime,
                ),
                (
                    MemoryTier::Small,
                    AllocationSort::Allocations,
                    PrimitiveTypeSort::Contentions,
                    AllocationStackFilter::Application,
                    RuntimeWorkersFocus::Asynchronous,
                    IoFocus::Operations,
                    CacheFocus::Tiers,
                    HotspotSort::Severity,
                    MonitorTab::Io,
                ),
                (
                    MemoryTier::Small,
                    AllocationSort::Allocations,
                    PrimitiveTypeSort::Contentions,
                    AllocationStackFilter::Application,
                    RuntimeWorkersFocus::Asynchronous,
                    IoFocus::Resources,
                    CacheFocus::Operations,
                    HotspotSort::Severity,
                    MonitorTab::Cache,
                ),
                (
                    MemoryTier::Small,
                    AllocationSort::Allocations,
                    PrimitiveTypeSort::Contentions,
                    AllocationStackFilter::Application,
                    RuntimeWorkersFocus::Asynchronous,
                    IoFocus::Resources,
                    CacheFocus::Tiers,
                    HotspotSort::Category,
                    MonitorTab::Hotspots,
                ),
            ]
        );
    }

    #[test]
    fn recording_popup_is_blocked_during_capture_and_recording_updates() {
        let mut app = connected_app(MonitorTab::Info);
        let (_capture_sender, capture_receiver) = unbounded();
        app.capture_receiver = Some(capture_receiver);
        app.handle_key(KeyCode::Char('c'));
        let while_capturing = app.recording_configuration_popup;
        app.recording_configuration_popup = None;
        app.capture_receiver = None;
        let (_recording_sender, recording_receiver) = unbounded();
        app.recording_receiver = Some(recording_receiver);
        app.handle_key(KeyCode::Char('c'));
        let while_recording = app.recording_configuration_popup;
        app.recording_receiver = None;
        app.handle_key(KeyCode::Char('c'));

        assert_eq!(
            (
                while_capturing.is_some(),
                while_recording,
                app.recording_configuration_popup.is_some()
            ),
            (false, None, true)
        );
    }

    #[test]
    fn refresh_schedules_the_next_worker_for_each_screen() {
        let mut browse = App::new();
        let before = browse.next_refresh();
        browse.refresh_with(|| Ok(Discovery::default()), |_descriptor| Ok(RecorderUpdate::default()));
        let browse_state = (browse.next_refresh() > before, browse.discovery_receiver.is_some());

        let mut connected = connected_app(MonitorTab::Info);
        connected.refresh_with(|| Ok(Discovery::default()), |_descriptor| Ok(RecorderUpdate::default()));
        let connected_state = (connected.statistics_receiver.is_some(), connected.discovery_receiver.is_none());

        assert_eq!((browse_state, connected_state), ((true, true), (true, true)));
        assert_eq!(
            [
                workers_are_idle(false, false, false),
                workers_are_idle(true, false, false),
                workers_are_idle(false, true, false),
                workers_are_idle(false, false, true),
                workers_are_idle(true, true, false),
                workers_are_idle(true, false, true),
                workers_are_idle(false, true, true),
                workers_are_idle(true, true, true),
            ],
            [true, false, false, false, false, false, false, false]
        );
    }

    #[test]
    fn capture_key_is_ignored_while_capture_is_running_or_browsing() {
        let mut app = App::new();
        app.handle_key(KeyCode::Char('s'));
        let (_sender, receiver) = unbounded();
        app.capture_receiver = Some(receiver);
        app.screen = Screen::Connected {
            descriptor: descriptor(1),
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Info,
            snapshot: None,
        };
        app.handle_key(KeyCode::Char('s'));

        assert!(app.capture_receiver.is_some());
    }

    #[test]
    fn connected_capture_key_starts_background_capture() {
        let mut app = connected_app(MonitorTab::Info);

        app.handle_key(KeyCode::Char('s'));

        assert!(app.capture_receiver.is_some());
    }

    #[test]
    fn allocation_sort_key_moves_to_next_column() {
        let mut view = AllocationViewState::new();
        handle_allocation_key(KeyCode::Char(']'), &mut view, None);

        assert_eq!(
            view,
            AllocationViewState {
                events: false,
                sort: AllocationSort::AllocatedBytes,
                descending: true,
                selected: 0,
                stack_scroll: 0,
                stack_filter: AllocationStackFilter::Application,
            }
        );
    }

    #[test]
    fn allocation_filter_key_shows_all_frames() {
        let mut view = AllocationViewState::new();
        handle_allocation_key(KeyCode::Char('f'), &mut view, None);

        assert_eq!(view.stack_filter, AllocationStackFilter::All);
    }

    #[test]
    fn allocation_keys_cover_navigation_sorting_and_scroll() {
        let mut view = AllocationViewState::new();
        let (source, _) = populated_navigation_fixture();
        let capture = recorded_navigation_capture(&source);
        let total = super::super::allocation_ui::total(&capture, view.events);
        assert!(total > 0);
        view.selected = 2;
        view.stack_scroll = 2;
        for key in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::End,
            KeyCode::Home,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Char('['),
            KeyCode::Char('r'),
        ] {
            assert!(handle_allocation_key(key, &mut view, Some(&capture)));
        }
        assert_eq!(view.selected, 0);
        assert!(!handle_allocation_key(KeyCode::Char('x'), &mut view, None));
        assert!(!view.descending);
    }

    #[test]
    fn heap_keys_switch_tiers_and_focus_hotspots() {
        let mut view = HeapViewState::new();
        handle_heap_key(KeyCode::Char(']'), &mut view, None, usize::MAX);
        handle_heap_key(KeyCode::Enter, &mut view, None, usize::MAX);

        assert_eq!((view.tier, view.focus), (MemoryTier::Medium, HeapFocus::Hotspots));
    }

    #[test]
    fn heap_keys_cover_both_focus_levels() {
        let mut view = HeapViewState::new();
        view.bucket_selected = 2;
        view.stack_scroll = 2;
        for key in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Char('['),
            KeyCode::Enter,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Char('f'),
            KeyCode::Backspace,
        ] {
            assert!(handle_heap_key(key, &mut view, None, usize::MAX));
        }
        assert!(!handle_heap_key(KeyCode::Backspace, &mut view, None, usize::MAX));
        assert!(!handle_heap_key(KeyCode::Char('x'), &mut view, None, usize::MAX));

        let tiers = [
            MemoryTierData {
                kind: MemoryTier::Small,
                current_allocations: 0,
                current_bytes: 0,
                buckets: Vec::new(),
            },
            MemoryTierData {
                kind: MemoryTier::Medium,
                current_allocations: 0,
                current_bytes: 0,
                buckets: Vec::new(),
            },
        ];
        assert_eq!(
            tier_with_kind(&tiers, MemoryTier::Medium).map(|tier| tier.kind),
            Some(MemoryTier::Medium)
        );
    }

    #[test]
    fn activity_rate_uses_event_delta_over_elapsed_time() {
        assert_eq!(activity_rate(1_000, 2_500, Duration::from_millis(500)), 3_000);
    }

    #[test]
    fn activity_rate_handles_zero_time_counter_reset_and_overflow() {
        assert_eq!(
            (
                activity_rate(10, 20, Duration::from_nanos(1)),
                activity_rate(20, 10, Duration::from_secs(1)),
                activity_rate(0, u64::MAX, Duration::from_millis(1)),
            ),
            (0, 0, u64::MAX)
        );
    }

    #[test]
    fn first_activity_observation_only_establishes_the_baseline() {
        let mut app = App::new();
        app.record_activity(recorder_statistics_with_total(10));

        assert_eq!(app.activity_samples, VecDeque::new());
    }

    #[test]
    fn zero_activity_after_the_baseline_is_retained() {
        let mut app = App::new();
        app.record_activity(recorder_statistics_with_total(10));
        app.record_activity(recorder_statistics_with_total(10));

        assert_eq!(
            app.activity_samples
                .iter()
                .map(|sample| sample.events_per_second)
                .collect::<Vec<_>>(),
            vec![0]
        );
    }

    #[test]
    fn activity_history_is_bounded() {
        let mut app = App::new();
        for total in 0..=MAX_ACTIVITY_SAMPLES as u64 + 1 {
            app.record_activity(recorder_statistics_with_total(total));
        }

        assert_eq!(
            (
                app.activity_samples.len(),
                app.activity_samples.front().map(|sample| sample.total_events),
                app.activity_samples.back().map(|sample| sample.total_events),
            ),
            (MAX_ACTIVITY_SAMPLES, Some(2), Some(MAX_ACTIVITY_SAMPLES as u64 + 1))
        );
    }

    #[test]
    fn capture_steps_advance_phase_progress() {
        assert_eq!(
            CaptureStep::ALL.map(|step| (step.index(), step.label(), step.progress())),
            [
                (0, "Capture process snapshot", 1.0 / 6.0),
                (1, "Decode telemetry", 1.0 / 2.0),
                (2, "Save snapshot file", 5.0 / 6.0),
            ]
        );
    }

    #[test]
    fn failed_snapshot_capture_is_available_to_content_panels() {
        let mut app = connected_app(MonitorTab::Info);
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);

        app.finish_snapshot_capture(Err("snapshot decode failed".into()));

        assert_eq!(app.snapshot_error.as_deref(), Some("snapshot decode failed"));
    }

    #[test]
    fn clear_preserves_the_captured_view_and_resets_activity_baselines() {
        let mut app = connected_app(MonitorTab::Info);
        assert!(connected_snapshot_ptr(&Screen::Browse).is_none());
        let snapshot_before = connected_snapshot_ptr(&app.screen).unwrap();
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
        app.record_activity(RecorderStatistics {
            total_events: 100,
            ..Default::default()
        });
        app.record_activity(RecorderStatistics {
            total_events: 110,
            ..Default::default()
        });
        let (sender, receiver) = unbounded();
        app.capture_receiver = Some(receiver);
        sender
            .send(CaptureMessage::Recording(Ok(RecordingConfiguration::default())))
            .unwrap();
        sender.send(CaptureMessage::Cleared(Ok(()))).unwrap();
        app.poll_snapshot_capture();
        let snapshot_after = connected_snapshot_ptr(&app.screen).unwrap();
        assert_eq!(snapshot_before, snapshot_after);
        assert!(app.status.contains("Server buffers cleared"));
        assert!(app.activity_samples.is_empty());
        assert!(app.recorder_statistics.is_none());
        assert!(app.activity_observed_at.is_none());
        assert!(app.capture_receiver.is_none());
        assert!(app.capture_started_at.is_none());
    }

    #[test]
    fn stale_capture_and_clear_completions_cannot_mutate_a_new_connection() {
        let mut app = connected_app(MonitorTab::Info);
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
        app.connection_generation += 1;
        app.status = "new connection".into();
        let (sender, receiver) = unbounded();
        app.capture_receiver = Some(receiver);
        sender.send(CaptureMessage::Recording(Err("old connection failed".into()))).unwrap();
        sender.send(CaptureMessage::Cleared(Err("old clear failed".into()))).unwrap();
        app.poll_snapshot_capture();
        app.finish_snapshot_capture(Err("old capture failed".into()));
        assert_eq!(
            (app.status.as_str(), app.recording_unknown, app.snapshot_error),
            ("new connection", false, None)
        );
    }

    #[test]
    fn failed_reconciliation_marks_state_unknown_without_claiming_deallocation() {
        let mut app = connected_app(MonitorTab::Info);
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
        app.reconcile_recording(Err("connection lost".into()));
        app.finish_snapshot_capture(Err("stop response lost".into()));
        app.handle_key(KeyCode::Char('c'));
        assert!(app.recording_unknown);
        assert_eq!(app.status, "stop response lost");
        assert!(app.recording_configuration_popup.is_none());
    }

    #[test]
    fn lifecycle_keys_are_blocked_by_configuration_and_modal_drafts() {
        let mut app = connected_app(MonitorTab::Info);
        let (_sender, receiver) = unbounded();
        app.recording_receiver = Some(receiver);
        for key in ['s', 'C'] {
            app.handle_key(KeyCode::Char(key));
        }
        assert!(app.capture_receiver.is_none());
        app.recording_receiver = None;
        app.handle_key(KeyCode::Char('c'));
        let draft = app.recording_configuration_popup;
        for key in ['s', 'C', 'd'] {
            app.handle_key(KeyCode::Char(key));
        }
        assert_eq!(app.recording_configuration_popup, draft);
        assert_eq!(app.capture_mode, CaptureMode::Continue);
        assert!(app.capture_receiver.is_none());
        app.recording_configuration_popup = None;
        app.handle_key(KeyCode::F(1));
        for key in ['s', 'C', 'd'] {
            app.handle_key(KeyCode::Char(key));
        }
        assert!(app.capture_receiver.is_none());
        assert_eq!(app.capture_mode, CaptureMode::Continue);
    }

    #[test]
    fn stop_worker_reconciles_server_policy_after_a_capture_error() {
        use seismograph_protocol::message::{Request, Response};
        use seismograph_protocol::monitor::MonitorEndpoint;
        use seismograph_protocol::transport::Listener;
        use seismograph_protocol::{read_request, write_response};

        let (io, _) = MonitorIo::new_mocked();
        let directory = seismograph_protocol::discovery::Directory::current(&io).unwrap();
        let owner = io.current_owner().unwrap();
        let process_id = io.process_id();
        let instance_id = io.instance_id().unwrap();
        let descriptor = MonitorDescriptor {
            name: "worker".into(),
            instance: None,
            process_id,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
            owner,
        };
        let listener = Listener::bind(&io, &descriptor).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (sender, receiver) = unbounded();

        thread::scope(|scope| {
            let worker = scope.spawn(|| capture_connected_snapshot(&io, &descriptor, CaptureMode::Stop, &sender));
            for stop in [true, false] {
                let mut stream = loop {
                    match listener.accept() {
                        Ok(stream) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(!worker.is_finished(), "capture returned before completing policy reconciliation");
                            thread::yield_now();
                        }
                        Err(error) => panic!("scripted accept failed: {error}"),
                    }
                };
                assert_eq!(read_request(&mut stream).unwrap(), (1, Request::Hello));
                write_response(
                    &mut stream,
                    1,
                    &Response::Hello {
                        instance_id,
                        recording: RecordingConfiguration::default(),
                    },
                )
                .unwrap();
                if stop {
                    let request = read_request(&mut stream).unwrap();
                    assert_eq!(request, (2, Request::CaptureSnapshotAndStop));
                    write_response(&mut stream, 2, &Response::Error("source failed after recorder cleanup".into())).unwrap();
                }
            }
            let error = worker.join().unwrap().err().unwrap();

            assert_eq!(error, "monitor rejected the request: source failed after recorder cleanup");
            assert!(matches!(
                receiver.try_recv().unwrap(),
                CaptureMessage::Progress(CaptureStep::Capture)
            ));
            assert!(matches!(receiver.try_recv().unwrap(), CaptureMessage::Recording(Ok(configuration))
                if configuration == RecordingConfiguration::default()));
            assert!(receiver.try_recv().err().unwrap().is_empty());
        });
    }

    #[test]
    fn live_capture_prepares_a_queryable_model_and_preserves_capture_time_and_saved_bytes() {
        use seismograph_protocol::message::{Request, Response};
        use seismograph_protocol::monitor::MonitorEndpoint;
        use seismograph_protocol::transport::Listener;
        use seismograph_protocol::{read_request, write_response};

        let payload = crate::mimalloc_view::fixture::snapshot();
        let source = crate::mimalloc_view::fixture::source(&payload);
        let bytes = crate::mimalloc_view::fixture::container(std::slice::from_ref(&source));
        let (io, control) = MonitorIo::new_mocked();
        control.advance_time(Duration::from_secs(3));
        let captured_at = io.system_time();
        let captured_instant = io.instant();
        let directory = seismograph_protocol::discovery::Directory::current(&io).unwrap();
        let owner = io.current_owner().unwrap();
        let process_id = io.process_id();
        let instance_id = io.instance_id().unwrap();
        let descriptor = MonitorDescriptor {
            name: "model".into(),
            instance: None,
            process_id,
            instance_id,
            endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
            owner,
        };
        let listener = Listener::bind(&io, &descriptor).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (sender, _receiver) = unbounded();

        let outcome = thread::scope(|scope| {
            let worker = scope.spawn(|| capture_connected_snapshot(&io, &descriptor, CaptureMode::Continue, &sender));
            let mut stream = loop {
                match listener.accept() {
                    Ok(stream) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(!worker.is_finished(), "capture returned before requesting the snapshot");
                        thread::yield_now();
                    }
                    Err(error) => panic!("scripted accept failed: {error}"),
                }
            };
            assert_eq!(read_request(&mut stream).unwrap(), (1, Request::Hello));
            write_response(
                &mut stream,
                1,
                &Response::Hello {
                    instance_id,
                    recording: RecordingConfiguration::default(),
                },
            )
            .unwrap();
            assert_eq!(
                read_request(&mut stream).unwrap(),
                (2, Request::CaptureSnapshot(SnapshotOptions::default())),
            );
            write_response(&mut stream, 2, &Response::Snapshot(bytes.clone())).unwrap();
            worker.join().unwrap().unwrap()
        });

        assert_eq!(
            (outcome.snapshot.captured_at, outcome.snapshot.captured_instant),
            (Some(captured_at), Some(captured_instant)),
        );
        assert_eq!(outcome.snapshot.mimalloc.as_deref(), Some(&payload));
        assert!(outcome.snapshot.heap_error.is_none());
        assert_eq!(outcome.snapshot.model_view().capture().sources()[0].data, source.data);
        assert_eq!(
            control.file_bytes(&std::path::Path::new(".").join(format!("model-{process_id}-3000000000.seismograph"))),
            Some(bytes),
        );
    }

    #[test]
    fn successful_snapshot_capture_resets_views_and_installs_snapshot() {
        let mut app = connected_app(MonitorTab::Info);
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
        app.heap_view.focus = HeapFocus::Hotspots;
        app.allocation_view.selected = 3;
        app.thread_view.focus = ThreadFocus::Objects;
        app.runtime_view.focus = RuntimeWorkersFocus::Blocking;
        app.runtime_view.section = RuntimeSectionFocus::GroupTasks;
        app.io_view.focus = IoFocus::Operations;
        app.cache_view.focus = CacheFocus::Operations;
        app.hotspot_view.selected = 3;
        app.finish_snapshot_capture(Ok(CaptureOutcome {
            snapshot: empty_capture(),
            status: "saved".into(),
        }));

        assert_eq!(
            (
                connected_fields(&app.screen).unwrap().3,
                app.heap_view,
                app.allocation_view,
                app.thread_view,
                app.runtime_view,
                app.io_view,
                app.cache_view,
                app.hotspot_view,
                app.status.as_str(),
            ),
            (
                true,
                HeapViewState::new(),
                AllocationViewState::new(),
                ThreadViewState::new(),
                RuntimeViewState::new(),
                IoViewState::new(),
                CacheViewState::new(),
                HotspotViewState::new(),
                "saved",
            )
        );
    }

    #[test]
    fn refreshing_without_mimalloc_discards_its_previous_drilldown() {
        let mut view = HeapViewState::new();
        view.backend = AllocatorBackend::Mimalloc;
        view.mimalloc.root = 2;
        view.mimalloc.selected_owner = Some(11);
        view.mimalloc.class = 73;
        view.mimalloc.scroll = 9;
        view.mimalloc.depth = super::super::mimalloc_ui::Depth::Detail;

        view.refresh_native(&empty_capture());

        assert_eq!(view.backend, AllocatorBackend::Snmalloc);
        assert_eq!(view.mimalloc, super::super::mimalloc_ui::Navigation::default());
    }

    #[test]
    fn backend_keys_switch_only_when_both_allocator_sources_are_available() {
        let native = crate::mimalloc_view::fixture::source(&crate::native_view::fixture::snapshot().into());
        let mimalloc = crate::mimalloc_view::fixture::source(&crate::mimalloc_view::fixture::snapshot());
        let capture_with = |sources| {
            super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
                sources,
                ..Default::default()
            })
            .unwrap()
        };
        let capture = capture_with(vec![native.clone(), mimalloc.clone()]);
        let mut view = HeapViewState::new();

        assert!(!handle_heap_key(KeyCode::Null, &mut view, Some(&capture), 100));
        assert_eq!(view.backend, AllocatorBackend::Snmalloc);
        assert!(handle_heap_key(KeyCode::Char('b'), &mut view, Some(&capture), 100));
        assert_eq!(view.backend, AllocatorBackend::Mimalloc);
        assert!(handle_heap_key(KeyCode::Down, &mut view, Some(&capture), 100));
        assert_eq!(view.mimalloc.root, 1);
        assert!(handle_heap_key(KeyCode::Char('b'), &mut view, Some(&capture), 100));
        assert_eq!(view.backend, AllocatorBackend::Snmalloc);

        let capture = capture_with(vec![mimalloc]);
        assert!(!handle_heap_key(KeyCode::Null, &mut view, Some(&capture), 100));
        assert_eq!(view.backend, AllocatorBackend::Mimalloc);
        assert!(!handle_heap_key(KeyCode::Char('b'), &mut view, Some(&capture), 100));
        assert_eq!(view.backend, AllocatorBackend::Mimalloc);

        let capture = capture_with(vec![native]);
        assert!(!handle_heap_key(KeyCode::Char('b'), &mut view, Some(&capture), 100));
        assert_eq!(view.backend, AllocatorBackend::Snmalloc);
    }

    #[test]
    fn snapshot_capture_messages_cover_progress_completion_and_closed_worker() {
        let mut app = connected_app(MonitorTab::Info);
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
        let (sender, receiver) = unbounded();
        app.capture_receiver = Some(receiver);
        sender.send(CaptureMessage::Progress(CaptureStep::Decode)).unwrap();
        sender.send(CaptureMessage::Complete(Err("decode failed".into()))).unwrap();
        app.poll_snapshot_capture();
        assert_eq!((app.capture_step, app.snapshot_error.as_deref()), (None, Some("decode failed")));

        let (sender, receiver) = unbounded::<CaptureMessage>();
        drop(sender);
        app.capture_receiver = Some(receiver);
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
        app.poll_snapshot_capture();
        assert_eq!(app.snapshot_error.as_deref(), Some("Snapshot capture worker stopped unexpectedly"));
    }

    #[test]
    fn worker_receivers_distinguish_empty_closed_and_available_channels() {
        let (capture_sender, capture_receiver) = unbounded();
        assert!(matches!(receive_capture_message(Some(&capture_receiver)), Ok(None)));
        capture_sender.send(CaptureMessage::Progress(CaptureStep::Save)).unwrap();
        assert!(matches!(
            receive_capture_message(Some(&capture_receiver)),
            Ok(Some(CaptureMessage::Progress(CaptureStep::Save)))
        ));
        drop(capture_sender);
        assert!(matches!(
            receive_capture_message(Some(&capture_receiver)),
            Err(error) if error == "Snapshot capture worker stopped unexpectedly"
        ));
        assert!(matches!(receive_capture_message(None), Ok(None)));

        let (worker_sender, worker_receiver) = unbounded();
        assert!(receive_worker_result::<u64>(Some(&worker_receiver), "test").is_none());
        worker_sender.send(Ok(42)).unwrap();
        assert_eq!(receive_worker_result(Some(&worker_receiver), "test"), Some(Ok(42)));
        drop(worker_sender);
        assert_eq!(
            receive_worker_result::<u64>(Some(&worker_receiver), "test"),
            Some(Err("test worker stopped unexpectedly".into()))
        );
        assert_eq!(receive_worker_result::<u64>(None, "test"), None);
    }

    #[test]
    fn discovery_messages_preserve_selection_and_handle_errors() {
        let mut app = App::new();
        app.instances = vec![Instance {
            descriptor: descriptor(2),
            recording: RecordingConfiguration::default(),
            server_version: None,
        }];
        let (sender, receiver) = unbounded();
        sender
            .send(Ok(vec![
                Instance {
                    descriptor: descriptor(1),
                    recording: RecordingConfiguration::default(),
                    server_version: None,
                },
                Instance {
                    descriptor: descriptor(2),
                    recording: RecordingConfiguration::default(),
                    server_version: None,
                },
            ]
            .into()))
            .unwrap();
        app.discovery_receiver = Some(receiver);
        app.poll_discovery();
        assert_eq!((app.selected, app.status.as_str()), (1, "2 application(s) available"));

        let (sender, receiver) = unbounded();
        sender.send(Ok(Discovery::default())).unwrap();
        app.discovery_receiver = Some(receiver);
        app.poll_discovery();
        assert_eq!(app.status, "No reachable Seismograph monitors found");

        let (sender, receiver) = unbounded();
        sender.send(Err("discovery failed".into())).unwrap();
        app.discovery_receiver = Some(receiver);
        app.poll_discovery();
        assert_eq!(app.status, "discovery failed");

        let (sender, receiver) = unbounded::<Result<Discovery, String>>();
        drop(sender);
        app.discovery_receiver = Some(receiver);
        app.poll_discovery();
        assert_eq!(app.status, "Monitor discovery worker stopped unexpectedly");
    }

    #[test]
    fn discovery_results_are_ignored_after_connecting() {
        let mut app = connected_app(MonitorTab::Info);
        let (sender, receiver) = unbounded();
        sender.send(Ok(Discovery::default())).unwrap();
        app.discovery_receiver = Some(receiver);
        app.poll_discovery();

        assert!(matches!(app.screen, Screen::Connected { .. }));
    }

    #[test]
    fn discovery_warnings_do_not_hide_reachable_monitors() {
        let mut app = App::new();
        let (sender, receiver) = unbounded();
        sender
            .send(Ok(Discovery {
                instances: vec![Instance {
                    descriptor: descriptor(1),
                    recording: RecordingConfiguration::default(),
                    server_version: None,
                }],
                warnings: vec!["invalid descriptor".into()],
            }))
            .unwrap();
        app.discovery_receiver = Some(receiver);
        app.poll_discovery();
        assert_eq!(app.instances.len(), 1);
        assert_eq!(app.status, "1 application(s) available; 1 discovery warning(s): invalid descriptor");
    }

    #[test]
    fn detailed_statistics_refresh_without_capture_and_info_navigation_keeps_thread_identity() {
        use seismograph_protocol::message::{EventClassCounts, RecorderActivity, ThreadRecorderStatistics};
        let mut app = connected_app(MonitorTab::Info);
        if let Screen::Connected { snapshot, .. } = &mut app.screen {
            *snapshot = None;
        }
        let activity = |session_id, ids: &[u64]| RecorderActivity {
            session_id,
            statistics: recorder_statistics_with_total(100),
            class_events: EventClassCounts {
                general_events: 100,
                ..EventClassCounts::default()
            },
            threads: ids
                .iter()
                .map(|&thread_id| ThreadRecorderStatistics {
                    thread_id,
                    name: format!("worker-{thread_id}"),
                    total_events: 100,
                    retained_events: 64,
                    lost_events: 36,
                    event_capacity: 64,
                    ..ThreadRecorderStatistics::default()
                })
                .collect(),
        };
        let (sender, receiver) = unbounded();
        sender.send(Ok(activity(1, &[2, 4, 8]))).unwrap();
        app.statistics_receiver = Some(receiver);
        app.poll_recorder_statistics();
        assert!(matches!(app.screen, Screen::Connected { snapshot: None, .. }));
        assert_eq!(app.live_activity.availability, super::super::live_activity::Availability::Supported);
        app.handle_key(KeyCode::Down);
        assert_eq!(app.info_thread_selected, 1);
        app.record_recorder_update(activity(1, &[1, 2, 4, 8]));
        assert_eq!(app.live_activity.threads[app.info_thread_selected].statistics.thread_id, 4);
        app.handle_key(KeyCode::End);
        assert_eq!(app.info_thread_selected, 3);
        app.handle_key(KeyCode::Home);
        app.handle_key(KeyCode::PageDown);
        assert_eq!(app.info_thread_selected, 3);
        app.handle_key(KeyCode::PageUp);
        assert_eq!(app.info_thread_selected, 0);
        app.handle_key(KeyCode::Tab);
        assert!(matches!(
            app.screen,
            Screen::Connected {
                tab: MonitorTab::Hotspots,
                ..
            }
        ));
        app.record_recorder_update(activity(2, &[4]));
        assert!(app.live_activity.samples.is_empty() && app.activity_samples.is_empty());
    }

    #[test]
    fn statistics_messages_record_activity_and_handle_errors() {
        let mut app = connected_app(MonitorTab::Info);
        let (sender, receiver) = unbounded();
        sender.send(Ok(recorder_update_with_total(10))).unwrap();
        app.statistics_receiver = Some(receiver);
        app.poll_recorder_statistics();
        assert_eq!(app.recorder_statistics.as_ref().map(|value| value.total_events), Some(10));

        let (sender, receiver) = unbounded();
        sender.send(Err("statistics failed".into())).unwrap();
        app.statistics_receiver = Some(receiver);
        app.poll_recorder_statistics();
        assert_eq!(app.status, "statistics failed");
        assert!(app.live_activity.stale);

        let (sender, receiver) = unbounded::<Result<RecorderUpdate, String>>();
        drop(sender);
        app.statistics_receiver = Some(receiver);
        app.poll_recorder_statistics();
        assert_eq!(app.status, "Recorder statistics worker stopped unexpectedly");
    }

    #[test]
    fn queued_statistics_are_discarded_during_capture() {
        let mut app = connected_app(MonitorTab::Info);
        app.recorder_statistics = Some(recorder_statistics_with_total(1));
        app.recording_unknown = true;
        let original_recording = connected_fields(&app.screen).unwrap().1;
        let (_capture_sender, capture_receiver) = unbounded::<CaptureMessage>();
        app.capture_receiver = Some(capture_receiver);
        let (sender, receiver) = unbounded();
        let mut stale = recorder_statistics_with_total(10);
        stale.recording.io.enabled = !original_recording.io.enabled;
        sender
            .send(Ok(RecorderUpdate {
                statistics: stale,
                ..RecorderUpdate::default()
            }))
            .unwrap();
        app.statistics_receiver = Some(receiver);

        app.poll_recorder_statistics();

        assert_eq!(
            (
                app.statistics_receiver.is_none(),
                app.recorder_statistics.map(|statistics| statistics.total_events),
                app.recording_unknown,
                connected_fields(&app.screen).unwrap().1,
                app.activity_samples.len(),
            ),
            (true, Some(1), true, original_recording, 0)
        );
    }

    #[test]
    fn recording_configuration_messages_update_the_connected_instance() {
        let mut app = connected_app(MonitorTab::Info);
        app.poll_recording_configuration();
        app.recorder_statistics = Some(recorder_statistics_with_total(1));
        let mut configuration = RecordingConfiguration::default();
        configuration.io.enabled = true;
        configuration.event_capacity_per_thread = 128;
        let (sender, receiver) = unbounded();
        sender
            .send(Ok(RecordingUpdate {
                descriptor: descriptor(1),
                configuration,
            }))
            .unwrap();
        app.recording_receiver = Some(receiver);

        app.poll_recording_configuration();

        assert_eq!(
            (
                connected_fields(&app.screen).map(|(_, recording, _, _)| recording.io.enabled),
                app.recorder_statistics.map(|statistics| statistics.event_capacity_per_thread),
            ),
            (Some(true), Some(128))
        );

        let (sender, receiver) = unbounded();
        sender
            .send(Ok(RecordingUpdate {
                descriptor: descriptor(2),
                configuration: RecordingConfiguration::default(),
            }))
            .unwrap();
        app.recording_receiver = Some(receiver);
        app.poll_recording_configuration();
        assert!(connected_fields(&app.screen).unwrap().1.io.enabled);

        let (sender, receiver) = unbounded();
        sender.send(Err("configuration failed".into())).unwrap();
        app.recording_receiver = Some(receiver);
        app.poll_recording_configuration();
        assert_eq!(app.status, "configuration failed");
    }

    #[test]
    fn recording_configuration_apply_starts_a_worker() {
        let mut app = connected_app(MonitorTab::Info);
        let mut configuration = RecordingConfiguration::default();
        configuration.io.enabled = true;

        app.apply_recording_configuration_with(configuration, |_descriptor, configuration| Ok(configuration));
        let result = app.recording_receiver.take().unwrap().recv_timeout(Duration::from_secs(1)).unwrap();

        assert_eq!(
            (app.recording_configuration_popup, result.is_ok(), app.status.as_str(),),
            (None, true, "Applying recording configuration...")
        );
    }

    #[test]
    fn recording_configuration_apply_is_ignored_while_another_operation_is_active() {
        let mut app = connected_app(MonitorTab::Info);
        let (_sender, receiver) = unbounded::<CaptureMessage>();
        app.capture_receiver = Some(receiver);

        app.apply_recording_configuration_with(RecordingConfiguration::default(), |_, _| panic!("overlapping recording write"));

        assert!(app.recording_receiver.is_none());
    }

    #[test]
    fn live_recording_refresh_preserves_popup_edits() {
        let mut app = connected_app(MonitorTab::Info);
        let mut draft = RecordingConfigurationPopup::new(RecordingConfiguration::default());
        RecordingConfigurationField::AllocationRecording.adjust(&mut draft, 1);
        app.recording_configuration_popup = Some(draft);
        let mut statistics = recorder_statistics_with_total(10);
        statistics.recording.cache.enabled = true;
        statistics.recording.io.capture_backtraces = true;
        let (sender, receiver) = unbounded();
        sender
            .send(Ok(RecorderUpdate {
                statistics,
                ..RecorderUpdate::default()
            }))
            .unwrap();
        app.statistics_receiver = Some(receiver);

        app.poll_recorder_statistics();

        assert_eq!(
            (
                connected_fields(&app.screen).unwrap().1,
                app.recorder_statistics,
                app.recording_configuration_popup,
            ),
            (statistics.recording, Some(statistics), Some(draft))
        );
    }

    #[test]
    fn recording_write_invalidates_older_reads_and_pauses_refresh() {
        let mut app = connected_app(MonitorTab::Info);
        let (statistics_sender, statistics_receiver) = unbounded();
        statistics_sender.send(Ok(recorder_update_with_total(10))).unwrap();
        app.statistics_receiver = Some(statistics_receiver);
        let (_sender, receiver) = unbounded();
        app.finish_start_recording_configuration(receiver, Ok(()));

        app.refresh_with(|| panic!("connected discovery"), |_| panic!("read during write"));
        app.poll_recorder_statistics();

        assert_eq!((app.statistics_receiver.is_none(), app.recorder_statistics), (true, None));
    }

    #[test]
    fn reconnect_discards_previous_statistics_and_write_completion() {
        let mut app = connected_app(MonitorTab::Info);
        app.instances.push(Instance {
            descriptor: descriptor(1),
            recording: RecordingConfiguration::default(),
            server_version: None,
        });
        let (statistics_sender, statistics_receiver) = unbounded();
        statistics_sender.send(Ok(recorder_update_with_total(10))).unwrap();
        app.statistics_receiver = Some(statistics_receiver);
        let (sender, receiver) = unbounded();
        let mut configuration = RecordingConfiguration::default();
        configuration.io.enabled = true;
        sender
            .send(Ok(RecordingUpdate {
                descriptor: descriptor(1),
                configuration,
            }))
            .unwrap();
        app.finish_start_recording_configuration(receiver, Ok(()));
        // Keep Escape's automatic discovery deterministic and local.
        let (_discovery_sender, discovery_receiver) = unbounded();
        app.discovery_receiver = Some(discovery_receiver);

        app.handle_key(KeyCode::Esc);
        app.handle_key(KeyCode::Enter);
        app.poll_recorder_statistics();
        app.poll_recording_configuration();

        assert_eq!(
            (
                connected_fields(&app.screen).unwrap().1,
                app.recorder_statistics,
                app.status.as_str()
            ),
            (RecordingConfiguration::default(), None, "")
        );
    }

    #[test]
    fn failed_recording_write_schedules_authoritative_refresh() {
        let mut app = connected_app(MonitorTab::Info);
        app.next_refresh = Instant::now() + Duration::from_mins(1);
        let (sender, receiver) = unbounded();
        sender.send(Err("recording update failed".into())).unwrap();
        app.finish_start_recording_configuration(receiver, Ok(()));

        app.poll_recording_configuration();

        assert_eq!(
            (
                app.next_refresh <= Instant::now(),
                app.recording_receiver.is_none(),
                app.status.as_str()
            ),
            (true, true, "recording update failed")
        );
    }

    #[test]
    fn changing_instances_discards_queued_statistics() {
        let mut app = connected_app(MonitorTab::Info);
        app.instances.push(Instance {
            descriptor: descriptor(2),
            recording: RecordingConfiguration::default(),
            server_version: None,
        });
        let (sender, receiver) = unbounded();
        sender.send(Ok(recorder_update_with_total(10))).unwrap();
        app.statistics_receiver = Some(receiver);
        let (_discovery_sender, discovery_receiver) = unbounded();
        app.discovery_receiver = Some(discovery_receiver);

        app.handle_key(KeyCode::Esc);
        app.handle_key(KeyCode::Enter);
        app.poll_recorder_statistics();

        assert_eq!(
            (connected_fields(&app.screen).unwrap().0, app.recorder_statistics),
            (descriptor(2).instance_id, None)
        );
    }

    #[test]
    fn recording_worker_uses_readback_instead_of_requested_configuration() {
        let mut app = connected_app(MonitorTab::Info);
        let authoritative = RecordingConfiguration {
            event_capacity_per_thread: 128,
            ..RecordingConfiguration::default()
        };
        app.apply_recording_configuration_with(RecordingConfiguration::default(), move |_, _| Ok(authoritative));
        let receiver = app.recording_receiver.take().unwrap();
        let result = receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(result.unwrap().configuration, authoritative);
    }

    #[test]
    fn on_preset_enables_backtraces_without_sampling() {
        let mut configuration = RecordingConfiguration::default();
        configuration.allocations.enabled = true;
        configuration.allocations.capture_backtraces = true;
        configuration.allocations.sampling_one_in = 8;
        let mut popup = RecordingConfigurationPopup::new(configuration);
        RecordingConfigurationField::AllocationRecording.adjust(&mut popup, -1);

        assert_eq!(
            (
                RecordingConfigurationField::AllocationRecording.value(popup),
                popup.configuration().allocations,
            ),
            (
                "on".to_owned(),
                seismograph_protocol::message::RecordingPolicy {
                    enabled: true,
                    capture_backtraces: true,
                    sampling_one_in: 1,
                },
            )
        );
    }

    #[test]
    fn every_on_preset_records_all_events_with_backtraces_and_reads_back_as_on() {
        let actual = [
            (RecordingConfigurationField::AllocationRecording, RecorderKind::Allocations),
            (RecordingConfigurationField::GeneralRecording, RecorderKind::General),
            (RecordingConfigurationField::ArcDereferenceRecording, RecorderKind::ArcDereferences),
            (RecordingConfigurationField::RuntimeTaskRecording, RecorderKind::RuntimeTasks),
            (RecordingConfigurationField::IoRecording, RecorderKind::Io),
            (RecordingConfigurationField::CacheRecording, RecorderKind::Cache),
        ]
        .map(|(field, recorder)| {
            let mut popup = RecordingConfigurationPopup::new(RecordingConfiguration::default());
            field.adjust(&mut popup, 1);
            let configuration = popup.configuration();
            let readback = RecordingConfigurationPopup::new(configuration);
            (
                recorder_policy(configuration, recorder),
                field.value(readback),
                readback.configuration() == configuration,
            )
        });
        assert_eq!(
            actual,
            std::array::from_fn(|_| (
                seismograph_protocol::message::RecordingPolicy {
                    enabled: true,
                    capture_backtraces: true,
                    sampling_one_in: 1,
                },
                "on".to_owned(),
                true,
            ))
        );
    }

    #[test]
    fn sampled_or_stackless_recording_is_custom() {
        let policies = [
            seismograph_protocol::message::RecordingPolicy {
                enabled: true,
                capture_backtraces: false,
                sampling_one_in: 1,
            },
            seismograph_protocol::message::RecordingPolicy {
                enabled: true,
                capture_backtraces: true,
                sampling_one_in: 8,
            },
        ];
        assert_eq!(policies.map(recording_policy_label), ["custom", "custom"]);
    }

    #[test]
    fn recording_configuration_worker_start_failure_is_reported() {
        let mut app = connected_app(MonitorTab::Info);
        let (_sender, receiver) = unbounded();

        app.finish_start_recording_configuration(receiver, Err(std::io::Error::other("worker unavailable")));

        assert_eq!(app.status, "failed to start recording configuration worker: worker unavailable");
        assert!(app.recording_receiver.is_none());
    }

    #[test]
    fn snapshot_capture_does_not_block_tab_navigation() {
        let mut app = App::new();
        let (_sender, receiver) = unbounded();
        app.capture_receiver = Some(receiver);
        app.screen = Screen::Connected {
            descriptor: MonitorDescriptor {
                name: "test".into(),
                instance: None,
                process_id: 1,
                instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),

                owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

                endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                    &std::env::temp_dir(),
                    &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                    1,
                    seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),
                ),
            },
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Heaps,
            snapshot: None,
        };

        app.handle_key(KeyCode::Right);

        assert_eq!(connected_fields(&app.screen).unwrap().2, MonitorTab::Allocations);
    }

    #[test]
    fn primitive_enter_and_backspace_move_between_levels() {
        let mut view = PrimitiveViewState::new();
        handle_primitive_key(KeyCode::Enter, &mut view, None);
        handle_primitive_key(KeyCode::Enter, &mut view, None);
        handle_primitive_key(KeyCode::Backspace, &mut view, None);

        assert_eq!(view.focus, PrimitiveFocus::Operations);
    }

    #[test]
    fn primitive_keys_cover_navigation_sorting_filtering_and_scroll() {
        let mut view = PrimitiveViewState::new();
        view.primitive_selected = 2;
        view.operation_selected = 2;
        view.hotspot_selected = 2;
        view.stack_scroll = 2;
        for key in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Char('['),
            KeyCode::Char(']'),
            KeyCode::Char('r'),
            KeyCode::Char('f'),
            KeyCode::Backspace,
            KeyCode::Backspace,
        ] {
            assert!(handle_primitive_key(key, &mut view, None));
        }
        assert!(!handle_primitive_key(KeyCode::Backspace, &mut view, None));
        assert!(!handle_primitive_key(KeyCode::Char('x'), &mut view, None));
        assert!(!view.hotspot_descending);
    }

    #[test]
    fn runtime_and_runtime_task_tabs_preserve_runtime_selection() {
        let mut app = App::offline("capture.seismograph".into());
        if let Screen::Offline { tab, .. } = &mut app.screen {
            *tab = MonitorTab::Runtime;
        }
        app.runtime_view.focus = RuntimeWorkersFocus::Blocking;
        app.runtime_view.runtime_selected = 2;
        app.handle_key(KeyCode::Tab);
        assert!(matches!(
            app.screen,
            Screen::Offline {
                tab: MonitorTab::RuntimeTask,
                ..
            }
        ));
        app.handle_key(KeyCode::BackTab);
        assert!(matches!(
            app.screen,
            Screen::Offline {
                tab: MonitorTab::Runtime,
                ..
            }
        ));
        assert_eq!(
            (app.runtime_view.focus, app.runtime_view.runtime_selected),
            (RuntimeWorkersFocus::Blocking, 2)
        );
    }

    #[test]
    fn runtime_keys_cover_stable_panel_navigation() {
        let mut view = RuntimeViewState::new();
        assert!(handle_runtime_key(KeyCode::Char('b'), &mut view, None));
        assert_eq!(view.focus, RuntimeWorkersFocus::Blocking);
        assert!(handle_runtime_key(KeyCode::Enter, &mut view, None));
        assert_eq!(view.section, RuntimeSectionFocus::TaskTypes);
        assert!(handle_runtime_key(KeyCode::Enter, &mut view, None));
        assert_eq!(view.section, RuntimeSectionFocus::GroupTasks);
        assert!(handle_runtime_key(KeyCode::Backspace, &mut view, None));
        assert_eq!(view.section, RuntimeSectionFocus::TaskTypes);
        assert!(!handle_runtime_key(KeyCode::Char('x'), &mut view, None));

        let original = RuntimeViewState::new();
        let mut unchanged = original;
        assert!(!handle_runtime_key(KeyCode::Tab, &mut unchanged, None));
        assert_eq!(unchanged, original);
    }

    #[test]
    fn stale_and_failed_background_messages_are_discarded_or_reported() {
        let mut app = connected_app(MonitorTab::Info);
        let (sender, receiver) = unbounded();
        sender.send(Ok(recorder_update_with_total(1))).unwrap();
        app.statistics_receiver = Some(receiver);
        app.screen = Screen::Browse;
        app.poll_recorder_statistics();
        assert!(app.recorder_statistics.is_none());

        app = connected_app(MonitorTab::Info);
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
        app.capture_generation = app.connection_generation;
        app.clear_in_progress = true;
        let (sender, receiver) = unbounded::<CaptureMessage>();
        drop(sender);
        app.capture_receiver = Some(receiver);
        app.poll_snapshot_capture();
        assert!(app.status.contains("Clear failed"));

        app = connected_app(MonitorTab::Info);
        app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
        app.capture_generation = app.connection_generation.wrapping_add(1);
        app.finish_snapshot_capture(Ok(CaptureOutcome {
            snapshot: empty_capture(),
            status: "stale".into(),
        }));
        assert_ne!(app.status, "stale");
    }

    #[test]
    fn clear_key_starts_the_connected_clear_worker() {
        let mut app = connected_app(MonitorTab::Info);

        app.handle_key(KeyCode::Char('C'));

        assert!(app.clear_in_progress);
    }

    #[test]
    fn io_and_cache_keys_move_between_summary_and_operation_views() {
        let mut io = IoViewState::new();
        let mut cache = CacheViewState::new();
        io.resource_selected = 2;
        cache.tier_selected = 2;
        assert!(handle_io_key(KeyCode::Up, &mut io, None));
        assert!(handle_cache_key(KeyCode::Up, &mut cache, None));
        assert_eq!((io.resource_selected, cache.tier_selected), (1, 1));
        io = IoViewState::new();
        cache = CacheViewState::new();
        for key in [KeyCode::Down, KeyCode::Enter, KeyCode::Down, KeyCode::Up, KeyCode::Backspace] {
            assert!(handle_io_key(key, &mut io, None));
            assert!(handle_cache_key(key, &mut cache, None));
        }
        assert_eq!((io, cache), (IoViewState::new(), CacheViewState::new()));
        assert!(!handle_io_key(KeyCode::Backspace, &mut io, None));
        assert!(!handle_cache_key(KeyCode::Backspace, &mut cache, None));
    }

    fn recorder_update_with_total(total_events: u64) -> RecorderUpdate {
        RecorderUpdate {
            statistics: recorder_statistics_with_total(total_events),
            class_events: seismograph_protocol::message::EventClassCounts {
                general_events: total_events,
                ..Default::default()
            },
            ..RecorderUpdate::default()
        }
    }

    fn recorder_statistics_with_total(total_events: u64) -> RecorderStatistics {
        RecorderStatistics {
            thread_count: 1,
            total_events,
            retained_events: total_events,
            lost_events: 0,
            event_capacity_per_thread: 65_536,
            allocated_bytes: 18 * 1024 * 1024,
            recording: RecordingConfiguration::default(),
        }
    }

    #[test]
    fn thread_enter_and_backspace_move_between_levels() {
        let mut view = ThreadViewState::new();
        handle_thread_key(KeyCode::Enter, &mut view, None);
        handle_thread_key(KeyCode::Enter, &mut view, None);
        handle_thread_key(KeyCode::Enter, &mut view, None);
        handle_thread_key(KeyCode::Backspace, &mut view, None);

        assert_eq!(view.focus, ThreadFocus::Participants);
    }

    #[test]
    fn thread_keys_cover_navigation_filtering_and_scroll() {
        let mut view = ThreadViewState::new();
        view.thread_selected = 2;
        view.operation_selected = 2;
        view.participant_selected = 2;
        view.object_selected = 2;
        view.stack_scroll = 2;
        for key in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Char('f'),
            KeyCode::Backspace,
            KeyCode::Backspace,
            KeyCode::Backspace,
        ] {
            assert!(handle_thread_key(key, &mut view, None));
        }
        assert!(!handle_thread_key(KeyCode::Backspace, &mut view, None));
        assert!(!handle_thread_key(KeyCode::Char('x'), &mut view, None));
    }

    #[test]
    fn progress_reporting_succeeds_and_reports_closed_receiver() {
        let (sender, receiver) = unbounded();
        report_capture_step(&sender, CaptureStep::Save).unwrap();
        assert!(matches!(receiver.try_recv().unwrap(), CaptureMessage::Progress(CaptureStep::Save)));
        drop(receiver);
        assert_eq!(
            report_capture_step(&sender, CaptureStep::Save),
            Err("snapshot progress receiver closed".into())
        );
    }

    #[test]
    fn snapshot_sources_are_selected_by_exact_identifier() {
        for (id, expected) in [
            (seismograph_rallocator::source::ID, Some("invalid rallocator snapshot")),
            (seismograph_rallocator::source::MIMALLOC_ID, Some("invalid rallocator snapshot")),
            (seismograph_runtime::snapshot::source::ID, Some("invalid runtime source payload")),
            (seismograph::snapshot::SourceId::new(999), None),
        ] {
            let decoded = seismograph::snapshot::DecodedSnapshot {
                sources: vec![seismograph::snapshot::SourceSnapshot {
                    id,
                    name: "not-used-for-identification".into(),
                    schema_version: if id == seismograph_runtime::snapshot::source::ID {
                        seismograph_runtime::snapshot::source::SCHEMA_VERSION
                    } else {
                        seismograph_rallocator::snapshot::SCHEMA_VERSION
                    },
                    data: Vec::new(),
                }],
                ..Default::default()
            };
            let result = super::super::snapshot::prepare(decoded);
            assert_eq!(
                result.err().map(|error| error.split(':').next().unwrap().to_owned()),
                expected.map(str::to_owned),
            );
        }
    }

    #[test]
    fn offline_initial_status_reports_loading_before_a_snapshot_arrives() {
        let app = App::offline(PathBuf::from("capture.seismograph"));

        assert_eq!(app.status, "Loading snapshot…");
    }

    #[test]
    fn offline_navigation_never_starts_remote_actions() {
        let mut app = App::offline(PathBuf::from("capture.seismograph"));
        app.finish_offline_load(empty_capture());
        for tab in ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'] {
            app.handle_key(KeyCode::Char(tab));
            for key in ['s', 'r', 'c', 'd', 'C'] {
                assert!(!app.handle_key(KeyCode::Char(key)));
            }
            app.refresh_with(|| panic!("offline discovery"), |_| panic!("offline statistics"));
            app.apply_recording_configuration_with(RecordingConfiguration::default(), |_, _| panic!("offline recording"));
        }
        assert!(matches!(
            app.screen,
            Screen::Offline {
                tab: MonitorTab::Hotspots,
                ..
            }
        ));
        assert_eq!(
            (
                app.capture_receiver.is_none(),
                app.discovery_receiver.is_none(),
                app.statistics_receiver.is_none(),
                app.recording_receiver.is_none(),
                app.recording_configuration_popup.is_none(),
                app.capture_mode,
            ),
            (true, true, true, true, true, CaptureMode::Continue),
        );
        assert!(app.handle_key(KeyCode::Esc));
        assert!(app.handle_key(KeyCode::Char('q')));
    }

    #[test]
    fn offline_navigation_sorting_and_stack_filters_match_monitor() {
        for tab in [
            MonitorTab::Info,
            MonitorTab::Heaps,
            MonitorTab::Allocations,
            MonitorTab::Primitives,
            MonitorTab::Threads,
            MonitorTab::Runtime,
            MonitorTab::RuntimeTask,
            MonitorTab::Io,
            MonitorTab::Cache,
            MonitorTab::Hotspots,
        ] {
            let mut live = connected_app(tab);
            let mut offline = App::offline(PathBuf::from("capture.seismograph"));
            offline.screen = Screen::Offline {
                path: PathBuf::from("capture.seismograph"),
                tab,
                snapshot: Some(empty_capture()),
            };
            for key in [
                KeyCode::Char(']'),
                KeyCode::Char('r'),
                KeyCode::Char('f'),
                KeyCode::Down,
                KeyCode::Enter,
                KeyCode::PageDown,
                KeyCode::Backspace,
                KeyCode::Tab,
                KeyCode::BackTab,
            ] {
                assert_eq!(live.handle_key(key), offline.handle_key(key));
                let state = |app: &App| {
                    (
                        app.heap_view,
                        app.allocation_view,
                        app.primitive_view,
                        app.thread_view,
                        app.runtime_view,
                        app.io_view,
                        app.cache_view,
                    )
                };
                assert_eq!(state(&live), state(&offline), "{tab:?} {key:?}");
            }
        }
    }

    #[test]
    fn keyboard_sorting_routes_to_each_focused_typed_grid() {
        let mut primitive = PrimitiveViewState::new();
        assert!(handle_primitive_key(KeyCode::Char(']'), &mut primitive, None));
        assert_eq!(primitive.type_sort, PrimitiveTypeSort::Type);
        primitive.focus = PrimitiveFocus::Operations;
        assert!(handle_primitive_key(KeyCode::Char(']'), &mut primitive, None));
        assert_eq!(primitive.sort, PrimitiveSort::Objects);
        primitive.focus = PrimitiveFocus::Hotspots;
        assert!(handle_primitive_key(KeyCode::Char('r'), &mut primitive, None));
        assert!(!primitive.hotspot_descending);

        let mut threads = ThreadViewState::new();
        for focus in [
            ThreadFocus::Threads,
            ThreadFocus::Operations,
            ThreadFocus::Participants,
            ThreadFocus::Objects,
        ] {
            threads.focus = focus;
            assert!(handle_thread_key(KeyCode::Char(']'), &mut threads, None));
            assert!(handle_thread_key(KeyCode::Char('r'), &mut threads, None));
        }

        let mut runtime = RuntimeViewState::new();
        for section in [
            RuntimeSectionFocus::Workers,
            RuntimeSectionFocus::TaskTypes,
            RuntimeSectionFocus::GroupTasks,
        ] {
            runtime.section = section;
            assert!(handle_runtime_key(KeyCode::Char('}'), &mut runtime, None));
            assert!(handle_runtime_key(KeyCode::Char('r'), &mut runtime, None));
        }

        let mut io = IoViewState::new();
        assert!(handle_io_key(KeyCode::Char(']'), &mut io, None));
        assert!(handle_io_key(KeyCode::Char('r'), &mut io, None));
        io.focus = IoFocus::Operations;
        assert!(handle_io_key(KeyCode::Char(']'), &mut io, None));
        assert!(handle_io_key(KeyCode::Char('r'), &mut io, None));

        let mut cache = CacheViewState::new();
        assert!(handle_cache_key(KeyCode::Char(']'), &mut cache, None));
        assert!(handle_cache_key(KeyCode::Char('r'), &mut cache, None));
        cache.focus = CacheFocus::Operations;
        assert!(handle_cache_key(KeyCode::Char(']'), &mut cache, None));
        assert!(handle_cache_key(KeyCode::Char('r'), &mut cache, None));

        let mut hotspots = HotspotViewState::new();
        assert!(handle_hotspot_key(KeyCode::Char(']'), &mut hotspots, None));
        assert!(handle_hotspot_key(KeyCode::Char('r'), &mut hotspots, None));

        let capture = empty_capture();
        let mut events = TaskEventsViewState::new();
        assert!(super::super::task_events_model_ui::handle_key(
            KeyCode::Char(']'),
            &mut events,
            &capture
        ));
        assert!(super::super::task_events_model_ui::handle_key(
            KeyCode::Char('r'),
            &mut events,
            &capture
        ));
        events.focus = TaskEventsFocus::Occurrences;
        assert!(super::super::task_events_model_ui::handle_key(
            KeyCode::Char(']'),
            &mut events,
            &capture
        ));
        assert!(super::super::task_events_model_ui::handle_key(
            KeyCode::Char('r'),
            &mut events,
            &capture
        ));
    }
}
