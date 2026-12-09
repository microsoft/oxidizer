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
use super::data::{AllocationSort, AllocationStackFilter, CapturedSnapshot, PrimitiveSort};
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
        let index = Self::ALL
            .iter()
            .position(|mode| *mode == self)
            .expect("ALL contains every recording mode");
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
        // #[gamma::skip(literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "This is only the initial allocation size; the list grows as fields are added.")]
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
    #[cfg(test)]
    pub(super) tier: super::data::MemoryTier,
    #[cfg(test)]
    pub(super) focus: HeapFocus,
    #[cfg(test)]
    pub(super) bucket_selected: usize,
    #[cfg(test)]
    pub(super) hotspot_selected: usize,
    #[cfg(test)]
    pub(super) stack_scroll: usize,
    #[cfg(test)]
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
            #[cfg(test)]
            tier: super::data::MemoryTier::Small,
            #[cfg(test)]
            focus: HeapFocus::Buckets,
            #[cfg(test)]
            bucket_selected: 0,
            #[cfg(test)]
            hotspot_selected: 0,
            #[cfg(test)]
            stack_scroll: 0,
            #[cfg(test)]
            stack_filter: AllocationStackFilter::Application,
        }
    }

    fn reset(&mut self) {
        self.native = super::native_ui::Navigation::default();
        self.mimalloc = super::mimalloc_ui::Navigation::default();
        #[cfg(test)]
        {
            self.tier = super::data::MemoryTier::Small;
            self.focus = HeapFocus::Buckets;
            self.bucket_selected = 0;
            self.hotspot_selected = 0;
            self.stack_scroll = 0;
            self.stack_filter = AllocationStackFilter::Application;
        }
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
}

#[cfg(test)]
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
    pub(super) busy_period_selected: usize,
    pub(super) busy_period_sort: BusyPeriodSort,
    pub(super) busy_period_descending: bool,
    pub(super) cycle_selected: usize,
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
        self.busy_period_selected = 0;
        self.cycle_selected = 0;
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
pub(super) enum RuntimeSectionFocus {
    Workers,
    TaskTypes,
    GroupTasks,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RuntimeDetailMode {
    Worker,
    WorkerCycles,
    Group,
    Task,
    Polls,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BusyPeriodSort {
    Order,
    Duration,
    Cycles,
    AverageCycle,
    NewTasks,
    WokenTasks,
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
pub(super) enum RuntimeTaskRowSort {
    Task,
    State,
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
    PollDelay,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TaskEventsViewState {
    pub(super) event_selected: usize,
    pub(super) stack_scroll: usize,
    pub(super) stack_horizontal_scroll: u16,
    pub(super) stack_filter: AllocationStackFilter,
}

impl TaskEventsViewState {
    const fn new() -> Self {
        Self {
            event_selected: 0,
            stack_scroll: 0,
            stack_horizontal_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    pub(super) fn reset(&mut self) {
        self.event_selected = 0;
        self.stack_scroll = 0;
        self.stack_horizontal_scroll = 0;
    }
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
    pub(super) last_runtime_worker_click: Option<(usize, Instant)>,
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
            last_runtime_worker_click: None,
            last_runtime_task_click: None,
        }
    }

    pub(super) const fn next_refresh(&self) -> Instant {
        self.next_refresh
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    pub(super) fn refresh(&mut self) -> bool {
        let discovery_io = self.io.clone();
        let activity_io = self.io.clone();
        self.refresh_with(
            move || discover(&discovery_io),
            move |descriptor| recorder_activity(&activity_io, descriptor),
        )
    }

    fn refresh_with<D, S>(&mut self, discover: D, recorder_statistics: S) -> bool
    where
        D: FnOnce() -> Result<Discovery, super::Error> + Send + 'static,
        S: FnOnce(&MonitorDescriptor) -> Result<RecorderUpdate, super::Error> + Send + 'static,
    {
        self.next_refresh = self.io.instant().checked_add(REFRESH_INTERVAL).unwrap_or_else(|| self.io.instant());
        if matches!(self.screen, Screen::Offline { .. }) {
            return false;
        }
        if let Screen::Connected { descriptor, .. } = &self.screen {
            if self.statistics_receiver.is_none() && self.recording_receiver.is_none() && self.capture_receiver.is_none() {
                return self.start_recorder_statistics_with(descriptor.clone(), recorder_statistics);
            }
            return false;
        }
        if self.discovery_receiver.is_none() {
            return self.start_discovery_with(discover);
        }
        false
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
            self.status = "Task ID search is available in Detail after a snapshot is loaded.".into();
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
                KeyCode::Char('r') => {
                    let _status_changed = self.refresh();
                }
                _ => {}
            },
            Screen::Connected { tab, snapshot, .. } | Screen::Offline { tab, snapshot, .. } => {
                let scroll_limit = self.panels.rows.native_scroll_limit.get();
                let handled_by_tab = match *tab {
                    MonitorTab::Heaps => handle_heap_key(code, &mut self.heap_view, snapshot.as_deref(), scroll_limit),
                    MonitorTab::Allocations => handle_allocation_key(code, &mut self.allocation_view, snapshot.as_deref()),
                    MonitorTab::Primitives => handle_primitive_key(code, &mut self.primitive_view, snapshot.as_deref()),
                    MonitorTab::Threads => handle_thread_key(code, &mut self.thread_view, snapshot.as_deref()),
                    MonitorTab::Runtime => {
                        if code == KeyCode::Char('w')
                            && self.runtime_view.focus == RuntimeWorkersFocus::Asynchronous
                            && snapshot.as_deref().is_some_and(|snapshot| {
                                super::runtime_model_ui::total(snapshot, self.runtime_view, RuntimeSectionFocus::Workers) > 0
                            })
                        {
                            self.runtime_view.section = RuntimeSectionFocus::Workers;
                            self.runtime_view.detail_mode = RuntimeDetailMode::Worker;
                            self.runtime_view.busy_period_selected = 0;
                            self.runtime_view.cycle_selected = 0;
                            *tab = MonitorTab::RuntimeTask;
                            true
                        } else {
                            handle_runtime_key(code, &mut self.runtime_view, snapshot.as_deref())
                        }
                    }
                    MonitorTab::RuntimeTask => handle_runtime_task_key(code, modifiers, &mut self.runtime_view, snapshot.as_deref()),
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
                        let _status_changed = self.refresh();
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
            KeyCode::Left => popup.field().adjust(popup, -1),
            KeyCode::Right | KeyCode::Char(' ') => popup.field().adjust(popup, 1),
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

    pub(super) fn poll_recording_configuration(&mut self) -> bool {
        let Some(result) = receive_worker_result(self.recording_receiver.as_ref(), "Recording configuration") else {
            return false;
        };
        self.recording_receiver = None;
        // A failed multi-command update can still have changed part of the configuration.
        self.next_refresh = self.io.instant();
        if self.recording_generation != self.connection_generation {
            return false;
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
        true
    }

    pub(super) fn poll_snapshot_capture(&mut self) -> bool {
        let mut changed = false;
        // Every loop exit returns from the function, so the loop expression never yields a bool that can be negated.
        // #[gamma::skip(bool_expr.negate, reason = "All loop exits use return; the loop expression never produces a value for the inserted negation.")]
        loop {
            let message = match receive_capture_message(self.capture_receiver.as_ref()) {
                Ok(Some(message)) => message,
                Ok(None) => return changed,
                Err(error) => {
                    if self.clear_in_progress {
                        self.finish_clear_buffers(Err(error));
                    } else {
                        self.finish_snapshot_capture(Err(error));
                    }
                    return true;
                }
            };
            match message {
                CaptureMessage::Recording(result) => {
                    if self.capture_is_current() {
                        self.reconcile_recording(result);
                        changed = true;
                    }
                }
                CaptureMessage::Cleared(result) => {
                    self.finish_clear_buffers(result);
                    return true;
                }
                CaptureMessage::Progress(step) => {
                    if self.capture_is_current() {
                        self.capture_step = Some(step);
                        changed = true;
                    }
                }
                CaptureMessage::Complete(result) => {
                    self.finish_snapshot_capture(result);
                    return true;
                }
            }
        }
    }

    pub(super) fn poll_discovery(&mut self) -> bool {
        let Some(result) = receive_worker_result(self.discovery_receiver.as_ref(), "Monitor discovery") else {
            return false;
        };
        self.discovery_receiver = None;
        if !matches!(self.screen, Screen::Browse) {
            return false;
        }
        match result {
            Ok(discovery) => {
                let selected_id = self.instances.get(self.selected).map(|instance| instance.descriptor.instance_id);
                self.instances = discovery.instances;
                self.selected = selected_id
                    .and_then(|id| self.instances.iter().position(|instance| instance.descriptor.instance_id == id))
                    .unwrap_or(0);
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
        true
    }

    pub(super) fn poll_recorder_statistics(&mut self) -> bool {
        let Some(result) = receive_worker_result(self.statistics_receiver.as_ref(), "Recorder statistics") else {
            return false;
        };
        self.statistics_receiver = None;
        if !matches!(self.screen, Screen::Connected { .. }) || self.recording_receiver.is_some() || self.capture_receiver.is_some() {
            return false;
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
        true
    }

    pub(super) fn has_animated_status(&self) -> bool {
        self.capture_started_at.is_some() || self.filters.is_running()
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
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unobservable", reason = "The internal worker name only labels operating-system diagnostics.")]
        let worker = thread::Builder::new().name("seismograph-snapshot".into());
        match worker.spawn(move || {
            let result = capture_connected_snapshot(&io, &descriptor, mode, |message| send_capture_progress(&sender, message));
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
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unobservable", reason = "The internal worker name only labels operating-system diagnostics.")]
        let worker = thread::Builder::new().name("seismograph-clear".into());
        match worker.spawn(move || {
            let result = clear_event_buffers(&io, &descriptor).map_err(|error| error.to_string());
            let recording = handshake(&io, &descriptor).map_err(|error| error.to_string());
            let _receiver_closed = sender.send(CaptureMessage::Recording(recording));
            let _receiver_closed = sender.send(CaptureMessage::Cleared(result));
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
    fn start_discovery_with<F>(&mut self, discover: F) -> bool
    where
        F: FnOnce() -> Result<Discovery, super::Error> + Send + 'static,
    {
        let (sender, receiver) = unbounded();
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unobservable", reason = "This internal worker name is not read by the application or surfaced in CLI output; it only labels operating-system diagnostics.")]
        let result = thread::Builder::new().name("seismograph-discovery".into()).spawn(move || {
            let result = discover().map_err(|error| error.to_string());
            let _receiver_closed = sender.send(result);
        });
        self.finish_start_discovery(receiver, result.map(|_worker| ()))
    }

    fn finish_start_discovery(&mut self, receiver: Receiver<Result<Discovery, String>>, result: std::io::Result<()>) -> bool {
        match result {
            Ok(_worker) => {
                self.discovery_receiver = Some(receiver);
                false
            }
            Err(error) => {
                self.status = format!("failed to start monitor discovery worker: {error}");
                true
            }
        }
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn start_recorder_statistics_with<F>(&mut self, descriptor: MonitorDescriptor, recorder_statistics: F) -> bool
    where
        F: FnOnce(&MonitorDescriptor) -> Result<RecorderUpdate, super::Error> + Send + 'static,
    {
        let (sender, receiver) = unbounded();
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unobservable", reason = "This internal worker name is not read by the application or surfaced in CLI output; it only labels operating-system diagnostics.")]
        let result = thread::Builder::new().name("seismograph-statistics".into()).spawn(move || {
            let result = recorder_statistics(&descriptor).map_err(|error| error.to_string());
            let _receiver_closed = sender.send(result);
        });
        self.finish_start_recorder_statistics(receiver, result.map(|_worker| ()))
    }

    fn finish_start_recorder_statistics(
        &mut self,
        receiver: Receiver<Result<RecorderUpdate, String>>,
        result: std::io::Result<()>,
    ) -> bool {
        match result {
            Ok(_worker) => {
                self.statistics_receiver = Some(receiver);
                false
            }
            Err(error) => {
                self.status = format!("failed to start recorder statistics worker: {error}");
                true
            }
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
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unobservable", reason = "The internal worker name only labels operating-system diagnostics.")]
        let worker = thread::Builder::new().name("seismograph-recording".into());
        match worker.spawn(move || {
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
        // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "The selected index is usize and its default is zero.")]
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
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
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
    view.native.key(code, None)
}

fn navigate_primitive(code: KeyCode, view: &mut PrimitiveViewState, total: usize) {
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
}

fn handle_primitive_key(code: KeyCode, view: &mut PrimitiveViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    match code {
        KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
            // Grid navigation maps both zero and one row to selection index zero.
            // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
            let total = snapshot.map_or(0, |snapshot| super::primitive_ui::total(snapshot, *view));
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "navigate_primitive returns unit; replacing only its result with Default preserves every selection and reset side effect.")]
            navigate_primitive(code, view, total);
        }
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
                        // A two-element cycle has the same next and previous value.
                        // #[gamma::skip(bool_expr.negate, reason = "Primitive hotspot sorting has exactly two values, so reversing the cycle direction selects the same other value.")]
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
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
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
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "cycle_thread_sort returns unit; replacing only its result with Default preserves every sort and selection mutation.")]
            cycle_thread_sort(view, code == KeyCode::Char(']'));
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

fn cycle_thread_sort(view: &mut ThreadViewState, forward: bool) {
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

#[expect(
    clippy::too_many_lines,
    reason = "one key dispatcher keeps dependent runtime selections and drilldown resets atomic"
)]
fn handle_runtime_key(code: KeyCode, view: &mut RuntimeViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    // Runtime selection maps both zero and one runtime to index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot enable runtime cycling because the guard still requires more than one runtime.")]
    let runtime_count = snapshot.map_or(0, super::runtime_model_ui::runtime_count);
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any selection because both have last index zero after saturating_sub.")]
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
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "cycle_runtime_sort returns unit; replacing only its result with Default preserves every sort and selection mutation.")]
            cycle_runtime_sort(view, code == KeyCode::Char('}'));
        }
        KeyCode::Char('r') => {
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "toggle_runtime_sort_direction returns unit; replacing only its result with Default preserves every direction and selection mutation.")]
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
    view.busy_period_selected = 0;
    view.cycle_selected = 0;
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
    view.busy_period_selected = 0;
    view.cycle_selected = 0;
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
                    RuntimeWorkerSort::ThreadId,
                    RuntimeWorkerSort::State,
                    RuntimeWorkerSort::Tasks,
                    RuntimeWorkerSort::Polls,
                    RuntimeWorkerSort::Parks,
                    RuntimeWorkerSort::Unparks,
                    RuntimeWorkerSort::MedianPoll,
                    RuntimeWorkerSort::MaxPoll,
                    RuntimeWorkerSort::AveragePollDelay,
                    RuntimeWorkerSort::MaximumPollDelay,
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
                    RuntimeTaskTypeSort::Location,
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
            TaskPollSort::PollDelay => compare_poll_delays(left.poll_delay, right.poll_delay),
        };
        let ordering = if view.poll_descending { ordering.reverse() } else { ordering };
        ordering.then_with(|| left_order.cmp(right_order))
    });
    polls.into_iter().map(|(order, _)| order).collect()
}

fn compare_poll_delays(left: Option<std::time::Duration>, right: Option<std::time::Duration>) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn handle_runtime_task_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    view: &mut RuntimeViewState,
    snapshot: Option<&CapturedSnapshot>,
) -> bool {
    if matches!(view.detail_mode, RuntimeDetailMode::Worker | RuntimeDetailMode::WorkerCycles) {
        return handle_runtime_worker_detail_key(code, view, snapshot);
    }
    if code == KeyCode::Char('g') && view.group_selected_explicitly {
        view.detail_mode = RuntimeDetailMode::Group;
        if view.focus == RuntimeWorkersFocus::Blocking {
            view.group_histogram = view.group_histogram.toggle();
        }
        view.activity_scroll = 0;
        return true;
    }
    if view.detail_mode == RuntimeDetailMode::Events {
        if code == KeyCode::Backspace {
            view.detail_mode = RuntimeDetailMode::Polls;
            return true;
        }
        return snapshot.is_some_and(|snapshot| super::task_events_model_ui::handle_key(code, modifiers, &mut view.events, snapshot));
    }
    // Group scrolling does not need task details or formatted event histories.
    // In Group mode, every path except `e` ignores the task value; skipping this lookup changes only unused work.
    // #[gamma::skip(cond.always_false, reason = "For Group keys other than e, all later task-dependent branches are bypassed and the task value is unused; e already makes this predicate false.")]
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
    if view.detail_mode == RuntimeDetailMode::Task
        && matches!(code, KeyCode::Enter | KeyCode::Down)
        && let Some(task) = task
        && handle_task_polls_key(KeyCode::Home, view, task)
    {
        view.detail_mode = RuntimeDetailMode::Polls;
        return true;
    }
    match code {
        KeyCode::Char('t') if view.detail_mode == RuntimeDetailMode::Group && view.focus == RuntimeWorkersFocus::Blocking => {
            view.group_histogram = view.group_histogram.toggle();
        }
        KeyCode::Char('e') | KeyCode::Enter if task.is_some_and(|task| view.selected_poll(task.runtime_id, task.task_id).is_some()) => {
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
        view.events.reset();
        return true;
    }
    let orders = sorted_task_poll_orders(task, *view);
    if orders.is_empty() {
        return false;
    }
    if matches!(code, KeyCode::Char('[' | ']')) {
        view.poll_sort = cycle(
            view.poll_sort,
            &[TaskPollSort::Order, TaskPollSort::Duration, TaskPollSort::PollDelay],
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
        // Both zero and one saturate to zero after subtracting the multi-row page size.
        // #[gamma::skip(literal.int_increment, reason = "PAGE_SIZE is greater than one, so changing the None fallback from zero to one still saturates to position zero.")]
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

pub(super) fn sorted_busy_period_indices(periods: &[seismograph_model::runtime::BusyPeriod], view: RuntimeViewState) -> Vec<usize> {
    let mut indices = (0..periods.len()).collect::<Vec<_>>();
    indices.sort_unstable_by(|&left_index, &right_index| {
        let left = &periods[left_index];
        let right = &periods[right_index];
        let ordering = match view.busy_period_sort {
            BusyPeriodSort::Order => {
                let ordering = left_index.cmp(&right_index);
                if view.busy_period_descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
            BusyPeriodSort::Duration => compare_optional_duration(left.duration(), right.duration(), view.busy_period_descending),
            BusyPeriodSort::Cycles => {
                let ordering = left.summary().cycles.cmp(&right.summary().cycles);
                if view.busy_period_descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
            BusyPeriodSort::AverageCycle => compare_optional_duration(
                left.summary().duration.mean,
                right.summary().duration.mean,
                view.busy_period_descending,
            ),
            BusyPeriodSort::NewTasks => {
                let ordering = left.summary().new_tasks.total.cmp(&right.summary().new_tasks.total);
                if view.busy_period_descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
            BusyPeriodSort::WokenTasks => {
                let ordering = left.summary().woken_tasks.total.cmp(&right.summary().woken_tasks.total);
                if view.busy_period_descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
        };
        ordering.then_with(|| left_index.cmp(&right_index))
    });
    indices
}

fn compare_optional_duration(
    left: Option<std::time::Duration>,
    right: Option<std::time::Duration>,
    descending: bool,
) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => {
            let ordering = left.cmp(&right);
            if descending { ordering.reverse() } else { ordering }
        }
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn handle_runtime_worker_detail_key(code: KeyCode, view: &mut RuntimeViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let Some((_, worker, _)) = snapshot.and_then(|snapshot| super::runtime_model_ui::selected_async_worker(snapshot, *view)) else {
        return false;
    };
    let periods = worker.busy_periods();
    let order = sorted_busy_period_indices(periods, *view);
    if view.detail_mode == RuntimeDetailMode::WorkerCycles {
        if code == KeyCode::Backspace {
            view.detail_mode = RuntimeDetailMode::Worker;
            return true;
        }
        let Some(&period_index) = order.get(view.busy_period_selected.min(order.len().saturating_sub(1))) else {
            return false;
        };
        return super::grid::navigate(code, &mut view.cycle_selected, periods[period_index].cycles().len());
    }
    if matches!(code, KeyCode::Char('[' | ']')) {
        view.busy_period_sort = cycle(
            view.busy_period_sort,
            &[
                BusyPeriodSort::Order,
                BusyPeriodSort::Duration,
                BusyPeriodSort::Cycles,
                BusyPeriodSort::AverageCycle,
                BusyPeriodSort::NewTasks,
                BusyPeriodSort::WokenTasks,
            ],
            code == KeyCode::Char(']'),
        );
        view.busy_period_descending = view.busy_period_sort != BusyPeriodSort::Order;
        view.busy_period_selected = 0;
        view.cycle_selected = 0;
        return true;
    }
    if code == KeyCode::Char('r') {
        view.busy_period_descending = !view.busy_period_descending;
        view.busy_period_selected = 0;
        view.cycle_selected = 0;
        return true;
    }
    if super::grid::navigate(code, &mut view.busy_period_selected, order.len()) {
        view.cycle_selected = 0;
        return true;
    }
    if code == KeyCode::Enter
        && let Some(&period_index) = order.get(view.busy_period_selected.min(order.len().saturating_sub(1)))
        && !periods[period_index].cycles().is_empty()
    {
        view.detail_mode = RuntimeDetailMode::WorkerCycles;
        view.cycle_selected = 0;
        return true;
    }
    false
}

fn handle_io_key(code: KeyCode, view: &mut IoViewState, snapshot: Option<&CapturedSnapshot>) -> bool {
    let selected = match view.focus {
        IoFocus::Resources => &mut view.resource_selected,
        IoFocus::Operations => &mut view.operation_selected,
    };
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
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
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing the empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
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
                        // A two-element cycle has the same next and previous value.
                        // #[gamma::skip(bool_expr.negate, reason = "Cache outcome sorting has exactly two values, so reversing the cycle direction selects the same other value.")]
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
    // Grid navigation maps both zero and one row to selection index zero.
    // #[gamma::skip(literal.int_increment, reason = "Changing either empty fallback from zero to one cannot change any grid selection because both have last index zero after saturating_sub.")]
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
    mut report: impl FnMut(CaptureMessage) -> Result<(), String>,
) -> Result<CaptureOutcome, String> {
    report(CaptureMessage::Progress(CaptureStep::Capture))?;
    let captured = match mode {
        CaptureMode::Continue => capture_snapshot(io, descriptor, SnapshotOptions::default()),
        CaptureMode::Stop => {
            let result = capture_snapshot_and_stop(io, descriptor);
            // Cleanup can succeed even when subsequent source capture/encoding fails.
            // Always reconcile, including after a lost response or remote error.
            let recording = handshake(io, descriptor).map_err(|error| error.to_string());
            report(CaptureMessage::Recording(recording))?;
            result
        }
    };
    let bytes = captured.map_err(|error| error.to_string())?;
    report(CaptureMessage::Progress(CaptureStep::Decode))?;
    let decoded = seismograph::snapshot::decode(&bytes).map_err(|error| format!("invalid Seismograph snapshot: {error}"))?;
    let mut snapshot = super::snapshot::prepare(decoded)?;
    snapshot.captured_at = Some(io.system_time());
    snapshot.captured_instant = Some(io.instant());
    let mut status = snapshot.heap_error.clone().unwrap_or_else(|| match mode {
        CaptureMode::Continue => "Captured; server buffers and recording policy preserved".into(),
        CaptureMode::Stop => "Captured; recording stopped and server ring buffers deallocated".into(),
    });
    report(CaptureMessage::Progress(CaptureStep::Save))?;
    if let Err(error) = save_snapshot(io, descriptor, &bytes) {
        status = error.to_string();
    }
    Ok(CaptureOutcome { snapshot, status })
}

fn send_capture_progress(progress: &Sender<CaptureMessage>, message: CaptureMessage) -> Result<(), String> {
    progress
        .send(message)
        .map_err(|_send_error| "snapshot progress receiver closed".to_owned())
}

pub(super) fn format_sampling_percentage(sampling_one_in: u32) -> String {
    let percentage = 100.0 / f64::from(sampling_one_in.max(1));
    // #[gamma::skip(relational.ge_to_gt, tag = "equivalent", reason = "At each exact threshold, both precisions render the same percentage after trimming trailing zeros.")]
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
#[path = "app_tests.rs"]
mod tests;
