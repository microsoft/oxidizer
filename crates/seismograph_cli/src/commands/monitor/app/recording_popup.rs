// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Recording configuration dialog state, mode mapping, and value formatting.

use seismograph_protocol::message::{RecordingConfiguration, RecordingPolicy};

pub(in super::super) const EVENT_BUFFER_CAPACITIES: [u32; 15] = [
    64, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576,
];
pub(in super::super) const EVENT_SAMPLING_RATES: [u32; 19] = [
    1, 2, 4, 8, 16, 20, 32, 64, 100, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct RecordingConfigurationPopup {
    pub(in super::super) draft: RecordingConfiguration,
    pub(in super::super) selected: usize,
    modes: [RecordingMode; 6],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecordingMode {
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
pub(super) enum RecorderKind {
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
pub(in super::super) enum RecordingConfigurationField {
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
    pub(in super::super) const fn label(self) -> &'static str {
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

    pub(super) const fn recorder(self) -> Option<RecorderKind> {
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

    pub(in super::super) fn value(self, popup: RecordingConfigurationPopup) -> String {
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

    pub(super) fn adjust(self, popup: &mut RecordingConfigurationPopup, direction: isize) {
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
    pub(in super::super) fn new(draft: RecordingConfiguration) -> Self {
        let modes = RecorderKind::ALL.map(|recorder| recording_mode(recorder_policy(draft, recorder)));
        Self { draft, selected: 0, modes }
    }

    pub(in super::super) fn field(self) -> RecordingConfigurationField {
        self.fields()[self.selected]
    }

    pub(in super::super) fn fields(self) -> Vec<RecordingConfigurationField> {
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

    pub(super) fn mode(self, recorder: RecorderKind) -> RecordingMode {
        self.modes[recorder.index()]
    }

    pub(super) fn configuration(self) -> RecordingConfiguration {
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

pub(super) fn recorder_policy(configuration: RecordingConfiguration, recorder: RecorderKind) -> RecordingPolicy {
    match recorder {
        RecorderKind::Allocations => configuration.allocations,
        RecorderKind::General => configuration.general_events,
        RecorderKind::ArcDereferences => configuration.arc_dereferences,
        RecorderKind::RuntimeTasks => configuration.runtime_tasks,
        RecorderKind::Io => configuration.io,
        RecorderKind::Cache => configuration.cache,
    }
}

fn recorder_policy_mut(configuration: &mut RecordingConfiguration, recorder: RecorderKind) -> &mut RecordingPolicy {
    match recorder {
        RecorderKind::Allocations => &mut configuration.allocations,
        RecorderKind::General => &mut configuration.general_events,
        RecorderKind::ArcDereferences => &mut configuration.arc_dereferences,
        RecorderKind::RuntimeTasks => &mut configuration.runtime_tasks,
        RecorderKind::Io => &mut configuration.io,
        RecorderKind::Cache => &mut configuration.cache,
    }
}

const fn recording_mode(policy: RecordingPolicy) -> RecordingMode {
    if !policy.enabled {
        RecordingMode::Off
    } else if !policy.capture_backtraces || policy.sampling_one_in != 1 {
        RecordingMode::Custom
    } else {
        RecordingMode::On
    }
}

pub(in super::super) fn recording_policy_label(policy: RecordingPolicy) -> &'static str {
    recording_mode(policy).label()
}

fn toggle_label(enabled: bool) -> String {
    if enabled { "on" } else { "off" }.to_owned()
}

fn sampling_label(sampling_one_in: u32) -> String {
    format!("1/{sampling_one_in} ({})", format_sampling_percentage(sampling_one_in))
}

pub(super) fn adjusted_value(current: u32, values: &[u32], direction: isize) -> u32 {
    let last_index = values.len().saturating_sub(1);
    let index = values.iter().position(|candidate| *candidate >= current).unwrap_or(last_index);
    let adjusted = index.saturating_add_signed(direction).min(last_index);
    values[adjusted]
}

pub(in super::super) fn format_sampling_percentage(sampling_one_in: u32) -> String {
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
