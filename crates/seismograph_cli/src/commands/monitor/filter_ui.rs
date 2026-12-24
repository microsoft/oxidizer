// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc;
use std::thread;
use std::time::Instant;

use crossterm::event::KeyCode;
use performables::sync::channel::{Receiver, unbounded};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use super::app::{App, Screen};
use super::data::CapturedSnapshot;
use super::filter::{FilterSpec, RuntimeStackMode};
use super::filter_index::FilterIndex;
use super::table_ui;

#[derive(Default)]
pub(super) struct Filters {
    pub(super) applied: FilterSpec,
    pub(super) popup: Option<FilterPopup>,
    pending: Option<FilterSpec>,
    queued: bool,
    receiver: Option<Receiver<FilterCompletion>>,
    started_at: Option<Instant>,
}

struct FilterCompletion {
    index: Arc<FilterIndex>,
    spec: FilterSpec,
    snapshot: Box<CapturedSnapshot>,
}

#[derive(Clone, Debug)]
pub(super) struct FilterPopup {
    includes: String,
    excludes: String,
    show_unknown: bool,
    runtime_stack: RuntimeStackMode,
    selected: usize,
    error: Option<String>,
}

impl FilterPopup {
    fn new(spec: &FilterSpec) -> Self {
        Self {
            includes: spec.includes().to_owned(),
            excludes: spec.excludes().to_owned(),
            show_unknown: spec.show_unknown(),
            runtime_stack: spec.runtime_stack().clone(),
            selected: 0,
            error: None,
        }
    }

    fn edit(&mut self, code: KeyCode) {
        match code {
            KeyCode::Tab | KeyCode::Down => self.selected = (self.selected + 1) % 4,
            KeyCode::BackTab | KeyCode::Up => self.selected = (self.selected + 3) % 4,
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if self.selected >= 2 => {
                if self.selected == 2 {
                    self.show_unknown = !self.show_unknown;
                } else {
                    self.runtime_stack = match &self.runtime_stack {
                        RuntimeStackMode::Event => RuntimeStackMode::Spawn,
                        RuntimeStackMode::Spawn => RuntimeStackMode::Event,
                    };
                }
            }
            KeyCode::Char(character) if self.selected < 2 => {
                self.text().push(character);
                self.error = None;
            }
            KeyCode::Backspace | KeyCode::Delete if self.selected < 2 => {
                self.text().pop();
                self.error = None;
            }
            _ => {}
        }
    }

    fn text(&mut self) -> &mut String {
        if self.selected == 0 {
            &mut self.includes
        } else {
            &mut self.excludes
        }
    }

    fn parse(&self) -> Result<FilterSpec, super::filter::FilterParseError> {
        FilterSpec::parse(&self.includes, &self.excludes, self.show_unknown, self.runtime_stack.clone())
    }
}

impl Filters {
    pub(super) const fn is_running(&self) -> bool {
        self.started_at.is_some()
    }

    #[cfg(test)]
    pub(super) fn mark_running(&mut self, started_at: Instant) {
        self.started_at = Some(started_at);
    }

    /// Cancel publication, but retain the worker slot until its CPU work finishes.
    pub(super) fn invalidate(&mut self) {
        self.pending = None;
        self.queued = false;
    }

    fn start(&mut self, capture: &CapturedSnapshot, spec: FilterSpec, now: Instant) -> Result<(), String> {
        let index = capture
            .filter_index
            .as_ref()
            .ok_or("This snapshot has no filter index; capture a new snapshot or reopen the native file.")?;
        if self.receiver.is_some() {
            self.pending = Some(spec);
            self.queued = true;
            return Ok(());
        }
        let index = Arc::clone(index);
        let captured_at = capture.captured_at;
        let captured_instant = capture.captured_instant;
        let heap_error = capture.heap_error.clone();
        let worker_spec = spec.clone();
        let (sender, receiver) = unbounded();
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unobservable", reason = "The internal worker name only labels operating-system diagnostics.")]
        // #[gamma::skip(try.propagate_to_unwrap, tag = "native-adapter", reason = "A failed OS thread creation cannot be provoked deterministically; the failure is still returned to the caller.")]
        thread::Builder::new()
            .name("seismograph-filter".into())
            .spawn(move || {
                let mut snapshot = index.render(&worker_spec);
                snapshot.captured_at = captured_at;
                snapshot.captured_instant = captured_instant;
                snapshot.heap_error = heap_error;
                let completion = FilterCompletion {
                    index,
                    spec: worker_spec,
                    snapshot,
                };
                // The receiver only closes on application shutdown.
                let _receiver_closed = sender.send(completion);
            })
            .map_err(|error| format!("Failed to start filter worker: {error}"))?;
        self.pending = Some(spec);
        self.receiver = Some(receiver);
        self.started_at = Some(now);
        Ok(())
    }

    fn poll(&mut self) -> Option<Result<FilterCompletion, String>> {
        let receiver = self.receiver.as_ref()?;
        match receiver.try_recv() {
            Ok(completion) => {
                self.receiver = None;
                self.started_at = None;
                Some(Ok(completion))
            }
            Err(error) if error.is_empty() => None,
            Err(_) => {
                self.receiver = None;
                self.started_at = None;
                Some(Err("Filter worker stopped unexpectedly; press F to retry.".into()))
            }
        }
    }
}

impl App {
    pub(super) fn open_filter_popup(&mut self) {
        match self.filter_capture() {
            None if matches!(self.screen, Screen::Browse) => {
                self.status = "Connect to an application with Enter, then capture with s; or open a native snapshot file.".into();
            }
            None => self.status = "No snapshot to filter; press s to capture, or wait for the offline file to load.".into(),
            Some(capture) if capture.filter_index.is_none() => {
                self.status = "This snapshot has no filter index; capture again or reopen the native file.".into();
            }
            Some(_) => {
                let requested = self.filters.pending.as_ref().unwrap_or(&self.filters.applied);
                self.filters.popup = Some(FilterPopup::new(requested));
            }
        }
    }

    pub(super) fn handle_filter_key(&mut self, code: KeyCode) {
        if code == KeyCode::Esc {
            self.filters.popup = None;
            return;
        }
        let Some(popup) = self.filters.popup.as_mut() else {
            return;
        };
        if code != KeyCode::Enter {
            popup.edit(code);
            return;
        }
        match popup.parse() {
            Ok(spec) => match self.start_filter(spec) {
                Ok(()) => self.filters.popup = None,
                Err(error) => {
                    self.status.clone_from(&error);
                    if let Some(popup) = &mut self.filters.popup {
                        popup.error = Some(error);
                    }
                }
            },
            Err(error) => popup.error = Some(error.to_string()),
        }
    }

    fn start_filter(&mut self, spec: FilterSpec) -> Result<(), String> {
        let capture = match &self.screen {
            Screen::Connected { snapshot, .. } | Screen::Offline { snapshot, .. } => snapshot.as_deref(),
            Screen::Browse => None,
        }
        .ok_or("No snapshot to filter; capture a snapshot or open a native file first.")?;
        self.filters.start(capture, spec, self.io.instant())?;
        self.status = if self.filters.queued {
            "Latest filter queued; waiting for the current filter worker to finish.".into()
        } else {
            "Filtering snapshot in background; current view remains available.".into()
        };
        Ok(())
    }

    pub(super) fn filter_snapshot_arrived(&mut self) {
        let requested = self.filters.pending.clone().unwrap_or_else(|| self.filters.applied.clone());
        self.filters.invalidate();
        if requested.is_active() {
            if let Err(error) = self.start_filter(requested) {
                self.status = error;
            }
        } else {
            self.filters.applied = requested;
        }
    }

    pub(super) fn poll_filter(&mut self) -> bool {
        let Some(result) = self.filters.poll() else {
            return false;
        };
        self.finish_filter_result(result)
    }

    #[cfg(test)]
    pub(super) fn wait_for_filter(&mut self) -> bool {
        let deadline = (!testing::watchdogs_disabled()).then(|| Instant::now() + testing::TEST_TIMEOUT);
        let mut completed = false;
        while self.filters.receiver.is_some() {
            let result_ready = self.filters.receiver.as_ref().is_some_and(|receiver| !receiver.is_empty());
            let was_queued = self.filters.queued;
            completed |= self.poll_filter();
            // Fail immediately if a broken poll leaves ready work untouched; watchdogs are disabled during mutation testing.
            if result_ready {
                if was_queued {
                    assert!(!self.filters.queued, "poll_filter did not advance a queued filter request");
                } else {
                    assert!(self.filters.receiver.is_none(), "poll_filter did not drain a ready filter result");
                }
            }
            if self.filters.receiver.is_some() {
                if let Some(deadline) = deadline {
                    assert!(Instant::now() < deadline, "timed out waiting for the filter worker");
                }
                thread::yield_now();
            }
        }
        completed
    }

    fn finish_filter_result(&mut self, result: Result<FilterCompletion, String>) -> bool {
        let pending = self.filters.pending.take();
        let queued = std::mem::take(&mut self.filters.queued);
        match result {
            // Only a request that was neither canceled nor replaced can publish its result.
            Ok(completion) if !queued && pending.is_some() => self.finish_filter(completion),
            Ok(_) => {}
            Err(error) => self.status = error,
        }
        if queued
            && let Some(spec) = pending
            && let Err(error) = self.start_filter(spec)
        {
            self.status = error;
        }
        true
    }

    fn finish_filter(&mut self, completion: FilterCompletion) {
        let snapshot = match &mut self.screen {
            Screen::Connected { snapshot, .. } | Screen::Offline { snapshot, .. } => snapshot,
            Screen::Browse => return,
        };
        if !snapshot
            .as_ref()
            .and_then(|capture| capture.filter_index.as_ref())
            .is_some_and(|index| Arc::ptr_eq(index, &completion.index))
        {
            return;
        }
        *snapshot = Some(completion.snapshot);
        self.filters.applied = completion.spec;
        self.reset_filtered_views();
        self.status = if self.filters.applied.is_active() {
            "Stack filters applied; source accepted/overwritten and global counters, and heap topology are unfiltered.".into()
        } else {
            "Stack filters cleared; all captured records are shown.".into()
        };
    }

    fn filter_capture(&self) -> Option<&CapturedSnapshot> {
        match &self.screen {
            Screen::Connected { snapshot, .. } | Screen::Offline { snapshot, .. } => snapshot.as_deref(),
            Screen::Browse => None,
        }
    }

    pub(super) fn filter_banner_height(&self) -> u16 {
        if !matches!(self.screen, Screen::Browse) && (self.filters.applied.is_active() || self.filters.started_at.is_some()) {
            4
        } else {
            0
        }
    }

    pub(super) fn draw_filter_banner(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "The early return avoids building text; a zero-height area cannot display it.")]
        if area.height == 0 {
            return;
        }
        let mut lines = Vec::new();
        if let Some(start) = self.filters.started_at {
            let state = if self.filters.queued { "Latest filter queued" } else { "Filtering" };
            lines.push(Line::from(format!(
                " {state}... {:.1}s - current view remains available",
                self.io.instant().saturating_duration_since(start).as_secs_f64()
            )));
        } else if self.filter_capture().is_some_and(|capture| capture.model().selection().active) {
            lines.push(Line::from(" Stack filters active (F to edit)"));
        } else {
            lines.push(Line::from(" Stack filter rules retained - current view is unfiltered (F to retry)"));
        }
        if let Some(capture) = self.filter_capture() {
            let summary = capture.model().selection();
            let count = |name, counts: &seismograph_model::filter::SelectionCounts| {
                format!("{name} {}/{} (unknown {})", counts.selected, counts.reported, counts.unknown)
            };
            lines.push(Line::from(format!(
                " {} | {}",
                count("Events", &summary.events),
                count("Allocations", &summary.allocations)
            )));
            lines.push(Line::from(format!(" {}", count("Tasks", &summary.tasks))));
        } else {
            lines.push(Line::from(" Waiting for an indexed snapshot."));
            lines.push(Line::default());
        }
        lines.push(Line::from(
            " Unfiltered: source accepted/overwritten counters, whole-process counters and heap topology.",
        ));
        frame.render_widget(Paragraph::new(lines).style(Style::default().fg(Color::Yellow)), area);
    }

    // #[gamma::skip(all, reason = "This private popup renderer controls field layout, truncation, validation text, focus, and cursor placement")]
    pub(super) fn draw_filter_popup(&self, frame: &mut ratatui::Frame<'_>) {
        let Some(popup) = &self.filters.popup else {
            return;
        };
        let area = super::table_ui::centered_rect(frame.area(), 100, 17);
        let block = Block::default()
            .title(" Stack filters - whole records ")
            .title_bottom(" F1 help | Tab/up/down fields | Enter apply | Esc cancel ")
            .borders(Borders::ALL);
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let [help, fields, error] = Layout::vertical([Constraint::Length(5), Constraint::Length(4), Constraint::Min(1)]).areas(inner);
        frame.render_widget(
            Paragraph::new(
                "Comma/space-separated: crate:name module:crate::module\n\
                 function:crate::module::name | Empty rules reset all records.\n\
                 Any captured frame; includes OR, exclusions win.\n\
                 Symbol owners, not execution lineage or generic type arguments.\n\
                 Missing stacks: enable backtraces or show Unknown. Edit text at end.",
            )
            .wrap(Wrap { trim: false }),
            help,
        );
        let rows = [
            ("Include", popup.includes.clone()),
            ("Exclude", popup.excludes.clone()),
            ("Unknown stacks", if popup.show_unknown { "show" } else { "hide" }.into()),
            ("Runtime stack", format!("{} (left/right to change)", popup.runtime_stack.label())),
        ];
        for (index, (label, value)) in rows.into_iter().enumerate() {
            let y = fields.y.saturating_add(u16::try_from(index).unwrap_or(u16::MAX));
            if y >= fields.bottom() {
                break;
            }
            let selected = index == popup.selected;
            let prefix = format!("{}{label}: ", if selected { "> " } else { "  " });
            let value = if selected && index < 2 { format!("{value}|") } else { value };
            let prefix_width = Line::from(prefix.as_str()).width();
            let value = visible_tail(&value, usize::from(fields.width).saturating_sub(prefix_width));
            let style = if selected {
                table_ui::selection_style(true)
            } else {
                Style::default()
            };
            frame.render_widget(
                Paragraph::new(format!("{prefix}{value}")).style(style),
                Rect::new(fields.x, y, fields.width, 1),
            );
        }
        frame.render_widget(
            Paragraph::new(
                popup
                    .error
                    .as_deref()
                    .unwrap_or("Left/right/space changes options. Backspace/Delete removes the last character."),
            )
            .style(Style::default().fg(if popup.error.is_some() { Color::Red } else { Color::Gray }))
            .wrap(Wrap { trim: false }),
            error,
        );
    }
}

fn visible_tail(value: &str, width: usize) -> String {
    let mut used = 0;
    let characters: Vec<_> = value
        .chars()
        .rev()
        .take_while(|character| {
            used += Line::from(character.to_string()).width();
            used <= width
        })
        .collect();
    characters.into_iter().rev().collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::{DecodedSnapshot, Symbol};
    use seismograph_protocol::message::RecordingConfiguration;
    use seismograph_protocol::monitor::{InstanceId, MonitorDescriptor};

    use super::super::app::MonitorTab;
    use super::super::test_ui::buffer_text;
    use super::*;

    #[test]
    fn filter_popup_width_is_exactly_one_hundred_columns() {
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let mut app = App::with_io(io);
        app.filters.popup = Some(FilterPopup::new(&FilterSpec::default()));
        let mut terminal = Terminal::new(TestBackend::new(120, 25)).unwrap();
        terminal.draw(|frame| app.draw_filter_popup(frame)).unwrap();
        insta::assert_snapshot!("filter_popup_default", buffer_text(&terminal));
    }

    #[test]
    fn popup_editing_respects_field_boundaries_and_clears_errors() {
        let mut popup = FilterPopup::new(&FilterSpec::default());
        popup.error = Some("bad rule".into());
        popup.edit(KeyCode::Char('a'));
        assert_eq!(
            (&popup.includes, &popup.excludes, &popup.error),
            (&"a".to_owned(), &String::new(), &None)
        );
        popup.edit(KeyCode::Char(' '));
        assert_eq!(popup.includes, "a ");
        assert!(!popup.show_unknown);
        popup.edit(KeyCode::Down);
        popup.edit(KeyCode::Right);
        assert_eq!(popup.runtime_stack, RuntimeStackMode::Event);
        popup.edit(KeyCode::Char('b'));
        popup.error = Some("bad rule".into());
        popup.edit(KeyCode::Backspace);
        assert_eq!(
            (&popup.includes, &popup.excludes, &popup.error),
            (&"a ".to_owned(), &String::new(), &None)
        );
        popup.edit(KeyCode::Tab);
        popup.error = Some("keep".into());
        popup.edit(KeyCode::Char('x'));
        popup.edit(KeyCode::Delete);
        assert_eq!(
            (popup.selected, &popup.excludes, &popup.error),
            (2, &String::new(), &Some("keep".into()))
        );
        popup.edit(KeyCode::Char(' '));
        assert!(popup.show_unknown);
        popup.edit(KeyCode::Right);
        assert!(!popup.show_unknown);
        popup.edit(KeyCode::Tab);
        popup.edit(KeyCode::Char(' '));
        assert_eq!(popup.runtime_stack, RuntimeStackMode::Spawn);
        popup.edit(KeyCode::Char('x'));
        popup.edit(KeyCode::Backspace);
        assert_eq!((&popup.includes, &popup.excludes), (&"a ".to_owned(), &String::new()));
        popup.edit(KeyCode::Tab);
        assert_eq!(popup.selected, 0);
        popup.edit(KeyCode::BackTab);
        assert_eq!(popup.selected, 3);
    }

    fn capture() -> Box<CapturedSnapshot> {
        let events = (1..=2)
            .map(|id| {
                Event::new(
                    ThreadId::new(id),
                    EventSequence::new(id),
                    EventKind::ArcClone,
                    EventPayload::Object(ObjectId::new(id)),
                )
                .timestamp(EventTimestamp::from_ticks(id))
                .call_stack(vec![Address::new(id)])
            })
            .collect();
        let symbols = [(1, "app::work"), (2, "noise::work")]
            .into_iter()
            .map(|(address, symbol)| {
                let mut value = Symbol::new(Address::new(address));
                value.name = Some(symbol.into());
                value
            })
            .collect();
        let mut capture = super::super::snapshot::prepare({
            let mut updated = DecodedSnapshot::default();
            updated.events = {
                let mut updated = Events::default();
                updated.total_events = 2;
                updated.events = events;
                updated
            };
            updated.symbols = symbols;
            updated
        })
        .unwrap();
        capture.captured_at = Some(SystemTime::UNIX_EPOCH);
        capture.captured_instant = Some(Instant::now());
        capture
    }

    fn offline() -> App {
        let mut app = App::offline("example.seismograph".into());
        app.finish_offline_load(capture());
        app
    }

    fn connect_with_capture(app: &mut App) {
        let owner = seismograph_protocol::monitor::MonitorOwner::current().unwrap();
        let instance_id = InstanceId::from_bytes([1; 16]);
        app.screen = Screen::Connected {
            descriptor: MonitorDescriptor {
                name: "test".into(),
                instance: None,
                process_id: 1,
                instance_id,
                endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(&std::env::temp_dir(), &owner, 1, instance_id),
                owner,
            },
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Threads,
            snapshot: Some(capture()),
        };
    }

    fn wait_for_filter(app: &mut App) {
        assert!(app.wait_for_filter());
    }

    fn include_app() -> FilterSpec {
        FilterSpec::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap()
    }

    fn offline_snapshot_mut(app: &mut App) -> &mut Option<Box<CapturedSnapshot>> {
        match &mut app.screen {
            Screen::Offline { snapshot, .. } => snapshot,
            _ => panic!("test app must remain offline"),
        }
    }

    fn offline_tab_mut(app: &mut App) -> &mut MonitorTab {
        match &mut app.screen {
            Screen::Offline { tab, .. } => tab,
            _ => panic!("test app must remain offline"),
        }
    }

    #[test]
    fn editing_preserves_drafts_and_navigates_options() {
        let mut popup = FilterPopup::new(&FilterSpec::default());
        for character in "crate:app".chars() {
            popup.edit(KeyCode::Char(character));
        }
        popup.edit(KeyCode::Char('q'));
        popup.edit(KeyCode::Delete);
        popup.edit(KeyCode::Tab);
        popup.edit(KeyCode::Down);
        popup.edit(KeyCode::Right);
        popup.edit(KeyCode::Tab);
        popup.edit(KeyCode::Char(' '));
        assert_eq!(
            popup.parse().unwrap(),
            FilterSpec::parse("crate:app", "", true, RuntimeStackMode::Spawn).unwrap()
        );
    }

    #[test]
    fn reopening_filter_preserves_exclusions_unknown_policy_and_stack_mode() {
        let mut app = offline();
        let spec = FilterSpec::parse(
            "crate:app",
            "  module:other::private, function:app::hidden  ",
            true,
            RuntimeStackMode::Spawn,
        )
        .unwrap();
        app.start_filter(spec.clone()).unwrap();
        wait_for_filter(&mut app);

        app.open_filter_popup();

        assert_eq!(app.filters.popup.as_ref().unwrap().parse().unwrap(), spec);
    }

    #[test]
    fn applying_filter_resets_panel_positions_but_preserves_display_options() {
        use super::super::app::{
            CacheFocus, GroupHistogram, IoFocus, PrimitiveFocus, RuntimeDetailMode, RuntimeSectionFocus, RuntimeWorkersFocus, ThreadFocus,
        };
        use super::super::data::AllocationStackFilter;

        let mut app = offline();
        app.allocation_view.descending = false;
        app.allocation_view.stack_filter = AllocationStackFilter::All;
        app.primitive_view.descending = false;
        app.primitive_view.stack_filter = AllocationStackFilter::All;
        app.thread_view.stack_filter = AllocationStackFilter::All;
        app.runtime_view.group_histogram = GroupHistogram::Secondary;
        app.runtime_view.events.stack_filter = AllocationStackFilter::All;
        let expected = (
            app.heap_view,
            app.allocation_view,
            app.primitive_view,
            app.thread_view,
            app.runtime_view,
            app.io_view,
            app.cache_view,
        );
        app.allocation_view.selected = 4;
        app.allocation_view.stack_scroll = 2;
        app.primitive_view.focus = PrimitiveFocus::Hotspots;
        app.primitive_view.primitive_selected = 4;
        app.primitive_view.operation_selected = 3;
        app.primitive_view.hotspot_selected = 2;
        app.primitive_view.stack_scroll = 1;
        app.thread_view.focus = ThreadFocus::Objects;
        app.thread_view.thread_selected = 4;
        app.thread_view.operation_selected = 3;
        app.thread_view.participant_selected = 2;
        app.thread_view.object_selected = 1;
        app.thread_view.stack_scroll = 2;
        app.runtime_view.focus = RuntimeWorkersFocus::Blocking;
        app.runtime_view.section = RuntimeSectionFocus::GroupTasks;
        app.runtime_view.detail_mode = RuntimeDetailMode::Events;
        app.runtime_view.runtime_selected = 4;
        app.runtime_view.blocking_selected = 4;
        app.runtime_view.blocking_task_selected = 3;
        app.runtime_view.task_selected = 3;
        app.runtime_view.task_selected_explicitly = true;
        app.runtime_view.activity_scroll = 2;
        app.runtime_view.events.event_selected = 3;
        app.runtime_view.events.stack_scroll = 2;
        app.runtime_view.events.stack_horizontal_scroll = 1;
        app.io_view.focus = IoFocus::Operations;
        app.io_view.resource_selected = 4;
        app.io_view.operation_selected = 3;
        app.cache_view.focus = CacheFocus::Operations;
        app.cache_view.tier_selected = 4;
        app.cache_view.operation_selected = 3;

        app.start_filter(include_app()).unwrap();
        wait_for_filter(&mut app);

        assert_eq!(
            (
                app.heap_view,
                app.allocation_view,
                app.primitive_view,
                app.thread_view,
                app.runtime_view,
                app.io_view,
                app.cache_view,
            ),
            expected
        );
    }

    #[test]
    fn editing_covers_reverse_navigation_excludes_and_ignored_keys() {
        let mut popup = FilterPopup::new(&FilterSpec::default());
        popup.edit(KeyCode::BackTab);
        popup.edit(KeyCode::Left);
        popup.edit(KeyCode::Up);
        popup.edit(KeyCode::Up);
        popup.edit(KeyCode::Char('x'));
        popup.edit(KeyCode::Esc);

        assert_eq!(popup.selected, 1);
        assert_eq!(popup.excludes, "x");
        assert!(!popup.show_unknown);
        assert_eq!(popup.runtime_stack, RuntimeStackMode::Spawn);
        popup.selected = 3;
        popup.edit(KeyCode::Left);
        assert_eq!(popup.runtime_stack, RuntimeStackMode::Event);
    }

    #[test]
    fn visible_input_tail_keeps_the_end_cursor() {
        assert_eq!(visible_tail("crate:long_name|", 5), "name|");
        assert_eq!(visible_tail("anything|", 0), "");
    }

    #[test]
    fn animated_status_tracks_filter_workers_without_a_capture() {
        let mut app = App::new();
        app.filters.started_at = Some(app.io.instant());

        assert!(app.has_animated_status());
    }

    #[test]
    fn no_snapshot_is_an_actionable_error() {
        let mut app = App::offline("example.seismograph".into());
        app.open_filter_popup();
        assert!(app.filters.popup.is_none());
        assert!(app.status.contains("No snapshot"));

        let mut browser = App::new();
        browser.open_filter_popup();
        assert!(browser.status.contains("Connect to an application"));
        browser.handle_filter_key(KeyCode::Enter);
        assert!(browser.filters.popup.is_none());
        assert!(browser.start_filter(FilterSpec::default()).is_err());
    }

    #[test]
    fn stopped_filter_workers_report_errors_and_clear_busy_state() {
        let mut filters = Filters::default();
        let (sender, receiver) = unbounded::<FilterCompletion>();
        drop(sender);
        filters.receiver = Some(receiver);
        filters.started_at = Some(Instant::now());

        assert!(matches!(
            filters.poll(),
            Some(Err(message)) if message == "Filter worker stopped unexpectedly; press F to retry."
        ));
        assert!(filters.receiver.is_none());
        assert!(filters.started_at.is_none());
    }

    #[test]
    fn missing_index_errors_propagate_through_popup_snapshot_and_queue_paths() {
        let expected = "This snapshot has no filter index; capture a new snapshot or reopen the native file.";
        let mut app = offline();
        offline_snapshot_mut(&mut app).as_mut().unwrap().filter_index = None;
        app.filters.popup = Some(FilterPopup::new(&include_app()));
        app.handle_filter_key(KeyCode::Enter);
        assert_eq!(app.filters.popup.as_ref().unwrap().error.as_deref(), Some(expected));
        assert_eq!(app.status, expected);

        app.filters.applied = include_app();
        app.status.clear();
        app.filter_snapshot_arrived();
        assert_eq!(app.status, expected);

        let (sender, receiver) = unbounded::<FilterCompletion>();
        drop(sender);
        app.filters.receiver = Some(receiver);
        app.filters.started_at = Some(Instant::now());
        app.filters.queued = true;
        app.filters.pending = Some(include_app());
        app.poll_filter();
        assert_eq!(app.status, expected);
    }

    #[test]
    fn current_filter_completion_is_ignored_after_switching_to_browse() {
        let mut app = offline();
        let index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        let completion = FilterCompletion {
            snapshot: index.render(&include_app()),
            index,
            spec: include_app(),
        };
        app.filters.started_at = Some(app.io.instant());
        app.screen = Screen::Browse;

        app.finish_filter(completion);

        assert!(matches!(app.screen, Screen::Browse));
        assert_eq!(app.filter_banner_height(), 0);
    }

    #[test]
    fn modal_input_cannot_quit_and_cancel_preserves_the_applied_view() {
        let mut app = offline();
        let original_index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        assert!(!app.handle_key(KeyCode::Char('F')));
        assert!(!app.handle_key(KeyCode::Char('q')));
        assert!(!app.handle_key(KeyCode::Enter));
        let mut terminal = Terminal::new(TestBackend::new(120, 25)).unwrap();
        terminal.draw(|frame| app.draw_filter_popup(frame)).unwrap();
        insta::assert_snapshot!("filter_popup_invalid_rule_error", buffer_text(&terminal));
        // This is the first visible character of the validation error.
        assert_eq!(terminal.backend().buffer()[(11, 14)].style().fg, Some(Color::Red));
        assert!(!app.handle_key(KeyCode::Esc));
        assert!(app.filters.popup.is_none());
        assert_eq!(app.filters.applied, FilterSpec::default());
        assert!(Arc::ptr_eq(
            app.filter_capture().unwrap().filter_index.as_ref().unwrap(),
            &original_index
        ));
        assert!(app.handle_key(KeyCode::Char('q')));
    }

    #[test]
    fn offline_apply_reset_preserves_capture_times_and_draft_text() {
        let mut app = offline();
        offline_snapshot_mut(&mut app).as_mut().unwrap().heap_error = Some("Allocator data is unavailable.".into());
        let original = app.filter_capture().unwrap();
        let times = (original.captured_at, original.captured_instant);
        app.handle_key(KeyCode::Char('F'));
        for character in "crate:app".chars() {
            app.handle_key(KeyCode::Char(character));
        }
        app.handle_key(KeyCode::Enter);
        assert!(app.filters.popup.is_none());
        assert_eq!(app.status, "Filtering snapshot in background; current view remains available.");
        assert_eq!(app.filter_banner_height(), 4);
        wait_for_filter(&mut app);
        let filtered = app.filter_capture().unwrap();
        assert_eq!(filtered.model().selection().events.selected, 1);
        assert_eq!((filtered.captured_at, filtered.captured_instant), times);
        assert_eq!(filtered.heap_error.as_deref(), Some("Allocator data is unavailable."));
        app.handle_key(KeyCode::Char('F'));
        assert_eq!(app.filters.popup.as_ref().unwrap().includes, "crate:app");
        for _ in 0.."crate:app".len() {
            app.handle_key(KeyCode::Backspace);
        }
        app.handle_key(KeyCode::Enter);
        wait_for_filter(&mut app);
        assert_eq!(app.filter_capture().unwrap().model().selection().events.selected, 2);
        assert!(!app.filters.applied.is_active());
        assert_eq!(app.status, "Stack filters cleared; all captured records are shown.");
        assert_eq!(app.filter_banner_height(), 0);
    }

    #[test]
    fn a_result_for_an_old_index_cannot_replace_the_current_capture() {
        let mut app = offline();
        let original_index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        app.finish_offline_load(capture());
        let current_index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        app.finish_filter(FilterCompletion {
            snapshot: original_index.render(&include_app()),
            index: original_index,
            spec: include_app(),
        });
        assert_eq!(app.filter_capture().unwrap().model().selection().events.selected, 2);
        assert!(Arc::ptr_eq(
            app.filter_capture().unwrap().filter_index.as_ref().unwrap(),
            &current_index
        ));
    }

    #[test]
    fn disconnect_reconnect_invalidates_even_the_same_index() {
        let mut app = offline();
        let index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        let (sender, receiver) = unbounded();
        app.filters.pending = Some(include_app());
        app.filters.receiver = Some(receiver);
        app.filters.invalidate();
        app.screen = Screen::Browse;
        app.screen = Screen::Offline {
            path: "reopened.seismograph".into(),
            tab: MonitorTab::Info,
            snapshot: Some(index.render(&FilterSpec::default())),
        };
        sender
            .send(FilterCompletion {
                snapshot: index.render(&include_app()),
                index,
                spec: include_app(),
            })
            .unwrap_or_else(|_| panic!("disconnecting must retain the active worker receiver"));
        assert!(app.poll_filter());
        assert_eq!(app.filters.applied, FilterSpec::default());
        assert_eq!(app.filter_capture().unwrap().model().selection().events.selected, 2);
    }

    #[test]
    fn new_snapshot_supersedes_pending_filter_and_live_captures_reapply_it() {
        let mut app = offline();
        app.start_filter(include_app()).unwrap();
        app.finish_offline_load(capture());
        let replacement = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        wait_for_filter(&mut app);
        assert!(Arc::ptr_eq(
            app.filter_capture().unwrap().filter_index.as_ref().unwrap(),
            &replacement
        ));
        assert_eq!(app.filter_capture().unwrap().model().selection().events.selected, 1);
        connect_with_capture(&mut app);
        app.filter_snapshot_arrived();
        wait_for_filter(&mut app);
        assert_eq!(app.filters.applied, include_app());
        assert_eq!(app.filter_capture().unwrap().model().selection().events.selected, 1);
    }

    #[test]
    fn pending_reset_stays_reset_when_a_new_capture_arrives() {
        let mut app = offline();
        app.start_filter(include_app()).unwrap();
        wait_for_filter(&mut app);
        app.start_filter(FilterSpec::default()).unwrap();
        app.finish_offline_load(capture());
        assert!(!app.filters.applied.is_active());
        assert!(app.filters.pending.is_none());
        wait_for_filter(&mut app);
        assert_eq!(app.filter_capture().unwrap().model().selection().events.selected, 2);
    }

    #[test]
    fn busy_filter_requests_coalesce_without_replacing_the_worker_slot() {
        let mut app = offline();
        let index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        let (sender, receiver) = unbounded();
        app.filters.receiver = Some(receiver);
        app.filters.started_at = Some(Instant::now());
        app.start_filter(include_app()).unwrap();
        app.start_filter(FilterSpec::default()).unwrap();
        let latest = FilterSpec::parse("crate:noise", "", false, RuntimeStackMode::Spawn).unwrap();
        app.start_filter(latest.clone()).unwrap();
        assert_eq!(app.status, "Latest filter queued; waiting for the current filter worker to finish.");
        app.open_filter_popup();
        assert_eq!(app.filters.popup.as_ref().unwrap().parse().unwrap(), latest);
        app.handle_filter_key(KeyCode::Esc);
        assert!(app.filters.queued);
        assert_eq!(app.filters.pending.as_ref(), Some(&latest));
        assert!(matches!(app.filters.receiver.as_ref().unwrap().try_recv(), Err(error) if error.is_empty()));
        sender
            .send(FilterCompletion {
                snapshot: index.render(&include_app()),
                index,
                spec: include_app(),
            })
            .unwrap_or_else(|_| panic!("queuing requests must retain the active worker receiver"));
        assert!(app.poll_filter());
        assert_eq!(app.filters.applied, FilterSpec::default());
        assert_eq!(app.filter_capture().unwrap().model().selection().events.selected, 2);

        wait_for_filter(&mut app);
        assert_eq!(app.filters.applied, latest);
        assert_eq!(app.filter_capture().unwrap().model().selection().events.selected, 1);
        assert_eq!(
            app.status,
            "Stack filters applied; source accepted/overwritten and global counters, and heap topology are unfiltered."
        );
    }

    #[test]
    fn snapshot_and_connection_invalidation_retain_the_busy_worker_slot() {
        let mut app = offline();
        let index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        let (sender, receiver) = unbounded();
        app.filters.receiver = Some(receiver);
        app.filters.started_at = Some(Instant::now());
        app.start_filter(include_app()).unwrap();
        app.finish_offline_load(capture());
        assert!(app.filters.queued);
        connect_with_capture(&mut app);
        (app.io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        assert!(!app.handle_key(KeyCode::Esc));
        assert!(matches!(app.screen, Screen::Browse));
        assert!(app.filters.receiver.is_some());
        assert!(!app.filters.queued);
        assert!(app.filters.pending.is_none());
        app.screen = Screen::Offline {
            path: "reopened.seismograph".into(),
            tab: MonitorTab::Info,
            snapshot: Some(capture()),
        };
        let current_index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        app.start_filter(include_app()).unwrap();
        sender
            .send(FilterCompletion {
                snapshot: index.render(&FilterSpec::default()),
                index,
                spec: FilterSpec::default(),
            })
            .unwrap_or_else(|_| panic!("snapshot and connection changes must retain the active worker receiver"));
        wait_for_filter(&mut app);
        assert_eq!(app.filters.applied, include_app());
        assert!(Arc::ptr_eq(
            app.filter_capture().unwrap().filter_index.as_ref().unwrap(),
            &current_index
        ));
    }

    #[test]
    fn missing_index_cannot_silently_apply() {
        let mut app = offline();
        offline_snapshot_mut(&mut app).as_mut().unwrap().filter_index = None;
        app.handle_key(KeyCode::Char('F'));
        assert!(app.filters.popup.is_none());
        assert!(app.status.contains("no filter index"));
        assert!(app.start_filter(include_app()).is_err());
    }

    #[test]
    fn starting_a_filter_without_a_snapshot_explains_how_to_continue() {
        let mut app = offline();
        *offline_snapshot_mut(&mut app) = None;

        let error = app.start_filter(include_app()).unwrap_err();

        assert_eq!(error, "No snapshot to filter; capture a snapshot or open a native file first.");
        assert!(!app.filters.is_running());
    }

    #[test]
    fn filter_modal_blocks_an_already_started_panel_drag() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mut app = offline();
        *offline_tab_mut(&mut app) = MonitorTab::Runtime;
        let area = Rect::new(0, 0, 120, 40);
        let content = Rect::new(0, 3, 120, 36);
        let before = app.panels.arrange(MonitorTab::Runtime, content).areas;
        let mouse = |kind, row| MouseEvent {
            kind,
            column: 5,
            row,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), before[1].y), area);
        app.handle_key(KeyCode::Char('F'));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 30), area);
        app.handle_key(KeyCode::Esc);
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 32), area);
        assert_eq!(app.panels.arrange(MonitorTab::Runtime, content).areas, before);
    }

    #[test]
    fn filter_popup_and_summary_are_visible_in_the_terminal() {
        let mut app = offline();
        *offline_tab_mut(&mut app) = MonitorTab::Primitives;
        app.start_filter(include_app()).unwrap();
        wait_for_filter(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        insta::assert_snapshot!("filter_banner_active", buffer_text(&terminal));

        let index = Arc::clone(app.filter_capture().unwrap().filter_index.as_ref().unwrap());
        *offline_snapshot_mut(&mut app) = Some(index.render(&FilterSpec::default()));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        insta::assert_snapshot!("filter_banner_retained_unfiltered", buffer_text(&terminal));

        app.handle_key(KeyCode::Char('F'));
        app.filters.popup.as_mut().unwrap().runtime_stack = RuntimeStackMode::Spawn;
        terminal.draw(|frame| app.draw(frame)).unwrap();
        insta::assert_snapshot!("filter_popup_spawn_hide_unknown", buffer_text(&terminal));

        app.filters.popup.as_mut().unwrap().show_unknown = true;
        terminal.draw(|frame| app.draw(frame)).unwrap();
        insta::assert_snapshot!("filter_popup_spawn_show_unknown", buffer_text(&terminal));

        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let mut no_capture = offline();
        no_capture.io = io.clone();
        *offline_snapshot_mut(&mut no_capture) = None;
        no_capture.filters.started_at = Some(io.instant());
        no_capture.filters.queued = true;
        let mut banner = Terminal::new(TestBackend::new(100, 4)).unwrap();
        banner.draw(|frame| no_capture.draw_filter_banner(frame, frame.area())).unwrap();
        insta::assert_snapshot!("filter_banner_queued_waiting", buffer_text(&banner));

        let mut compact_banner = Terminal::new(TestBackend::new(100, 1)).unwrap();
        compact_banner
            .draw(|frame| no_capture.draw_filter_banner(frame, frame.area()))
            .unwrap();
        insta::assert_snapshot!("filter_banner_queued_compact", buffer_text(&compact_banner));
    }

    #[test]
    fn filter_progress_uses_the_selected_clock() {
        let (io, control) = seismograph_protocol::io::MonitorIo::new_mocked();
        let mut app = offline();
        app.io = io.clone();
        app.start_filter(include_app()).unwrap();
        assert_eq!(app.filters.started_at, Some(io.instant()));
        control.advance_time(Duration::from_secs(5));
        let mut terminal = Terminal::new(TestBackend::new(120, 4)).unwrap();
        terminal.draw(|frame| app.draw_filter_banner(frame, frame.area())).unwrap();
        insta::assert_snapshot!("filter_banner_progress_5s", buffer_text(&terminal));
        wait_for_filter(&mut app);
    }

    #[test]
    fn offline_test_helpers_reject_non_offline_apps() {
        assert!(
            std::panic::catch_unwind(|| {
                let mut app = App::new();
                let _ = offline_snapshot_mut(&mut app);
            })
            .is_err()
        );
        assert!(
            std::panic::catch_unwind(|| {
                let mut app = App::new();
                let _ = offline_tab_mut(&mut app);
            })
            .is_err()
        );
    }
}
