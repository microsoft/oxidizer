// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Inferred task operations, their task-only occurrences, and the selected stack.

#[cfg(test)]
use ratatui::layout::Layout;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Row, Table, TableState};

use super::super::app::{
    RuntimeDetailMode, RuntimeViewState, TaskEventOperationSort, TaskEventsFocus, TaskEventsViewState, TaskOccurrenceSort,
};
use super::super::data::{AllocationStackFilter, RuntimeTaskSummary};
use super::super::formatting::{format_count, format_runtime_duration};
use super::super::mouse::{ListTarget, MouseRows};
#[cfg(test)]
use super::super::runtime_timeline::Interval;
use super::super::runtime_timeline::PollIdentity;
use super::super::table_ui;
use super::super::task_events::{TaskEvent, TaskEventSummary, TaskEventsSnapshot, TaskObject, TaskOperation};
use super::draw_empty_panel_with_message;

#[derive(Clone, Copy)]
struct OccurrenceTable<'a> {
    operation: Option<&'a TaskOperation>,
    occurrences: Option<&'a [(&'a TaskObject, &'a TaskEvent)]>,
    offset_origin: Option<u64>,
}

impl<'a> OccurrenceTable<'a> {
    const fn new(
        operation: Option<&'a TaskOperation>,
        occurrences: Option<&'a [(&'a TaskObject, &'a TaskEvent)]>,
        offset_origin: Option<u64>,
    ) -> Self {
        Self {
            operation,
            occurrences,
            offset_origin,
        }
    }
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    [notice, operations_area, occurrences_area, stack_area]: [Rect; 4],
    task: Option<&RuntimeTaskSummary>,
    snapshot: Option<&TaskEventsSnapshot>,
    runtime_view: RuntimeViewState,
) {
    if notice.is_empty() && operations_area.is_empty() && occurrences_area.is_empty() && stack_area.is_empty() {
        return;
    }
    let events = task.and_then(|task| snapshot?.tasks.get(&(task.runtime_id, task.task_id)));
    let selected_poll = task.and_then(|task| {
        let selected = runtime_view
            .selected_poll(task.runtime_id, task.task_id)?
            .min(task.metrics.poll_executions.len().saturating_sub(1));
        task.metrics
            .poll_executions
            .get(selected)
            .map(|poll| (selected, poll.interval, poll.identity))
    });
    let selected_interval = selected_poll.map(|(_, interval, _)| interval);
    let selected_identity = selected_poll.and_then(|(_, _, identity)| identity);
    let caption = task.map_or_else(
        || "Select a task to browse inferred operations.".to_owned(),
        |task| {
            let poll = selected_poll
                .map(|(selected, _, _)| selected)
                .map_or_else(|| "all polls".into(), |selected| format!("poll {}", selected + 1));
            format!(
                "{}:task{} | {poll} | {} inferred events across workers | capture: {} unassigned, {} ambiguous | e focus, F1 details",
                task.runtime_id,
                task.task_id,
                events.map_or(0, |events| events.inferred_events),
                snapshot.map_or(0, |snapshot| snapshot.unassigned_events),
                snapshot.map_or(0, |snapshot| snapshot.ambiguous_events),
            )
        },
    );
    frame.render_widget(Paragraph::new(caption), notice);
    let view = runtime_view.events;
    let operations = events.map(|events| sorted_operations(events, view, selected_identity));
    let operation = operations
        .as_ref()
        .and_then(|operations| operations.get(view.operation_selected.min(operations.len().saturating_sub(1))))
        .copied();
    let occurrences = operation.map(|operation| sorted_occurrences(operation, view, selected_identity));
    let offset_origin = selected_interval
        .map(|poll| poll.start)
        .or_else(|| events.and_then(first_task_event_timestamp));
    let occurrence = occurrences
        .as_ref()
        .and_then(|occurrences| occurrences.get(view.event_selected.min(occurrences.len().saturating_sub(1))))
        .copied();
    let focused = runtime_view.detail_mode == RuntimeDetailMode::Events;
    draw_operations(
        frame,
        mouse,
        operations_area,
        operations.as_deref(),
        selected_identity,
        view,
        focused,
    );
    draw_occurrences(
        frame,
        mouse,
        occurrences_area,
        OccurrenceTable::new(operation, occurrences.as_deref(), offset_origin),
        view,
        focused,
    );
    draw_stack(frame, stack_area, occurrence, offset_origin, view);
}

fn first_task_event_timestamp(task: &TaskEventSummary) -> Option<u64> {
    task.operations
        .iter()
        .filter_map(|operation| operation.occurrences().next().map(|(_, event)| event.timestamp))
        .min()
}

pub(in crate::commands::monitor) fn sorted_operations(
    task: &TaskEventSummary,
    view: TaskEventsViewState,
    poll: Option<PollIdentity>,
) -> Vec<&TaskOperation> {
    let mut operations = task
        .operations
        .iter()
        .filter(|operation| operation_event_count(operation, poll) != 0)
        .collect::<Vec<_>>();
    operations.sort_unstable_by(|left, right| {
        let ordering = match view.operation_sort {
            TaskEventOperationSort::Operation => left.kind.label().cmp(right.kind.label()),
            TaskEventOperationSort::Events => operation_event_count(left, poll).cmp(&operation_event_count(right, poll)),
        };
        let ordering = table_ui::directed(ordering, view.operation_descending);
        ordering.then_with(|| left.kind.label().cmp(right.kind.label()))
    });
    operations
}

pub(in crate::commands::monitor) fn sorted_occurrences(
    operation: &TaskOperation,
    view: TaskEventsViewState,
    poll: Option<PollIdentity>,
) -> Vec<(&TaskObject, &TaskEvent)> {
    let mut occurrences = operation
        .occurrences()
        .filter(|(_, event)| event_matches_poll(event, poll))
        .collect::<Vec<_>>();
    occurrences.sort_unstable_by(|(left_object, left), (right_object, right)| {
        let ordering = match view.occurrence_sort {
            TaskOccurrenceSort::Time => left.timestamp.cmp(&right.timestamp),
            TaskOccurrenceSort::Thread => left.thread_id.cmp(&right.thread_id),
            TaskOccurrenceSort::Sequence => left.sequence.cmp(&right.sequence),
            TaskOccurrenceSort::Object => left_object.object_id.cmp(&right_object.object_id),
        };
        let ordering = table_ui::directed(ordering, view.occurrence_descending);
        ordering
            .then_with(|| left.timestamp.cmp(&right.timestamp))
            .then_with(|| left.sequence.cmp(&right.sequence))
    });
    occurrences
}

fn operation_event_count(operation: &TaskOperation, poll: Option<PollIdentity>) -> u64 {
    poll.map_or(operation.events, |poll| {
        u64::try_from(
            operation
                .occurrences()
                .filter(|(_, event)| event_matches_poll(event, Some(poll)))
                .count(),
        )
        .unwrap_or(u64::MAX)
    })
}

fn event_matches_poll(event: &TaskEvent, poll: Option<PollIdentity>) -> bool {
    poll.is_none_or(|poll| event.poll == Some(poll))
}

#[cfg(test)]
fn areas(area: Rect, focus: TaskEventsFocus) -> [Rect; 3] {
    if area.width < 110 {
        return match focus {
            TaskEventsFocus::Operations => [area, Rect::default(), Rect::default()],
            TaskEventsFocus::Occurrences => {
                let [events, stack] = Layout::vertical([Constraint::Percentage(40), Constraint::Min(0)]).areas(area);
                [Rect::default(), events, stack]
            }
        };
    }
    Layout::horizontal([Constraint::Length(32), Constraint::Percentage(40), Constraint::Min(0)]).areas(area)
}

fn draw_operations(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    operations: Option<&[&TaskOperation]>,
    poll: Option<PollIdentity>,
    view: TaskEventsViewState,
    focused: bool,
) {
    if area.is_empty() {
        return;
    }
    let Some(operations) = operations.filter(|operations| !operations.is_empty()) else {
        draw_empty_panel_with_message(
            frame,
            area,
            " Operations ",
            Some("No attributable retained operations. Poll evidence may be missing or sampled."),
        );
        return;
    };
    let selected = view.operation_selected.min(operations.len().saturating_sub(1));
    let visible = usize::from(area.height.saturating_sub(3));
    let first = selected.saturating_sub(visible.saturating_sub(1));
    let rows = operations.iter().skip(first).take(visible).map(|operation| {
        let row = Row::new([
            operation.kind.label().to_owned(),
            format_count(operation_event_count(operation, poll)),
        ]);
        if operation.kind.is_contention() {
            row.style(Style::default().fg(Color::Yellow))
        } else {
            row
        }
    });
    let widths = [Constraint::Min(12), Constraint::Length(6)];
    let sorts = [TaskEventOperationSort::Operation, TaskEventOperationSort::Events];
    let targets = [
        ListTarget::TaskOperationHeader(TaskEventOperationSort::Operation),
        ListTarget::TaskOperationHeader(TaskEventOperationSort::Events),
    ];
    let table = Table::new(rows, widths)
        .header(
            Row::new(table_ui::sort_headers(
                vec!["Operation", "Events"],
                &sorts,
                view.operation_sort,
                view.operation_descending,
            ))
            .style(Style::default().add_modifier(Modifier::BOLD)),
        )
        .row_highlight_style(table_ui::selection_style(focused && view.focus == TaskEventsFocus::Operations))
        .block(table_ui::focused_block(
            " Operations ",
            focused && view.focus == TaskEventsFocus::Operations,
        ));
    let mut state = TableState::default().with_selected(Some(selected.saturating_sub(first)));
    frame.render_stateful_widget(table, area, &mut state);
    mouse.register(
        area,
        1,
        first.saturating_add(state.offset()),
        operations.len(),
        ListTarget::TaskOperations,
    );
    table_ui::register_headers(mouse, area, &widths, &targets);
}

fn draw_occurrences(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    table: OccurrenceTable<'_>,
    view: TaskEventsViewState,
    focused: bool,
) {
    if area.is_empty() {
        return;
    }
    let Some(operation) = table.operation else {
        draw_empty_panel_with_message(frame, area, " Task occurrences ", Some("Select an operation."));
        return;
    };
    let occurrences = table.occurrences.unwrap_or_default();
    let count = occurrences.len();
    let selected = view.event_selected.min(count.saturating_sub(1));
    let visible = usize::from(area.height.saturating_sub(3));
    let first = selected.saturating_sub(visible.saturating_sub(1));
    let rows = occurrences.iter().skip(first).take(visible).map(|(object, event)| {
        Row::new([
            format_event_offset(event.timestamp, table.offset_origin),
            event.thread_id.to_string(),
            event.sequence.to_string(),
            format!("0x{:x}", object.object_id),
        ])
    });
    let title = format!(" Task occurrences | {} ", operation.kind.label());
    let widths = [
        Constraint::Min(12),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Length(18),
    ];
    let sorts = [
        TaskOccurrenceSort::Time,
        TaskOccurrenceSort::Thread,
        TaskOccurrenceSort::Sequence,
        TaskOccurrenceSort::Object,
    ];
    let targets = [
        ListTarget::TaskOccurrenceHeader(TaskOccurrenceSort::Time),
        ListTarget::TaskOccurrenceHeader(TaskOccurrenceSort::Thread),
        ListTarget::TaskOccurrenceHeader(TaskOccurrenceSort::Sequence),
        ListTarget::TaskOccurrenceHeader(TaskOccurrenceSort::Object),
    ];
    let table = Table::new(rows, widths)
        .header(
            Row::new(table_ui::sort_headers(
                vec!["Offset", "Thread", "Sequence", "Object"],
                &sorts,
                view.occurrence_sort,
                view.occurrence_descending,
            ))
            .style(Style::default().add_modifier(Modifier::BOLD)),
        )
        .row_highlight_style(table_ui::selection_style(focused && view.focus == TaskEventsFocus::Occurrences))
        .block(table_ui::focused_block(
            title,
            focused && view.focus == TaskEventsFocus::Occurrences,
        ));
    let mut state = TableState::default().with_selected((count > 0).then_some(selected.saturating_sub(first)));
    frame.render_stateful_widget(table, area, &mut state);
    mouse.register(area, 1, first.saturating_add(state.offset()), count, ListTarget::TaskOccurrences);
    table_ui::register_headers(mouse, area, &widths, &targets);
}

fn draw_stack(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    occurrence: Option<(&TaskObject, &TaskEvent)>,
    offset_origin: Option<u64>,
    view: TaskEventsViewState,
) {
    if area.is_empty() {
        return;
    }
    let Some((object, event)) = occurrence else {
        draw_empty_panel_with_message(frame, area, " Event stack ", Some("Select a retained occurrence."));
        return;
    };
    let mode = match view.stack_filter {
        AllocationStackFilter::All => "Complete captured stack",
        AllocationStackFilter::Application if event.relative_stack_known => "Task-relative application stack",
        AllocationStackFilter::Application => "Application stack; task boundary unknown (untrimmed)",
    };
    let frames = event.stack(view.stack_filter);
    let mut lines = vec![
        Line::from(format!(
            "Thread {} / sequence {} / offset {}",
            event.thread_id,
            event.sequence,
            format_event_offset(event.timestamp, offset_origin)
        )),
        Line::from(format!("{:?} | {}", event.kind, event.detail)),
        Line::from(object.identity_note),
        Line::from(mode),
    ];
    if frames.is_empty() {
        lines.push(Line::from("Backtrace unavailable for this event."));
    } else {
        lines.extend(
            frames
                .iter()
                .enumerate()
                .map(|(index, frame)| Line::from(format!("{index:>3}  {frame}"))),
        );
    }

    let inner = Block::default().borders(Borders::ALL).inner(area);
    let maximum = lines.len().saturating_sub(usize::from(inner.height));
    let horizontal_maximum = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .saturating_sub(usize::from(inner.width));
    let horizontal = view
        .stack_horizontal_scroll
        .min(u16::try_from(horizontal_maximum).unwrap_or(u16::MAX));
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(view.stack_scroll.min(maximum))
                .take(usize::from(inner.height))
                .collect::<Vec<_>>(),
        )
        .scroll((0, horizontal))
        .block(table_ui::focused_block(" Event stack ", false)),
        area,
    );
}

fn format_event_offset(timestamp: u64, origin: Option<u64>) -> String {
    format_runtime_duration(timestamp.saturating_sub(origin.unwrap_or(timestamp)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph::recorder::event::{Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, WorkerId};
    use seismograph::recorder::thread::{ThreadId, ThreadLog};
    use seismograph::recorder::{Policies, Policy};

    use super::*;

    fn rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let width = usize::from(terminal.backend().buffer().area.width);
        terminal
            .backend()
            .buffer()
            .content
            .chunks(width)
            .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
            .collect()
    }

    fn event(sequence: u64, kind: EventKind, payload: EventPayload) -> Event {
        Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence * 10),
            kind,
            payload,
            call_stack: Vec::new(),
        }
    }

    fn task_event(sequence: u64, kind: EventKind, duration: u64) -> Event {
        event(
            sequence,
            kind,
            EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                worker_id: WorkerId::from_raw(1),
                type_id: None,
                subject_id: 1,
                related_id: 0,
                value_0: duration,
                value_1: 0,
            }),
        )
    }

    #[test]
    fn gamma_survivor_task_operation_paging_and_complete_stack_order() {
        use seismograph::recorder::event::Address;
        let mut operation = event(3, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(7)));
        operation.call_stack = vec![Address::new(0x1234)];
        let events = Events {
            clock: EventClock::ProcessMonotonic,
            total_events: 6,
            recording: Policies {
                runtime_tasks: Policy::all(true),
                general_events: Policy::all(true),
                arc_dereferences: Policy::all(true),
                ..Policies::default()
            },
            threads: vec![ThreadLog {
                thread_id: ThreadId::new(1),
                total_events: 6,
                ..ThreadLog::default()
            }],
            events: vec![
                task_event(1, EventKind::TaskPollStarted, 0),
                event(2, EventKind::ArcClone, EventPayload::Object(ObjectId::new(8))),
                operation,
                event(4, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(7))),
                event(5, EventKind::MutexRelease, EventPayload::Object(ObjectId::new(7))),
                task_event(6, EventKind::TaskPollFinished, 50),
            ],
            ..Events::default()
        };
        let snapshot = TaskEventsSnapshot::from_events(&events, &[], None);
        let task = &snapshot.tasks[&(1, 1)];
        let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
        let mut view = super::super::super::app::App::with_io(io).runtime_view.events;
        view.operation_selected = 1;
        let mouse = MouseRows::default();
        let mut terminal = Terminal::new(TestBackend::new(100, 5)).unwrap();
        let operations = sorted_operations(task, view, None);
        terminal
            .draw(|frame| {
                mouse.begin(frame.area());
                draw_operations(frame, &mouse, frame.area(), Some(&operations), None, view, true);
            })
            .unwrap();
        assert_eq!(
            mouse.at(terminal.backend().buffer().area, 1, 2),
            Some((ListTarget::TaskOperations, 0))
        );
        assert_eq!(
            mouse.at(terminal.backend().buffer().area, 1, 3),
            Some((ListTarget::TaskOperations, 1))
        );
        assert_eq!(terminal.backend().buffer()[(1, 3)].bg, Color::Cyan);
        view.focus = TaskEventsFocus::Occurrences;
        view.event_selected = 1;
        let operation = task
            .operations
            .iter()
            .find(|operation| operation.kind == super::super::super::data::ThreadOperationKind::MutexAccess)
            .unwrap();
        let occurrences = sorted_occurrences(operation, view, None);
        let offset_origin = first_task_event_timestamp(task);
        terminal
            .draw(|frame| {
                mouse.begin(frame.area());
                draw_occurrences(
                    frame,
                    &mouse,
                    frame.area(),
                    OccurrenceTable::new(Some(operation), Some(&occurrences), offset_origin),
                    view,
                    true,
                );
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(1, 3)].bg, Color::Cyan);
        let occurrence = operation.occurrence(0).unwrap();
        view.stack_filter = AllocationStackFilter::All;
        let mut terminal = Terminal::new(TestBackend::new(100, 9)).unwrap();
        terminal
            .draw(|frame| draw_stack(frame, frame.area(), Some(occurrence), offset_origin, view))
            .unwrap();
        let rows = rows(&terminal);
        assert!(rows[1].contains("Thread 1 / sequence 3 / offset 10ns"));
        assert!(rows[2].contains("MutexAccess"));
        assert!(rows[3].contains("Same-family address observations"));
        assert!(rows[4].contains("Complete captured stack"));
        assert!(rows[5].contains("0x0000000000001234"));
        view.stack_scroll = usize::MAX;
        terminal = Terminal::new(TestBackend::new(100, 5)).unwrap();
        terminal
            .draw(|frame| draw_stack(frame, frame.area(), Some(occurrence), offset_origin, view))
            .unwrap();
        let last = (0..100).map(|x| terminal.backend().buffer()[(x, 3)].symbol()).collect::<String>();
        assert!(last.contains("0x0000000000001234"));
        view.stack_scroll = 0;
        view.stack_horizontal_scroll = u16::MAX;
        terminal = Terminal::new(TestBackend::new(60, 9)).unwrap();
        terminal
            .draw(|frame| draw_stack(frame, frame.area(), Some(occurrence), offset_origin, view))
            .unwrap();
        let first = (1..59).map(|x| terminal.backend().buffer()[(x, 1)].symbol()).collect::<String>();
        assert!(first.trim().is_empty());
    }

    #[test]
    fn selected_poll_filters_operations_occurrences_and_counts() {
        let events = Events {
            clock: EventClock::ProcessMonotonic,
            total_events: 7,
            recording: Policies {
                runtime_tasks: Policy::all(true),
                general_events: Policy::all(true),
                arc_dereferences: Policy::all(true),
                ..Policies::default()
            },
            threads: vec![ThreadLog {
                thread_id: ThreadId::new(1),
                total_events: 7,
                ..ThreadLog::default()
            }],
            events: vec![
                task_event(1, EventKind::TaskPollStarted, 0),
                event(2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(7))),
                task_event(3, EventKind::TaskPollFinished, 20),
                task_event(4, EventKind::TaskPollStarted, 0),
                event(5, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(7))),
                event(6, EventKind::ArcClone, EventPayload::Object(ObjectId::new(8))),
                task_event(7, EventKind::TaskPollFinished, 30),
            ],
            ..Events::default()
        };
        let snapshot = TaskEventsSnapshot::from_events(&events, &[], None);
        let task = &snapshot.tasks[&(1, 1)];
        let view = super::super::super::app::App::new().runtime_view.events;
        let first_interval = Interval { start: 10, end: 30 };
        let first_poll = task
            .operations
            .iter()
            .flat_map(TaskOperation::occurrences)
            .find_map(|(_, event)| (event.timestamp == 20).then_some(event.poll).flatten())
            .unwrap();

        let operations = sorted_operations(task, view, Some(first_poll));
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].kind, super::super::super::data::ThreadOperationKind::MutexAccess);
        assert_eq!(operation_event_count(operations[0], Some(first_poll)), 1);
        let occurrences = sorted_occurrences(operations[0], view, Some(first_poll));
        assert_eq!(occurrences.len(), 1);
        assert_eq!(occurrences[0].1.timestamp, 20);
        assert_eq!(format_event_offset(occurrences[0].1.timestamp, Some(first_interval.start)), "10ns");
    }

    #[test]
    fn touching_polls_filter_by_poll_identity_instead_of_timestamp() {
        let mut events = vec![
            task_event(1, EventKind::TaskPollStarted, 0),
            event(2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(7))),
            task_event(3, EventKind::TaskPollFinished, 20),
            task_event(4, EventKind::TaskPollStarted, 0),
            event(5, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(7))),
            task_event(6, EventKind::TaskPollFinished, 10),
        ];
        for (index, timestamp) in [10, 30, 30, 30, 30, 40].into_iter().enumerate() {
            events[index].timestamp = EventTimestamp::from_ticks(timestamp);
        }
        let snapshot = TaskEventsSnapshot::from_events(
            &Events {
                clock: EventClock::ProcessMonotonic,
                total_events: 6,
                recording: Policies {
                    runtime_tasks: Policy::all(true),
                    general_events: Policy::all(true),
                    ..Policies::default()
                },
                threads: vec![ThreadLog {
                    thread_id: ThreadId::new(1),
                    total_events: 6,
                    ..ThreadLog::default()
                }],
                events,
                ..Events::default()
            },
            &[],
            None,
        );
        let task = &snapshot.tasks[&(1, 1)];
        let operation = task
            .operations
            .iter()
            .find(|operation| operation.kind == super::super::super::data::ThreadOperationKind::MutexAccess)
            .unwrap();
        let view = super::super::super::app::App::new().runtime_view.events;

        let first_poll = operation.occurrence(0).unwrap().1.poll.unwrap();
        let second_poll = operation.occurrence(1).unwrap().1.poll.unwrap();
        let first = sorted_occurrences(operation, view, Some(first_poll));
        let second = sorted_occurrences(operation, view, Some(second_poll));

        assert_eq!(first.iter().map(|(_, event)| event.sequence).collect::<Vec<_>>(), [2]);
        assert_eq!(second.iter().map(|(_, event)| event.sequence).collect::<Vec<_>>(), [5]);
    }

    #[test]
    fn wide_event_columns_stay_side_by_side_even_in_short_rows() {
        let area = Rect::new(2, 30, 180, 10);
        for focus in [TaskEventsFocus::Operations, TaskEventsFocus::Occurrences] {
            let [operations, occurrences, stack] = areas(area, focus);
            assert_eq!((operations.y, occurrences.y, stack.y), (area.y, area.y, area.y));
            assert_eq!((operations.height, occurrences.height, stack.height), (10, 10, 10));
            assert_eq!(
                (operations.right(), occurrences.right(), stack.right()),
                (occurrences.x, stack.x, area.right())
            );
        }
    }

    #[test]
    fn event_offsets_use_jiff_durations_from_the_task_origin() {
        assert_eq!(format_event_offset(30, Some(20)), "10ns");
        assert_eq!(format_event_offset(1_254, Some(20)), "1.23µs");
        assert_eq!(format_event_offset(10, None), "0ns");
    }

    #[test]
    fn compact_event_focus_uses_the_available_space_without_hidden_targets() {
        for width in [0, 1, 40, 80, 109] {
            let area = Rect::new(0, 0, width, 20);
            assert_eq!(areas(area, TaskEventsFocus::Operations), [area, Rect::default(), Rect::default()]);
            let [operations, occurrences, stack] = areas(area, TaskEventsFocus::Occurrences);
            assert_eq!(operations, Rect::default());
            assert_eq!((occurrences.width, stack.width), (area.width, area.width));
            assert_eq!((occurrences.bottom(), stack.bottom()), (stack.y, area.bottom()));
        }
    }

    #[test]
    fn stack_panel_explains_unknown_boundaries_and_missing_backtraces() {
        let events = Events {
            clock: EventClock::ProcessMonotonic,
            total_events: 3,
            recording: Policies {
                runtime_tasks: Policy::all(true),
                general_events: Policy::all(true),
                ..Policies::default()
            },
            threads: vec![ThreadLog {
                thread_id: ThreadId::new(1),
                total_events: 3,
                ..ThreadLog::default()
            }],
            events: vec![
                task_event(1, EventKind::TaskPollStarted, 0),
                event(2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(7))),
                task_event(3, EventKind::TaskPollFinished, 20),
            ],
            ..Events::default()
        };
        let mut snapshot = TaskEventsSnapshot::from_events(&events, &[], None);
        let operation = &mut snapshot.tasks.get_mut(&(1, 1)).unwrap().operations[0];
        let object = &mut operation.objects[0];
        Arc::make_mut(&mut object.history)[0].relative_stack_known = false;
        let occurrence = Some((&*object, &object.history[0]));
        let offset_origin = Some(object.history[0].timestamp);
        let mut view = super::super::super::app::App::new().runtime_view.events;
        view.stack_filter = AllocationStackFilter::Application;
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();

        terminal
            .draw(|frame| draw_stack(frame, frame.area(), occurrence, offset_origin, view))
            .unwrap();

        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(text.contains("boundary unknown"));
        assert!(text.contains("Backtrace unavailable"));
    }
}
