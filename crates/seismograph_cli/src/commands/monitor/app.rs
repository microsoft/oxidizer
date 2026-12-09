// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod key_handlers;
mod recording_popup;
mod view_state;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers};
#[cfg(test)]
use key_handlers::{
    compare_optional_duration, compare_poll_delays, handle_runtime_key, handle_task_polls_key, reset_runtime_selections, runtime_selection,
    selected_period_index,
};
use key_handlers::{
    handle_allocation_key, handle_cache_key, handle_heap_key, handle_hotspot_key, handle_info_key, handle_io_key, handle_primitive_key,
    handle_runtime_key_with_rows, handle_runtime_task_key, handle_thread_key,
};
pub(super) use key_handlers::{reset_runtime_group_selection, sorted_busy_period_indices, sorted_task_poll_orders};
use performables::sync::channel::{Receiver, Sender, unbounded};
#[cfg(test)]
use recording_popup::{
    EVENT_BUFFER_CAPACITIES, EVENT_SAMPLING_RATES, RecorderKind, RecordingConfigurationField, RecordingMode, adjusted_value,
    recorder_policy,
};
pub(super) use recording_popup::{RecordingConfigurationPopup, format_sampling_percentage, recording_policy_label};
use seismograph_protocol::io::MonitorIo;
use seismograph_protocol::message::{RecorderStatistics, RecordingConfiguration, SnapshotOptions};
use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor};
use view_state::advance_selection;
#[cfg(test)]
use view_state::cycle;
pub(super) use view_state::{
    AllocationViewState, AllocatorBackend, BusyPeriodSort, CacheFocus, CacheOperationSort, CacheTierSort, CacheViewState, CaptureMode,
    CaptureStep, GroupHistogram, HeapViewState, HotspotSort, HotspotViewState, IoFocus, IoOperationSort, IoResourceSort, IoViewState,
    MonitorTab, PrimitiveFocus, PrimitiveHotspotSort, PrimitiveTypeSort, PrimitiveViewState, RuntimeDetailMode, RuntimeSectionFocus,
    RuntimeTaskRowSort, RuntimeTaskTypeSort, RuntimeViewState, RuntimeWorkerSort, RuntimeWorkersFocus, TaskEventsViewState, TaskPollSort,
    ThreadFocus, ThreadListSort, ThreadObjectSort, ThreadOperationSort, ThreadParticipantSort, ThreadViewState,
};

use super::client::{
    Discovery, capture_snapshot, capture_snapshot_and_stop, clear_event_buffers, discover, handshake, recorder_activity, save_snapshot,
    set_recording,
};
use super::data::CapturedSnapshot;
#[cfg(test)]
use super::data::{AllocationSort, AllocationStackFilter, PrimitiveSort};
use super::live_activity::{LiveActivity, RecorderUpdate};

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const MAX_ACTIVITY_SAMPLES: usize = 120;

#[cfg(test)]
fn connected_snapshot_ptr(screen: &Screen) -> Option<*const CapturedSnapshot> {
    match screen {
        Screen::Connected {
            snapshot: Some(snapshot), ..
        } => Some(std::ptr::from_ref(snapshot.as_ref())),
        Screen::Browse | Screen::Offline { .. } | Screen::Connected { snapshot: None, .. } => None,
    }
}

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
                if *tab == MonitorTab::Runtime
                    && code == KeyCode::Char('w')
                    && self.runtime_view.focus == RuntimeWorkersFocus::Asynchronous
                    && snapshot.as_deref().is_some_and(|snapshot| {
                        super::runtime_model_ui::total(snapshot, self.runtime_view, RuntimeSectionFocus::Workers) > 0
                    })
                {
                    self.runtime_view.section = RuntimeSectionFocus::Workers;
                    self.runtime_view.detail_mode = RuntimeDetailMode::Worker;
                    self.runtime_view.group_selected_explicitly = false;
                    self.runtime_view.task_selected_explicitly = false;
                    self.runtime_view.busy_period_selected = 0;
                    self.runtime_view.cycle_selected = 0;
                    self.runtime_view.activity_scroll = 0;
                    self.last_runtime_worker_click = None;
                    self.last_runtime_task_click = None;
                    *tab = MonitorTab::RuntimeTask;
                    return false;
                }
                let scroll_limit = self.panels.rows.native_scroll_limit.get();
                let handled_by_tab = match *tab {
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The heap handler still runs. Its only key with a global action is Escape, which native_back already handles before this dispatch.")]
                    MonitorTab::Heaps => handle_heap_key(code, &mut self.heap_view, snapshot.as_deref(), scroll_limit),
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The allocation handler runs before its result is replaced, and none of its handled keys has a global action.")]
                    MonitorTab::Allocations => handle_allocation_key(code, &mut self.allocation_view, snapshot.as_deref()),
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The primitive handler runs before its result is replaced, and none of its handled keys has a global action.")]
                    MonitorTab::Primitives => handle_primitive_key(code, &mut self.primitive_view, snapshot.as_deref()),
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The thread handler runs before its result is replaced, and none of its handled keys has a global action.")]
                    MonitorTab::Threads => handle_thread_key(code, &mut self.thread_view, snapshot.as_deref()),
                    MonitorTab::Runtime => {
                        // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The runtime handler runs before its result is replaced, and none of its handled keys has a global action.")]
                        let handled =
                            handle_runtime_key_with_rows(code, &mut self.runtime_view, snapshot.as_deref(), Some(&self.panels.rows));
                        if matches!(code, KeyCode::Char('{' | '}' | 'r')) {
                            self.last_runtime_worker_click = None;
                            self.last_runtime_task_click = None;
                        }
                        handled
                    }
                    MonitorTab::RuntimeTask => handle_runtime_task_key(code, modifiers, &mut self.runtime_view, snapshot.as_deref()),
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The I/O handler runs before its result is replaced, and none of its handled keys has a global action.")]
                    MonitorTab::Io => handle_io_key(code, &mut self.io_view, snapshot.as_deref()),
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The cache handler runs before its result is replaced, and none of its handled keys has a global action.")]
                    MonitorTab::Cache => handle_cache_key(code, &mut self.cache_view, snapshot.as_deref()),
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The hotspot handler runs before its result is replaced, and none of its handled keys has a global action.")]
                    MonitorTab::Hotspots => handle_hotspot_key(code, &mut self.hotspot_view, snapshot.as_deref()),
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The info handler runs before its result is replaced, and none of its handled keys has a global action.")]
                    MonitorTab::Info => handle_info_key(code, &mut self.info_thread_selected, self.live_activity.threads.len()),
                };
                if handled_by_tab {
                    return false;
                }
                match code {
                    KeyCode::Esc => {
                        self.filters.invalidate();
                        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Workers only compare generations for equality. Steps of one or two both invalidate all earlier generations for any feasible number of disconnects.")]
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
            self.last_runtime_worker_click = None;
            self.last_runtime_task_click = None;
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
                    self.reset_analysis_views();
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
        self.reset_analysis_views();
    }

    fn reset_analysis_views(&mut self) {
        self.allocation_view.reset_position();
        self.primitive_view.reset();
        self.thread_view.reset();
        self.runtime_view.reset();
        self.io_view.reset();
        self.cache_view.reset();
        self.hotspot_view.reset();
        self.last_runtime_worker_click = None;
        self.last_runtime_task_click = None;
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

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
