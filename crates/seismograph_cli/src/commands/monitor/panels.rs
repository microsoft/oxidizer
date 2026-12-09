// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders};

use super::app::{AllocatorBackend, App, MonitorTab, Screen};

pub(super) const TABS: [(MonitorTab, &str); 10] = [
    (MonitorTab::Info, "  Info  "),
    (MonitorTab::Hotspots, " Hotspots "),
    (MonitorTab::Heaps, " Allocator "),
    (MonitorTab::Allocations, "  Allocations  "),
    (MonitorTab::Primitives, "  Primitives  "),
    (MonitorTab::Threads, "  Threads  "),
    (MonitorTab::Runtime, "  Runtime  "),
    (MonitorTab::RuntimeTask, "  Detail  "),
    (MonitorTab::Io, "  I/O  "),
    (MonitorTab::Cache, "  Cache  "),
];

fn tab_at(area: Rect, column: u16, row: u16) -> Option<MonitorTab> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if row != inner.y || !inner.contains((column, row).into()) {
        return None;
    }
    let mut x = inner.x;
    for (tab, title) in TABS {
        let width = u16::try_from(Line::from(title).width()).unwrap_or(u16::MAX);
        if column >= x && column < x.saturating_add(width).min(inner.right()) {
            return Some(tab);
        }
        x = x.saturating_add(width).saturating_add(1); // One-cell divider.
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Split {
    Info,
    InfoColumns,
    HeapSummary,
    HeapColumns,
    HeapStack,
    Allocations,
    PrimitiveTypes,
    PrimitiveOperations,
    PrimitiveStack,
    ThreadRows,
    ThreadColumns,
    ThreadParticipants,
    ThreadStack,
    RuntimeRows,
    RuntimeColumns,
    RuntimeTaskColumns,
    RuntimeTaskDetails,
    RuntimeTaskRows,
    RuntimeTaskSummaryRows,
    RuntimeTaskPollColumns,
    RuntimeTaskDurationColumns,
    RuntimeTaskStackColumns,
    RuntimeWorkerDetailRows,
    RuntimeWorkerDetailColumns,
    Io,
    Cache,
    Hotspots,
}

#[derive(Default)]
pub(super) struct Panels {
    pub(super) rows: super::mouse::MouseRows,
    sizes: [Option<Constraint>; 27],
    dragging: Option<(MonitorTab, Split)>,
}

pub(super) struct Arrangement {
    pub(super) areas: [Rect; 7],
    dividers: Vec<Divider>,
}

struct Divider {
    split: Split,
    direction: Direction,
    parent: Rect,
    hit: Rect,
}

impl Panels {
    /// Places Worker Activity beside the selected worker list.
    pub(super) fn arrange_runtime(&self, area: Rect) -> Arrangement {
        self.arrange(MonitorTab::Runtime, area)
    }

    /// Places the async worker summary above draggable Busy Periods and Executor Cycles panes.
    pub(super) fn arrange_runtime_worker_detail(&self, area: Rect) -> Arrangement {
        let mut dividers = Vec::new();
        let mut split = |id, direction, parent, default| {
            let constraint = self.sizes[id as usize].unwrap_or(default);
            let [first, second] = Layout::new(direction, [constraint, Constraint::Min(3)]).areas(parent);
            let hit = match direction {
                Direction::Horizontal => Rect::new(second.x.saturating_sub(1), parent.y, 2, parent.height),
                Direction::Vertical => Rect::new(parent.x, second.y.saturating_sub(1), parent.width, 2),
            };
            if first.width > 0 && first.height > 0 && second.width > 0 && second.height > 0 {
                dividers.push(Divider {
                    split: id,
                    direction,
                    parent,
                    hit,
                });
            }
            [first, second]
        };
        let mut areas = [Rect::default(); 7];
        let [summary, body] = split(Split::RuntimeWorkerDetailRows, Direction::Vertical, area, Constraint::Length(8));
        let [periods, cycles] = split(
            Split::RuntimeWorkerDetailColumns,
            Direction::Horizontal,
            body,
            Constraint::Percentage(55),
        );
        areas[..3].copy_from_slice(&[summary, periods, cycles]);
        Arrangement { areas, dividers }
    }

    pub(super) fn cancel_drag(&mut self) {
        self.dragging = None;
    }

    pub(super) fn arrange(&self, tab: MonitorTab, area: Rect) -> Arrangement {
        let mut dividers = Vec::new();
        let mut split = |id, direction, parent, default| {
            let constraint = self.sizes[id as usize].unwrap_or(default);
            let [first, second] = Layout::new(direction, [constraint, Constraint::Min(3)]).areas(parent);
            let hit = match direction {
                Direction::Horizontal => Rect::new(second.x.saturating_sub(1), parent.y, 2, parent.height),
                Direction::Vertical => Rect::new(parent.x, second.y.saturating_sub(1), parent.width, 2),
            };
            if first.width > 0 && first.height > 0 && second.width > 0 && second.height > 0 {
                dividers.push(Divider {
                    split: id,
                    direction,
                    parent,
                    hit,
                });
            }
            [first, second]
        };
        let mut areas = [Rect::default(); 7];
        match tab {
            MonitorTab::Info => {
                let [activity, bottom] = split(Split::Info, Direction::Vertical, area, Constraint::Percentage(45));
                let [details, threads] = split(Split::InfoColumns, Direction::Horizontal, bottom, Constraint::Percentage(50));
                areas[..3].copy_from_slice(&[activity, details, threads]);
            }
            MonitorTab::Heaps => {
                let [summary, rest] = split(Split::HeapSummary, Direction::Vertical, area, Constraint::Length(6));
                let [tiers, details] = Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(rest);
                let [buckets, side] = split(Split::HeapColumns, Direction::Horizontal, details, Constraint::Percentage(52));
                let [hotspots, stack] = split(Split::HeapStack, Direction::Vertical, side, Constraint::Percentage(52));
                areas[..5].copy_from_slice(&[summary, tiers, buckets, hotspots, stack]);
            }
            MonitorTab::Allocations => {
                [areas[0], areas[1]] = split(Split::Allocations, Direction::Vertical, area, Constraint::Percentage(58));
            }
            MonitorTab::Primitives => {
                let [types, rest] = split(Split::PrimitiveTypes, Direction::Vertical, area, Constraint::Length(9));
                let [operations, details] = split(Split::PrimitiveOperations, Direction::Vertical, rest, Constraint::Length(10));
                let [hotspots, stack] = split(Split::PrimitiveStack, Direction::Horizontal, details, Constraint::Percentage(45));
                areas[..4].copy_from_slice(&[types, operations, hotspots, stack]);
            }
            MonitorTab::Threads => {
                let [top, bottom] = split(Split::ThreadRows, Direction::Vertical, area, Constraint::Percentage(42));
                let [threads, operations] = split(Split::ThreadColumns, Direction::Horizontal, top, Constraint::Percentage(45));
                let [participants, rest] = split(Split::ThreadParticipants, Direction::Horizontal, bottom, Constraint::Percentage(38));
                let [objects, stack] = split(Split::ThreadStack, Direction::Horizontal, rest, Constraint::Percentage(43));
                areas[..5].copy_from_slice(&[threads, operations, participants, objects, stack]);
            }
            MonitorTab::Runtime => {
                let [top, bottom] = split(Split::RuntimeRows, Direction::Vertical, area, Constraint::Percentage(38));
                let [workers, activity] = split(Split::RuntimeColumns, Direction::Horizontal, top, Constraint::Percentage(60));
                let [types, lower] = split(Split::RuntimeTaskColumns, Direction::Vertical, bottom, Constraint::Length(10));
                let [tasks, preview] = split(Split::RuntimeTaskDetails, Direction::Horizontal, lower, Constraint::Percentage(55));
                areas[..5].copy_from_slice(&[workers, activity, types, tasks, preview]);
            }
            MonitorTab::RuntimeTask => {
                let [top, bottom] = split(Split::RuntimeTaskRows, Direction::Vertical, area, Constraint::Percentage(48));
                let [summary, metrics] = split(Split::RuntimeTaskSummaryRows, Direction::Vertical, top, Constraint::Percentage(45));
                let [polls, durations] = split(
                    Split::RuntimeTaskPollColumns,
                    Direction::Horizontal,
                    metrics,
                    Constraint::Length(42),
                );
                let [poll_duration, scheduling_delay] = split(
                    Split::RuntimeTaskDurationColumns,
                    Direction::Horizontal,
                    durations,
                    Constraint::Percentage(50),
                );
                let [notice, events] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(bottom);
                let [operations, stack] = split(
                    Split::RuntimeTaskStackColumns,
                    Direction::Horizontal,
                    events,
                    Constraint::Percentage(50),
                );
                areas = [summary, polls, poll_duration, scheduling_delay, notice, operations, stack];
            }
            MonitorTab::Io => {
                [areas[0], areas[1]] = split(Split::Io, Direction::Vertical, area, Constraint::Percentage(35));
            }
            MonitorTab::Cache => {
                [areas[0], areas[1]] = split(Split::Cache, Direction::Vertical, area, Constraint::Percentage(35));
            }
            MonitorTab::Hotspots => {
                let direction = if area.width >= 110 {
                    Direction::Horizontal
                } else {
                    Direction::Vertical
                };
                [areas[0], areas[1]] = split(Split::Hotspots, direction, area, Constraint::Percentage(44));
            }
        }
        Arrangement { areas, dividers }
    }

    fn handle_mouse(&mut self, event: MouseEvent, tab: MonitorTab, area: Rect) {
        let arrangement = self.arrange(tab, area);
        self.handle_mouse_arrangement(event, tab, &arrangement);
    }

    fn handle_mouse_worker_detail(&mut self, event: MouseEvent, area: Rect) {
        let arrangement = self.arrange_runtime_worker_detail(area);
        self.handle_mouse_arrangement(event, MonitorTab::RuntimeTask, &arrangement);
    }

    fn handle_mouse_arrangement(&mut self, event: MouseEvent, tab: MonitorTab, arrangement: &Arrangement) {
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.dragging = arrangement
                    .dividers
                    .iter()
                    .find(|divider| divider.hit.contains((event.column, event.row).into()))
                    .map(|divider| (tab, divider.split));
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some((drag_tab, id)) = self.dragging else { return };
                if tab != drag_tab {
                    self.dragging = None;
                    return;
                }
                let Some(divider) = arrangement.dividers.iter().find(|divider| divider.split == id) else {
                    self.dragging = None;
                    return;
                };
                let (position, start, length, minimum) = match divider.direction {
                    Direction::Horizontal => (event.column, divider.parent.x, divider.parent.width, 12),
                    Direction::Vertical => (event.row, divider.parent.y, divider.parent.height, 3),
                };
                let constraint = dragged_constraint(position, start, length, minimum)
                    .expect("arrange only emits dividers when both panes have nonzero width and height");
                self.sizes[id as usize] = Some(constraint);
            }
            MouseEventKind::Up(MouseButton::Left) => self.dragging = None,
            _ => {}
        }
    }
}

impl App {
    pub(super) fn handle_mouse(&mut self, event: MouseEvent, area: Rect) {
        if let Some(help) = &self.help {
            help.handle_mouse(event);
            self.panels.cancel_drag();
            return;
        }
        if self.recording_configuration_popup.is_some()
            || self.task_search_popup.is_some()
            || self.filters.popup.is_some()
            || self.capture_started_at.is_some()
        {
            self.panels.dragging = None;
            return;
        }
        let tab = match self.screen {
            Screen::Browse => {
                self.panels.dragging = None;
                self.handle_row_click(event, area);
                return;
            }
            Screen::Connected { tab, .. } | Screen::Offline { tab, .. } => tab,
        };
        let [body, ..] = self.screen_areas(area);
        let [tabs, content] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(body);
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && let Some(selected) = tab_at(tabs, event.column, event.row)
        {
            if let Screen::Connected { tab, .. } | Screen::Offline { tab, .. } = &mut self.screen {
                *tab = selected;
            }
            self.panels.dragging = None;
            self.panels.rows.begin(area);
            return;
        }
        if matches!(self.screen, Screen::Offline { .. }) && tab == MonitorTab::Info {
            self.panels.dragging = None;
            return;
        }
        if tab == MonitorTab::Info && self.panels.arrange(tab, content).areas[2].contains((event.column, event.row).into()) {
            let key = info_scroll_key(event.kind);
            if let Some(key) = key {
                self.handle_key(key);
                return;
            }
        }
        if tab == MonitorTab::Heaps {
            self.panels.cancel_drag();
            if let Some(key) = info_scroll_key(event.kind) {
                if let Some((target, _)) = self.panels.rows.at(area, event.column, event.row) {
                    let capture = match &self.screen {
                        Screen::Connected { snapshot, .. } | Screen::Offline { snapshot, .. } => snapshot.as_deref(),
                        Screen::Browse => None,
                    };
                    match self.heap_view.backend(capture) {
                        AllocatorBackend::Snmalloc => self.heap_view.native.focus_list(target),
                        AllocatorBackend::Mimalloc => self.heap_view.mimalloc.focus_list(target),
                    }
                }
                self.handle_key(key);
            } else {
                self.handle_row_click(event, area);
            }
            return;
        }
        if tab == MonitorTab::RuntimeTask
            && matches!(
                self.runtime_view.detail_mode,
                super::app::RuntimeDetailMode::Worker | super::app::RuntimeDetailMode::WorkerCycles
            )
        {
            self.panels.handle_mouse_worker_detail(event, content);
            if self.panels.dragging.is_none() {
                self.handle_row_click(event, area);
            }
            return;
        }
        self.panels.handle_mouse(event, tab, content);
        if self.panels.dragging.is_none() {
            self.handle_row_click(event, area);
        }
    }

    fn handle_row_click(&mut self, event: MouseEvent, area: Rect) {
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && let Some((target, index)) = self.panels.rows.at(area, event.column, event.row)
        {
            self.panels.rows.begin(area);
            self.activate_mouse_row(target, index);
        }
    }
}

fn dragged_constraint(position: u16, start: u16, length: u16, minimum: u16) -> Option<Constraint> {
    if length == 0 {
        return None;
    }
    let minimum = minimum.min(length / 2);
    let offset = position.saturating_sub(start).clamp(minimum, length - minimum);
    Some(Constraint::Ratio(u32::from(offset), u32::from(length)))
}

const fn info_scroll_key(kind: MouseEventKind) -> Option<KeyCode> {
    match kind {
        MouseEventKind::ScrollUp => Some(KeyCode::Up),
        MouseEventKind::ScrollDown => Some(KeyCode::Down),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn minimum_panel_geometry_and_popup_cancel_drag() {
        use super::*;
        let mut panels = Panels::default();
        panels.sizes[Split::Io as usize] = Some(Constraint::Length(99));
        let layout = panels.arrange(MonitorTab::Io, Rect::new(0, 0, 100, 20));
        assert_eq!((layout.areas[0].height, layout.areas[1].height), (17, 3));
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let mut app = App::with_io(io);
        app.panels.dragging = Some((MonitorTab::Io, Split::Io));
        app.recording_configuration_popup = Some(super::super::app::RecordingConfigurationPopup::new(
            seismograph_protocol::message::RecordingConfiguration::default(),
        ));
        app.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Moved,
                column: 0,
                row: 0,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
            Rect::new(0, 0, 100, 20),
        );
        assert!(app.panels.dragging.is_none());
        app.recording_configuration_popup = None;
        app.handle_key(KeyCode::F(1));
        app.panels.dragging = Some((MonitorTab::Io, Split::Io));
        app.handle_mouse(mouse(MouseEventKind::Moved, 0, 0), Rect::new(0, 0, 100, 20));
        assert!(app.panels.dragging.is_none());
    }

    #[test]
    fn tab_mouse_rows_match_tiny_connected_layout() {
        for (height, expected) in [(3, MonitorTab::Info), (4, MonitorTab::Hotspots)] {
            let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
            let mut app = App::with_io(io);
            app.screen = Screen::Offline {
                path: "pending.seismograph".into(),
                tab: MonitorTab::Info,
                snapshot: None,
            };
            app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 11, 1), Rect::new(0, 0, 80, height));
            assert_eq!(offline_tab(&app), expected);
        }
    }

    use crossterm::event::KeyModifiers;

    use super::*;

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn offline_tab(app: &App) -> MonitorTab {
        match app.screen {
            Screen::Offline { tab, .. } => tab,
            _ => panic!("viewer must remain offline"),
        }
    }

    #[test]
    fn dragging_changes_only_the_selected_split_and_survives_resize() {
        let mut panels = Panels::default();
        let area = Rect::new(5, 3, 100, 40);
        let before = panels.arrange(MonitorTab::Runtime, area).areas;
        let divider = before[2].y;
        panels.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 10, divider),
            MonitorTab::Runtime,
            area,
        );
        panels.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, 33), MonitorTab::Runtime, area);
        panels.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 10, 33), MonitorTab::Runtime, area);
        let after = panels.arrange(MonitorTab::Runtime, area).areas;
        assert_eq!((after[0].height, after[1].width), (30, before[1].width));
        assert_eq!(panels.arrange(MonitorTab::Runtime, Rect::new(0, 0, 100, 80)).areas[0].height, 60);
        assert_eq!(
            panels.arrange(MonitorTab::Allocations, area).areas,
            Panels::default().arrange(MonitorTab::Allocations, area).areas
        );
        panels.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, 5), MonitorTab::Runtime, area);
        assert_eq!(panels.arrange(MonitorTab::Runtime, area).areas, after);
    }

    #[test]
    fn every_runtime_task_view_divider_is_draggable() {
        let area = Rect::new(0, 0, 180, 60);
        let expected = [
            Split::RuntimeTaskRows,
            Split::RuntimeTaskSummaryRows,
            Split::RuntimeTaskPollColumns,
            Split::RuntimeTaskDurationColumns,
            Split::RuntimeTaskStackColumns,
        ];
        let arrangement = Panels::default().arrange(MonitorTab::RuntimeTask, area);
        assert_eq!(
            arrangement.dividers.iter().map(|divider| divider.split).collect::<Vec<_>>(),
            expected
        );

        for expected_split in expected {
            let mut panels = Panels::default();
            let arrangement = panels.arrange(MonitorTab::RuntimeTask, area);
            let divider = arrangement.dividers.iter().find(|divider| divider.split == expected_split).unwrap();
            let down = match divider.direction {
                Direction::Horizontal => (divider.hit.x, divider.parent.y + divider.parent.height / 2),
                Direction::Vertical => (divider.parent.x + divider.parent.width / 2, divider.hit.y),
            };
            let drag = match divider.direction {
                Direction::Horizontal => (divider.hit.x.saturating_add(8).min(divider.parent.right() - 1), divider.hit.y),
                Direction::Vertical => (divider.hit.x, divider.hit.y.saturating_add(5).min(divider.parent.bottom() - 1)),
            };
            panels.handle_mouse(
                mouse(MouseEventKind::Down(MouseButton::Left), down.0, down.1),
                MonitorTab::RuntimeTask,
                area,
            );
            panels.handle_mouse(
                mouse(MouseEventKind::Drag(MouseButton::Left), drag.0, drag.1),
                MonitorTab::RuntimeTask,
                area,
            );
            assert!(panels.sizes[expected_split as usize].is_some());
        }
    }

    #[test]
    fn nested_horizontal_drag_is_clamped_and_tab_changes_cancel_it() {
        let mut panels = Panels::default();
        let area = Rect::new(0, 0, 100, 40);
        let before = panels.arrange(MonitorTab::Threads, area).areas;
        panels.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), before[4].x, 30),
            MonitorTab::Threads,
            area,
        );
        panels.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 200, 30), MonitorTab::Threads, area);
        let after = panels.arrange(MonitorTab::Threads, area).areas;
        assert_eq!(after[2], before[2]);
        assert!(after[4].width >= 12);
        panels.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 0, 0), MonitorTab::Cache, area);
        assert!(panels.dragging.is_none());
    }

    #[test]
    fn small_terminals_and_non_divider_clicks_are_safe() {
        assert_eq!(dragged_constraint(1, 0, 0, 3), None);
        assert_eq!(info_scroll_key(MouseEventKind::ScrollUp), Some(KeyCode::Up));
        assert_eq!(info_scroll_key(MouseEventKind::ScrollDown), Some(KeyCode::Down));
        let mut panels = Panels::default();
        for size in 0..8 {
            let area = Rect::new(0, 0, size, size);
            for tab in [
                MonitorTab::Info,
                MonitorTab::Heaps,
                MonitorTab::Allocations,
                MonitorTab::Primitives,
                MonitorTab::Threads,
                MonitorTab::Runtime,
                MonitorTab::Io,
                MonitorTab::Cache,
                MonitorTab::Hotspots,
            ] {
                assert!(
                    panels
                        .arrange(tab, area)
                        .areas
                        .iter()
                        .all(|pane| pane.right() <= area.right() && pane.bottom() <= area.bottom())
                );
            }
        }
        panels.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 10, 5),
            MonitorTab::Io,
            Rect::new(0, 0, 100, 40),
        );
        assert!(panels.dragging.is_none());

        panels.dragging = Some((MonitorTab::Runtime, Split::RuntimeRows));
        panels.handle_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 0, 0),
            MonitorTab::Runtime,
            Rect::new(0, 0, 0, 0),
        );
    }

    #[test]
    fn app_routes_viewer_mouse_events_but_blocks_modal_drags() {
        let mut app = App::offline("capture.seismograph".into());
        if let Screen::Offline { tab, .. } = &mut app.screen {
            *tab = MonitorTab::Allocations;
        }
        let terminal = Rect::new(0, 0, 100, 44);
        let content = Rect::new(0, 3, 100, 40);
        let before = app.panels.arrange(MonitorTab::Allocations, content).areas;
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, before[1].y), terminal);
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, 33), terminal);
        assert_eq!(app.panels.arrange(MonitorTab::Allocations, content).areas[0].height, 30);
        app.capture_started_at = Some(std::time::Instant::now());
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, 10), terminal);
        assert!(app.panels.dragging.is_none());
        assert_eq!(app.panels.arrange(MonitorTab::Allocations, content).areas[0].height, 30);
    }

    #[test]
    fn help_cancels_an_active_drag_and_blocks_row_activation() {
        use crossterm::event::KeyCode;

        let mut app = App::offline("capture.seismograph".into());
        if let Screen::Offline { tab, .. } = &mut app.screen {
            *tab = MonitorTab::Runtime;
        }
        let terminal = Rect::new(0, 0, 180, 44);
        let content = Rect::new(0, 3, 180, 40);
        let before = app.panels.arrange(MonitorTab::Runtime, content).areas;
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, before[2].y), terminal);
        assert!(app.panels.dragging.is_some());
        app.handle_key(KeyCode::F(1));
        assert!(app.panels.dragging.is_none());
        app.panels.rows.begin(terminal);
        app.panels
            .rows
            .register(before[0], 1, 0, 1, super::super::mouse::ListTarget::AsynchronousWorkers);
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, before[0].y + 2), terminal);
        assert_eq!(app.runtime_view.focus, super::super::app::RuntimeWorkersFocus::Asynchronous);
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, 33), terminal);
        app.handle_key(KeyCode::Esc);
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, 33), terminal);
        assert_eq!(app.panels.arrange(MonitorTab::Runtime, content).areas, before);
    }

    #[test]
    fn clicking_headers_selects_tabs_and_blocks_modal_input() {
        let mut app = App::offline("capture.seismograph".into());
        let terminal = Rect::new(5, 8, 140, 44);
        let mut x = terminal.x + 1;
        for (expected, title) in TABS {
            app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x + 2, terminal.y + 1), terminal);
            assert_eq!(offline_tab(&app), expected);
            assert!(app.panels.dragging.is_none());
            x += u16::try_from(title.len()).unwrap() + 1;
        }
        app.recording_configuration_popup = Some(super::super::app::RecordingConfigurationPopup::new(
            seismograph_protocol::message::RecordingConfiguration::default(),
        ));
        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), terminal.x + 3, terminal.y + 1),
            terminal,
        );
        assert_eq!(offline_tab(&app), MonitorTab::Cache);

        std::panic::catch_unwind(|| offline_tab(&App::new())).unwrap_err();
    }

    #[test]
    fn info_thread_panel_accepts_both_wheel_directions() {
        let mut app = App::offline("capture.seismograph".into());
        let area = Rect::new(0, 0, 100, 40);
        app.info_thread_selected = 1;

        app.handle_mouse(mouse(MouseEventKind::ScrollUp, 75, 25), area);
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 75, 25), area);

        assert!(app.info_thread_selected <= 1);
    }

    #[test]
    fn header_hit_testing_excludes_borders_dividers_and_clipped_titles() {
        let area = Rect::new(5, 8, 20, 3);
        assert_eq!(
            [
                tab_at(area, 8, 8),
                tab_at(area, 5, 9),
                tab_at(area, 8, 10),
                tab_at(area, 14, 9),
                tab_at(area, 8, 9),
                tab_at(area, 17, 9),
                tab_at(area, 24, 9),
                tab_at(Rect::new(0, 0, 1, 1), 0, 0),
            ],
            [
                None,
                None,
                None,
                None,
                Some(MonitorTab::Info),
                Some(MonitorTab::Hotspots),
                None,
                None
            ],
        );
    }

    #[test]
    fn runtime_layout_keeps_activity_beside_workers_and_tasks_below_types() {
        let panels = Panels::default();
        let area = Rect::new(0, 3, 180, 56);
        let areas = panels.arrange_runtime(area).areas;
        assert_eq!((areas[0].y, areas[1].y, areas[0].height), (areas[1].y, areas[0].y, areas[1].height));
        assert_eq!((areas[2].x, areas[3].x, areas[2].width), (area.x, area.x, area.width));
        assert_eq!(areas[2].bottom(), areas[3].y);
    }

    #[test]
    fn info_keeps_top_rates_and_lower_left_metrics_beside_thread_graphics() {
        let mut panels = Panels::default();
        let area = Rect::new(0, 3, 180, 56);
        let before = panels.arrange(MonitorTab::Info, area).areas;
        assert_eq!(before[0].width, area.width);
        assert_eq!((before[1].y, before[2].y), (before[0].bottom(), before[0].bottom()));
        assert_eq!((before[1].right(), before[2].right()), (before[2].x, area.right()));
        assert_eq!(before[1].width, before[2].width);
        panels.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), before[2].x, before[2].y + 2),
            MonitorTab::Info,
            area,
        );
        panels.handle_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), before[2].x - 10, before[2].y + 2),
            MonitorTab::Info,
            area,
        );
        let after = panels.arrange(MonitorTab::Info, area).areas;
        assert_eq!(after[0], before[0]);
        assert_eq!(after[2].width, before[2].width + 10);
    }
}
