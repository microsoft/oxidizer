// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::VecDeque;

#[cfg(test)]
use footer::{KEY_COLOR, format_age, key_span, key_style};
use footer::{browse_footer, connected_footer, recording_configuration_label, snapshot_time_at};
use jiff::tz::TimeZone;
use overview::draw_snapshot_info;
#[cfg(test)]
use overview::{fit_tail, info_heading, metric_line, recording_policy_line};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Tabs};
use seismograph_protocol::message::{RecorderStatistics, RecordingConfiguration};
use seismograph_protocol::monitor::MonitorDescriptor;

use super::app::{
    ActivitySample, AllocationViewState, AllocatorBackend, App, CacheViewState, HeapViewState, HotspotViewState, IoViewState, MonitorTab,
    PrimitiveViewState, RuntimeViewState, Screen, ThreadViewState,
};
use super::data::CapturedSnapshot;
use super::live_activity::LiveActivity;
use super::mouse::{ListTarget, MouseRows};
use super::table_ui::{self, draw_empty_panel_with_message};

mod footer;
#[path = "hotspots_ui.rs"]
mod hotspots_ui;
#[path = "info_ui.rs"]
mod info_ui;
mod overview;
mod popups;
#[path = "runtime_group_ui.rs"]
pub(super) mod runtime_group_ui;
#[path = "runtime_task_detail_ui.rs"]
mod runtime_task_detail_ui;
#[path = "runtime_ui.rs"]
pub(super) mod runtime_ui;
#[path = "task_events_ui.rs"]
pub(super) mod task_events_ui;

use overview::draw_activity;

impl App {
    pub(super) fn screen_areas(&self, area: Rect) -> [Rect; 3] {
        Layout::vertical([
            Constraint::Min(4),
            Constraint::Length(self.filter_banner_height()),
            Constraint::Length(1),
        ])
        .areas(area)
    }

    pub(super) fn draw(&self, frame: &mut ratatui::Frame<'_>) {
        self.draw_with_snapshot_time(frame, |snapshot| {
            snapshot_time_at(snapshot, self.io.instant(), TimeZone::try_system())
        });
    }

    fn draw_with_snapshot_time(&self, frame: &mut ratatui::Frame<'_>, format_snapshot_time: impl Fn(&CapturedSnapshot) -> String) {
        self.draw_with_version(frame, format_snapshot_time, env!("CARGO_PKG_VERSION"));
    }

    #[cfg(test)]
    /// Draws with fixed time labels and a caller-supplied version for deterministic snapshots.
    pub(super) fn draw_with_test_version(&self, frame: &mut ratatui::Frame<'_>, monitor_version: &str) {
        self.draw_with_version(frame, |_| "00:00:00 (0s ago)".into(), monitor_version);
    }

    fn draw_with_version(
        &self,
        frame: &mut ratatui::Frame<'_>,
        format_snapshot_time: impl Fn(&CapturedSnapshot) -> String,
        monitor_version: &str,
    ) {
        self.panels.rows.begin(frame.area());
        let [body, filter_banner, footer] = self.screen_areas(frame.area());
        let server_version = match &self.screen {
            Screen::Browse => "not connected",
            Screen::Connected { .. } => self.server_version.as_deref().unwrap_or("unknown"),
            Screen::Offline { .. } => "unknown (not recorded in snapshot)",
        };
        let snapshot_view = match &self.screen {
            Screen::Browse => {
                self.draw_browser(frame, body);
                None
            }
            Screen::Connected {
                descriptor,
                recording,
                tab,
                snapshot,
            } => Some((ViewOrigin::Live(descriptor, *recording), tab, snapshot)),
            Screen::Offline { path, tab, snapshot } => Some((ViewOrigin::Offline(path), tab, snapshot)),
        };
        if let Some((origin, tab, snapshot)) = snapshot_view {
            draw_connected(
                frame,
                body,
                &ConnectedView {
                    origin,
                    recording_unknown: self.recording_unknown,
                    monitor_version,
                    server_version,
                    tab: *tab,
                    snapshot: snapshot.as_deref(),
                    snapshot_error: self.snapshot_error.as_deref(),
                    heap_view: self.heap_view,
                    allocation_view: self.allocation_view,
                    primitive_view: self.primitive_view,
                    thread_view: self.thread_view,
                    runtime_view: self.runtime_view,
                    io_view: self.io_view,
                    cache_view: self.cache_view,
                    hotspot_view: self.hotspot_view,
                    panels: &self.panels,
                    activity_samples: &self.activity_samples,
                    recorder_statistics: self.recorder_statistics.as_ref(),
                    live_activity: &self.live_activity,
                    info_thread_selected: self.info_thread_selected,
                },
            );
        }
        let line = match &self.screen {
            Screen::Browse => browse_footer(&self.status),
            Screen::Offline { .. } => Line::from(format!(
                " F1 help · Offline · read-only · F filters · Tab/1–9/0 tabs · drag borders to resize · q/Esc quit · {}",
                self.status
            )),
            Screen::Connected { recording, snapshot, .. } => {
                let snapshot_time = snapshot.as_deref().map(format_snapshot_time);
                connected_footer(
                    (!self.recording_unknown).then_some(*recording),
                    self.capture_mode,
                    snapshot_time.as_deref(),
                    &self.status,
                )
            }
        };
        frame.render_widget(Paragraph::new(line).style(Style::default().bg(Color::DarkGray)), footer);
        self.draw_filter_banner(frame, filter_banner);
        if let (Some(started_at), Some(step)) = (self.capture_started_at, self.capture_step) {
            Self::draw_capture_popup(frame, self.io.instant().saturating_duration_since(started_at), step);
        }
        if let Some(popup) = self.recording_configuration_popup {
            Self::draw_recording_configuration_popup(frame, popup);
        }
        self.draw_filter_popup(frame);
        if let Some(popup) = &self.task_search_popup {
            Self::draw_task_search_popup(frame, popup);
        }
        if let Some(help) = &self.help {
            help.draw(frame);
        }
    }

    fn draw_browser(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let items = self.instances.iter().map(|instance| {
            let label = instance.descriptor.instance.as_deref().map_or_else(
                || instance.descriptor.name.clone(),
                |name| format!("{} ({name})", instance.descriptor.name),
            );
            ListItem::new(format!(
                "{label}  owner={}  pid={}  {}",
                instance.descriptor.owner,
                instance.descriptor.process_id,
                recording_configuration_label(instance.recording)
            ))
        });
        let list = List::new(items)
            .block(Block::default().title(" Seismograph applications ").borders(Borders::ALL))
            .highlight_style(table_ui::selection_style(true).add_modifier(Modifier::BOLD))
            .highlight_symbol("> ");
        let mut state = ListState::default().with_selected((!self.instances.is_empty()).then_some(self.selected));
        frame.render_stateful_widget(list, area, &mut state);
        self.panels
            .rows
            .register(area, 0, state.offset(), self.instances.len(), ListTarget::Applications);
    }
}

#[derive(Clone, Copy)]
struct ConnectedView<'a> {
    origin: ViewOrigin<'a>,
    recording_unknown: bool,
    monitor_version: &'a str,
    server_version: &'a str,
    tab: MonitorTab,
    snapshot: Option<&'a CapturedSnapshot>,
    snapshot_error: Option<&'a str>,
    heap_view: HeapViewState,
    allocation_view: AllocationViewState,
    primitive_view: PrimitiveViewState,
    thread_view: ThreadViewState,
    runtime_view: RuntimeViewState,
    io_view: IoViewState,
    cache_view: CacheViewState,
    hotspot_view: HotspotViewState,
    panels: &'a super::panels::Panels,
    activity_samples: &'a VecDeque<ActivitySample>,
    recorder_statistics: Option<&'a RecorderStatistics>,
    live_activity: &'a LiveActivity,
    info_thread_selected: usize,
}

#[derive(Clone, Copy)]
enum ViewOrigin<'a> {
    Live(&'a MonitorDescriptor, RecordingConfiguration),
    Offline(&'a std::path::Path),
}

#[expect(
    clippy::too_many_lines,
    reason = "one exhaustive dispatcher keeps every top-level monitor tab visible"
)]
fn draw_connected(frame: &mut ratatui::Frame<'_>, area: Rect, view: &ConnectedView<'_>) {
    let [tabs, content] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(area);
    let tabs_block = Block::default().borders(Borders::ALL);
    let tabs_block = match view.origin {
        ViewOrigin::Live(..) => tabs_block,
        ViewOrigin::Offline(path) => tabs_block.title(format!(" {} · offline · read-only ", path.display())),
    };
    frame.render_widget(
        Tabs::new(super::panels::TABS.map(|(_, title)| title))
            .padding("", "")
            .select(view.tab.index())
            .block(tabs_block)
            .highlight_style(table_ui::selection_style(true).add_modifier(Modifier::BOLD))
            .divider("│"),
        tabs,
    );
    if let ViewOrigin::Offline(path) = view.origin
        && view.snapshot.is_none()
        && view.tab != MonitorTab::Info
    {
        frame.render_widget(
            Paragraph::new(format!(
                "{}\n\n{}\n\nq / Esc to quit",
                path.display(),
                view.snapshot_error.unwrap_or("Loading and decoding snapshot…")
            ))
            .block(Block::default().title(" Offline snapshot · read-only ").borders(Borders::ALL)),
            content,
        );
        return;
    }
    let panels = view.panels.arrange(view.tab, content).areas;
    match view.tab {
        MonitorTab::Info => draw_snapshot_info(frame, content, view),
        MonitorTab::Heaps => draw_allocator(
            frame,
            &view.panels.rows,
            content,
            view.snapshot,
            view.snapshot_error
                .or_else(|| view.snapshot.and_then(|capture| capture.heap_error.as_deref())),
            view.heap_view,
        ),
        MonitorTab::Allocations => super::allocation_ui::draw(
            frame,
            &view.panels.rows,
            [panels[0], panels[1]],
            view.snapshot,
            view.snapshot_error,
            view.allocation_view,
        ),
        MonitorTab::Primitives => {
            super::primitive_ui::draw(
                frame,
                &view.panels.rows,
                [panels[0], panels[1], panels[2], panels[3]],
                view.snapshot,
                view.snapshot_error,
                view.primitive_view,
            );
        }
        MonitorTab::Threads => super::thread_ui::draw(
            frame,
            &view.panels.rows,
            [panels[0], panels[1], panels[2], panels[3], panels[4]],
            view.snapshot,
            view.snapshot_error,
            view.thread_view,
        ),
        MonitorTab::Runtime => {
            let areas = view.panels.arrange_runtime(content).areas;
            super::runtime_model_ui::draw(
                frame,
                &view.panels.rows,
                [areas[0], areas[1], areas[2], areas[3], areas[4]],
                view.snapshot,
                view.snapshot_error,
                view.runtime_view,
            );
            if !areas[4].is_empty()
                && view
                    .snapshot
                    .is_some_and(|snapshot| super::runtime_model_ui::runtime_count(snapshot) > 0)
            {
                if matches!(
                    view.runtime_view.detail_mode,
                    super::app::RuntimeDetailMode::Task | super::app::RuntimeDetailMode::Polls | super::app::RuntimeDetailMode::Events
                ) {
                    match view
                        .snapshot
                        .and_then(|snapshot| super::runtime_model_ui::detail_task(snapshot, view.runtime_view))
                    {
                        Some(detail) => {
                            runtime_task_detail_ui::draw(
                                frame,
                                areas[4],
                                Some(&detail.task),
                                detail.ancestors.as_slice(),
                                view.runtime_view,
                            );
                        }
                        None => draw_empty_panel_with_message(frame, areas[4], " Task Details ", Some("Select a task.")),
                    }
                } else if !view.runtime_view.group_selected_explicitly
                    || matches!(
                        view.runtime_view.detail_mode,
                        super::app::RuntimeDetailMode::Worker | super::app::RuntimeDetailMode::WorkerCycles
                    )
                {
                    draw_empty_panel_with_message(frame, areas[4], " Selection Details ", Some("Select a task type or task."));
                }
            }
        }
        MonitorTab::RuntimeTask => {
            if view.snapshot.is_none() {
                draw_empty_panel_with_message(frame, content, " Detail ", view.snapshot_error.or(Some("No snapshot captured.")));
                return;
            }
            if matches!(
                view.runtime_view.detail_mode,
                super::app::RuntimeDetailMode::Worker | super::app::RuntimeDetailMode::WorkerCycles
            ) {
                if let Some((runtime, worker, worker_name)) = view
                    .snapshot
                    .and_then(|snapshot| super::runtime_model_ui::selected_async_worker(snapshot, view.runtime_view))
                {
                    let worker_areas = view.panels.arrange_runtime_worker_detail(content).areas;
                    runtime_ui::draw_worker_detail(
                        frame,
                        &view.panels.rows,
                        [worker_areas[0], worker_areas[1], worker_areas[2]],
                        runtime.name(),
                        &worker_name,
                        worker,
                        view.runtime_view,
                    );
                } else {
                    draw_empty_panel_with_message(
                        frame,
                        content,
                        " Detail ",
                        Some("No async worker selected. Select an async worker or task in Runtime."),
                    );
                }
                return;
            }
            let areas = view.panels.arrange(MonitorTab::RuntimeTask, content).areas;
            if view.runtime_view.detail_mode == super::app::RuntimeDetailMode::Group && view.runtime_view.group_selected_explicitly {
                super::runtime_model_ui::draw(
                    frame,
                    &view.panels.rows,
                    [Rect::default(), Rect::default(), Rect::default(), Rect::default(), content],
                    view.snapshot,
                    view.snapshot_error,
                    view.runtime_view,
                );
                return;
            }
            if areas.iter().all(|area| area.is_empty()) {
                return;
            }
            let selected = view.snapshot.and_then(|snapshot| {
                super::runtime_model_ui::detail_task_visible(
                    snapshot,
                    view.runtime_view,
                    areas[1..4].iter().any(|area| !area.is_empty()) || view.runtime_view.selected_poll.is_some(),
                    !areas[0].is_empty(),
                )
            });
            let Some(detail) = selected else {
                draw_empty_panel_with_message(
                    frame,
                    content,
                    " Detail ",
                    Some("No item selected. Press Ctrl+F to find a retained task by ID, or select a worker or task in Runtime."),
                );
                return;
            };
            let task = &detail.task;
            runtime_task_detail_ui::draw_resizable(
                frame,
                &view.panels.rows,
                [areas[0], areas[1], areas[2], areas[3]],
                task,
                &detail.ancestors,
                view.runtime_view,
            );
            if let Some(snapshot) = view.snapshot {
                super::task_events_model_ui::draw(
                    frame,
                    &view.panels.rows,
                    [areas[4], areas[5], areas[6]],
                    snapshot,
                    task,
                    view.runtime_view,
                );
            }
        }
        MonitorTab::Io => super::io_ui::draw(
            frame,
            &view.panels.rows,
            [panels[0], panels[1]],
            view.snapshot,
            view.snapshot_error,
            view.io_view,
        ),
        MonitorTab::Cache => super::cache_ui::draw(
            frame,
            &view.panels.rows,
            [panels[0], panels[1]],
            view.snapshot,
            view.snapshot_error,
            view.cache_view,
        ),
        MonitorTab::Hotspots => hotspots_ui::draw(
            frame,
            &view.panels.rows,
            [panels[0], panels[1]],
            view.snapshot,
            view.snapshot_error,
            view.hotspot_view,
        ),
    }
}

pub(super) fn format_hit_rate(hits: u64, lookups: u64) -> String {
    let tenths = u128::from(hits).saturating_mul(1_000) / u128::from(lookups.max(1));
    format!("{}.{:01}%", tenths / 10, tenths % 10)
}

pub(super) fn format_event_loss(lost_events: u64, total_events: u64) -> String {
    if total_events == 0 {
        return "0.0%".into();
    }
    let tenths = u128::from(lost_events) * 1_000 / u128::from(total_events);
    format!("{}.{:01}%", tenths / 10, tenths % 10)
}

pub(super) fn wrapped_detail_paragraph(lines: &[String], block: Block<'static>, area: Rect, scroll: usize) -> Paragraph<'static> {
    wrapped_detail_with_limit(lines, block, area, scroll).0
}

pub(super) fn wrapped_detail_with_limit(lines: &[String], block: Block<'static>, area: Rect, scroll: usize) -> (Paragraph<'static>, usize) {
    let inner = block.inner(area);
    let paragraph = Paragraph::new(lines.join("\n")).wrap(ratatui::widgets::Wrap { trim: false });
    let max_scroll = paragraph
        .line_count(inner.width)
        .saturating_sub(usize::from(inner.height))
        .min(usize::from(u16::MAX));
    (
        paragraph
            .scroll((u16::try_from(scroll.min(max_scroll)).unwrap_or(u16::MAX), 0))
            .block(block),
        max_scroll,
    )
}

fn draw_allocator(
    frame: &mut ratatui::Frame<'_>,
    mouse_rows: &MouseRows,
    area: Rect,
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: HeapViewState,
) {
    if snapshot.is_some_and(|capture| capture.native_heaps().is_none() && capture.mimalloc_heaps().is_none()) {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(unavailable.unwrap_or("The selected allocator does not expose a native state snapshot.")),
                Line::from("Use the Allocations tab to inspect allocation events and stacks."),
            ])
            .block(Block::default().title(" Native allocator unavailable ").borders(Borders::ALL)),
            area,
        );
        return;
    }
    let backend = view.backend(snapshot);
    let area = if snapshot.is_some_and(|capture| capture.native_heaps().is_some() && capture.mimalloc_heaps().is_some()) {
        let [selector, content] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
        frame.render_widget(
            Paragraph::new(match backend {
                AllocatorBackend::Snmalloc => " Backend: snmalloc · b: switch to mimalloc · both sources retained",
                AllocatorBackend::Mimalloc => " Backend: mimalloc · b: switch to snmalloc · both sources retained",
            }),
            selector,
        );
        content
    } else {
        area
    };
    if backend == AllocatorBackend::Mimalloc
        && let Some(state) = snapshot.and_then(CapturedSnapshot::mimalloc_heaps)
    {
        super::mimalloc_ui::draw(frame, mouse_rows, area, state, view.mimalloc, unavailable);
    } else {
        draw_native(
            frame,
            mouse_rows,
            area,
            snapshot.and_then(CapturedSnapshot::native_heaps),
            unavailable,
            view,
        );
    }
}

fn draw_native(
    frame: &mut ratatui::Frame<'_>,
    mouse_rows: &MouseRows,
    area: Rect,
    snapshot: Option<&seismograph_model::heaps::NativeHeapModel>,
    unavailable: Option<&str>,
    view: HeapViewState,
) {
    super::native_ui::draw(frame, mouse_rows, area, snapshot, unavailable, view.native);
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
