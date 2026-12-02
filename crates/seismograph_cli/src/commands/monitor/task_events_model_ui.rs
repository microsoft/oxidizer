// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Selected task operations and related histories over the pure model.

use crossterm::event::KeyCode;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::Paragraph;
use seismograph::recorder::event::{Address, EventPayload};
use seismograph_model::operations::Operation;
use seismograph_model::runtime::{PollId, TaskKey};
use seismograph_model::task_history::HistoryId;
use seismograph_model::{EventCollection, EventId, EventRef, ObjectIdentity};

use super::app::{RuntimeDetailMode, RuntimeViewState, TaskEventOperationSort, TaskEventsFocus, TaskOccurrenceSort};
use super::data::CapturedSnapshot;
use super::formatting::{format_count, format_runtime_duration, identity_note, operation_label};
use super::grid::{self, Column, Grid, Page, Presentation, Source};
use super::mouse::{ListTarget, MouseRows};
use super::runtime::RuntimeTaskSummary;
use super::runtime_timeline::PollIdentity;
use super::task_events::TaskEvent;

#[derive(Default)]
pub(super) struct Queries {
    operations: Grid<OperationRow>,
    occurrences: Grid<OccurrenceRow>,
    event: Option<(EventId, TaskEvent)>,
}

#[derive(Clone)]
struct OperationRow {
    operation: Operation,
    events: u64,
}

#[derive(Clone)]
struct OccurrenceRow {
    event_id: EventId,
    history_id: HistoryId,
    object_id: u64,
    timestamp: u64,
    thread_id: u64,
    sequence: u64,
    origin: u64,
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    [notice, operations_area, occurrences_area, stack_area]: [Rect; 4],
    snapshot: &CapturedSnapshot,
    task: &RuntimeTaskSummary,
    view: RuntimeViewState,
) {
    let key = TaskKey::new(
        seismograph::recorder::runtime::RuntimeId::from_raw(task.runtime_id)
            .expect("runtime presentation identities originate from the model"),
        seismograph::recorder::runtime::TaskId::from_raw(task.task_id).expect("task presentation identities originate from the model"),
    );
    let history_model = snapshot.model().task_history();
    let events = snapshot.model().capture().events();
    let Some(history) = history_model.task(&key) else {
        frame.render_widget(
            Paragraph::new(format!(
                "{}:task{} | all polls | 0 inferred events across workers | capture: {} unassigned, {} ambiguous | e focus, F1 details",
                task.runtime_id,
                task.task_id,
                history_model.summary().unassigned(),
                history_model.summary().ambiguous()
            )),
            notice,
        );
        grid::draw_message(
            frame,
            operations_area,
            " Operations ".into(),
            "No attributable retained operations. Poll evidence may be missing or sampled.",
            view.detail_mode == RuntimeDetailMode::Events && view.events.focus == TaskEventsFocus::Operations,
        );
        return;
    };
    let selected_poll = selected_poll(task, view);
    frame.render_widget(
        Paragraph::new(format!(
            "{}:task{} | {} | {} inferred events across workers | capture: {} unassigned, {} ambiguous | e focus, F1 details",
            task.runtime_id,
            task.task_id,
            view.selected_poll(task.runtime_id, task.task_id)
                .map_or_else(|| "all polls".into(), |index| format!("poll {}", index + 1)),
            history.events(),
            history_model.summary().unassigned(),
            history_model.summary().ambiguous()
        )),
        notice,
    );
    let mut queries = snapshot.ui.task_history.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let operation_page = queries.operations.load(
        Source::values([
            task.runtime_id,
            task.task_id,
            selected_poll.as_ref().map_or(u64::MAX, |poll| poll.thread_id().get()),
            selected_poll.as_ref().map_or(u64::MAX, |poll| poll.finish_sequence().get()),
        ]),
        operation_sort_index(view.events.operation_sort),
        view.events.operation_descending,
        || {
            history
                .operations()
                .iter()
                .filter_map(|operation| {
                    let events = operation
                        .occurrences()
                        .iter()
                        .filter(|occurrence| poll_matches(occurrence.poll_id(), selected_poll.as_ref()))
                        .count();
                    (events != 0).then_some(OperationRow {
                        operation: operation.operation(),
                        events: u64::try_from(events).unwrap_or(u64::MAX),
                    })
                })
                .collect()
        },
        |left, right| {
            let ordering = match view.events.operation_sort {
                TaskEventOperationSort::Operation => operation_label(left.operation).cmp(operation_label(right.operation)),
                TaskEventOperationSort::Events => left.events.cmp(&right.events),
            };
            directed(ordering, view.events.operation_descending)
                .then_with(|| operation_label(left.operation).cmp(operation_label(right.operation)))
        },
        view.events.operation_selected,
    );
    let selected_operation = operation_page.selected(view.events.operation_selected).map(|row| row.operation);
    draw_operations(frame, mouse, operations_area, &operation_page, view);
    let Some(operation) = selected_operation else {
        grid::draw_message(frame, occurrences_area, " Task occurrences ".into(), "Select an operation.", false);
        grid::draw_message(frame, stack_area, " Event stack ".into(), "Select a retained occurrence.", false);
        return;
    };
    let operation = history
        .operations()
        .iter()
        .find(|candidate| candidate.operation() == operation)
        .expect("the selected operation row came from the task history");
    let origin = selected_poll
        .as_ref()
        .and_then(|poll| {
            task.metrics
                .poll_executions
                .iter()
                .find(|execution| {
                    execution.identity
                        == Some(PollIdentity {
                            thread_id: poll.thread_id().get(),
                            finish_sequence: poll.finish_sequence().get(),
                        })
                })
                .map(|execution| execution.interval.start)
        })
        .or_else(|| {
            history
                .operations()
                .iter()
                .flat_map(|operation| operation.occurrences())
                .filter_map(|occurrence| events.get(occurrence.event_id()))
                .map(|event| event.timestamp().ticks())
                .min()
        })
        .unwrap_or(0);
    let occurrence_page = queries.occurrences.load(
        Source::values([
            task.runtime_id,
            task.task_id,
            operation.operation() as u64,
            selected_poll.as_ref().map_or(u64::MAX, |poll| poll.finish_sequence().get()),
        ]),
        occurrence_sort_index(view.events.occurrence_sort),
        view.events.occurrence_descending,
        || {
            operation
                .occurrences()
                .iter()
                .filter(|occurrence| poll_matches(occurrence.poll_id(), selected_poll.as_ref()))
                .filter_map(|occurrence| {
                    let event = events.get(occurrence.event_id())?;
                    Some(OccurrenceRow {
                        event_id: occurrence.event_id().clone(),
                        history_id: occurrence.history_id().clone(),
                        object_id: match occurrence.identity() {
                            ObjectIdentity::Allocation(id) => id.get(),
                            ObjectIdentity::Address(id) => id.get(),
                        },
                        timestamp: event.timestamp().ticks(),
                        thread_id: event.thread_id().get(),
                        sequence: event.sequence().get(),
                        origin,
                    })
                })
                .collect()
        },
        |left, right| {
            let ordering = match view.events.occurrence_sort {
                TaskOccurrenceSort::Time => left.timestamp.cmp(&right.timestamp),
                TaskOccurrenceSort::Thread => left.thread_id.cmp(&right.thread_id),
                TaskOccurrenceSort::Sequence => left.sequence.cmp(&right.sequence),
                TaskOccurrenceSort::Object => left.object_id.cmp(&right.object_id),
            };
            directed(ordering, view.events.occurrence_descending).then_with(|| {
                (left.timestamp, left.thread_id, left.sequence, left.event_id.get()).cmp(&(
                    right.timestamp,
                    right.thread_id,
                    right.sequence,
                    right.event_id.get(),
                ))
            })
        },
        view.events.event_selected,
    );
    let selected = occurrence_page.selected(view.events.event_selected).cloned();
    draw_occurrences(frame, mouse, occurrences_area, &occurrence_page, operation.operation(), view);
    if let Some(selected) = selected {
        if queries.event.as_ref().is_none_or(|(event, _)| event != &selected.event_id)
            && let Some(event) = presented_event(snapshot, &selected)
        {
            queries.event = Some((selected.event_id.clone(), event));
        }
    } else {
        queries.event = None;
    }
    super::ui::task_events_ui::draw_event_stack(
        frame,
        stack_area,
        queries.event.as_ref().map(|(_, event)| (event.identity_note(), event)),
        Some(origin),
        view.events,
    );
}

pub(super) fn handle_key(code: KeyCode, view: &mut super::app::TaskEventsViewState, snapshot: &CapturedSnapshot) -> bool {
    let queries = snapshot.ui.task_history.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (selected, total) = match view.focus {
        TaskEventsFocus::Operations => (&mut view.operation_selected, queries.operations.total()),
        TaskEventsFocus::Occurrences => (&mut view.event_selected, queries.occurrences.total()),
    };
    if grid::navigate(code, selected, total) {
        if view.focus == TaskEventsFocus::Operations {
            view.event_selected = 0;
        }
        view.stack_scroll = 0;
        view.stack_horizontal_scroll = 0;
        return true;
    }
    match code {
        KeyCode::Enter => view.focus = TaskEventsFocus::Occurrences,
        KeyCode::Backspace if view.focus == TaskEventsFocus::Occurrences => view.focus = TaskEventsFocus::Operations,
        KeyCode::Char('[' | ']') => {
            let forward = code == KeyCode::Char(']');
            match view.focus {
                TaskEventsFocus::Operations => {
                    view.operation_sort = super::app::cycle(
                        view.operation_sort,
                        &[TaskEventOperationSort::Operation, TaskEventOperationSort::Events],
                        forward,
                    );
                    view.operation_selected = 0;
                    view.event_selected = 0;
                }
                TaskEventsFocus::Occurrences => {
                    view.occurrence_sort = super::app::cycle(
                        view.occurrence_sort,
                        &[
                            super::app::TaskOccurrenceSort::Time,
                            super::app::TaskOccurrenceSort::Thread,
                            super::app::TaskOccurrenceSort::Sequence,
                            super::app::TaskOccurrenceSort::Object,
                        ],
                        forward,
                    );
                    view.event_selected = 0;
                }
            }
            view.stack_scroll = 0;
            view.stack_horizontal_scroll = 0;
        }
        KeyCode::Char('r') => {
            match view.focus {
                TaskEventsFocus::Operations => view.operation_descending = !view.operation_descending,
                TaskEventsFocus::Occurrences => view.occurrence_descending = !view.occurrence_descending,
            }
            view.operation_selected = 0;
            view.event_selected = 0;
            view.stack_scroll = 0;
            view.stack_horizontal_scroll = 0;
        }
        KeyCode::Left => view.stack_horizontal_scroll = view.stack_horizontal_scroll.saturating_sub(8),
        KeyCode::Right => view.stack_horizontal_scroll = view.stack_horizontal_scroll.saturating_add(8),
        KeyCode::Char('f') => {
            view.stack_filter = view.stack_filter.toggle();
            view.stack_scroll = 0;
            view.stack_horizontal_scroll = 0;
        }
        _ => return false,
    }
    true
}

fn selected_poll(task: &RuntimeTaskSummary, view: RuntimeViewState) -> Option<PollId> {
    let index = view.selected_poll(task.runtime_id, task.task_id)?;
    let execution = task.metrics.poll_executions.get(index)?;
    let identity = execution.identity?;
    Some(PollId::new(
        seismograph::recorder::thread::ThreadId::new(identity.thread_id),
        seismograph::recorder::event::EventSequence::new(0),
        seismograph::recorder::event::EventSequence::new(identity.finish_sequence),
    ))
}

fn poll_matches(actual: Option<&PollId>, selected: Option<&PollId>) -> bool {
    selected.is_none_or(|selected| {
        actual.is_some_and(|actual| actual.thread_id() == selected.thread_id() && actual.finish_sequence() == selected.finish_sequence())
    })
}

fn draw_operations(frame: &mut ratatui::Frame<'_>, mouse: &MouseRows, area: Rect, page: &Page<'_, OperationRow>, view: RuntimeViewState) {
    let columns = [
        Column {
            heading: "Operation",
            width: 25,
            alignment: Alignment::Left,
            sortable: true,
            format: |row: &OperationRow| operation_label(row.operation).into(),
            target: ListTarget::TaskOperationHeader(TaskEventOperationSort::Operation),
        },
        Column {
            heading: "Events",
            width: 9,
            alignment: Alignment::Right,
            sortable: true,
            format: |row: &OperationRow| format_count(row.events),
            target: ListTarget::TaskOperationHeader(TaskEventOperationSort::Events),
        },
    ];
    grid::draw(
        frame,
        mouse,
        area,
        page,
        Presentation {
            title: " Operations ".into(),
            context: String::new(),
            detail: None,
            empty: "No attributable retained operations. Poll evidence may be missing or sampled.",
            columns: &columns,
            sort: usize::from(view.events.operation_sort == TaskEventOperationSort::Events),
            descending: view.events.operation_descending,
            selected: view.events.operation_selected,
            focused: view.detail_mode == RuntimeDetailMode::Events && view.events.focus == TaskEventsFocus::Operations,
            target: ListTarget::TaskOperations,
            style: |row, _| {
                if row.operation.is_contention() {
                    Style::default().fg(Color::Yellow)
                } else {
                    Style::default()
                }
            },
        },
    );
}

fn draw_occurrences(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    page: &Page<'_, OccurrenceRow>,
    operation: Operation,
    view: RuntimeViewState,
) {
    let columns = [
        Column {
            heading: "Offset",
            width: 12,
            alignment: Alignment::Right,
            sortable: true,
            format: |row: &OccurrenceRow| format_runtime_duration(row.timestamp.saturating_sub(row.origin)),
            target: ListTarget::TaskOccurrenceHeader(TaskOccurrenceSort::Time),
        },
        Column {
            heading: "Thread",
            width: 8,
            alignment: Alignment::Right,
            sortable: true,
            format: |row: &OccurrenceRow| row.thread_id.to_string(),
            target: ListTarget::TaskOccurrenceHeader(TaskOccurrenceSort::Thread),
        },
        Column {
            heading: "Sequence",
            width: 8,
            alignment: Alignment::Right,
            sortable: true,
            format: |row: &OccurrenceRow| row.sequence.to_string(),
            target: ListTarget::TaskOccurrenceHeader(TaskOccurrenceSort::Sequence),
        },
        Column {
            heading: "Object",
            width: 18,
            alignment: Alignment::Right,
            sortable: true,
            format: |row: &OccurrenceRow| format!("0x{:x}", row.object_id),
            target: ListTarget::TaskOccurrenceHeader(TaskOccurrenceSort::Object),
        },
    ];
    grid::draw(
        frame,
        mouse,
        area,
        page,
        Presentation {
            title: format!(" Task occurrences | {} ", operation_label(operation)),
            context: String::new(),
            detail: None,
            empty: "No retained occurrences.",
            columns: &columns,
            sort: match view.events.occurrence_sort {
                TaskOccurrenceSort::Time => 0,
                TaskOccurrenceSort::Thread => 1,
                TaskOccurrenceSort::Sequence => 2,
                TaskOccurrenceSort::Object => 3,
            },
            descending: view.events.occurrence_descending,
            selected: view.events.event_selected,
            focused: view.detail_mode == RuntimeDetailMode::Events && view.events.focus == TaskEventsFocus::Occurrences,
            target: ListTarget::TaskOccurrences,
            style: |_, _| Style::default(),
        },
    );
}

fn presented_event(snapshot: &CapturedSnapshot, selected: &OccurrenceRow) -> Option<TaskEvent> {
    let model = snapshot.model().task_history();
    let history = model.history(&selected.history_id)?;
    let history_event = history.events().iter().find(|event| event.event_id() == &selected.event_id)?;
    let events = snapshot.model().capture().events();
    let event = events.get(&selected.event_id)?;
    let complete = event.stack().unwrap_or_default();
    let boundary = boundary_stack(events, history_event.boundaries());
    let application = relative_stack(complete, boundary);
    Some(TaskEvent {
        thread_id: event.thread_id().get(),
        sequence: event.sequence().get(),
        timestamp: event.timestamp().ticks(),
        kind: event.kind(),
        detail: detail(&event),
        relative_stack_known: application.len() != complete.len(),
        identity_note: identity_note(history.family()),
        application_frames: format_frames(snapshot.model().capture(), application),
        complete_frames: format_frames(snapshot.model().capture(), complete),
    })
}

fn boundary_stack<'a>(events: &'a EventCollection, boundaries: (Option<&EventId>, Option<&EventId>)) -> &'a [Address] {
    match boundaries {
        (Some(start), Some(finish)) => {
            let start = events.get(start).and_then(|event| event.stack()).unwrap_or_default();
            let finish = events.get(finish).and_then(|event| event.stack()).unwrap_or_default();
            common_suffix(start, finish)
        }
        (Some(event), None) | (None, Some(event)) => events.get(event).and_then(|event| event.stack()).unwrap_or_default(),
        (None, None) => &[],
    }
}

fn relative_stack<'a>(raw: &'a [Address], boundary: &[Address]) -> &'a [Address] {
    let common = common_suffix(raw, boundary).len();
    if common >= 2 && common < raw.len() {
        &raw[..raw.len() - common]
    } else {
        raw
    }
}

fn common_suffix<'a>(left: &'a [Address], right: &[Address]) -> &'a [Address] {
    let common = left
        .iter()
        .rev()
        .zip(right.iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    &left[left.len() - common..]
}

fn format_frames(capture: &seismograph_model::Capture, frames: &[Address]) -> Vec<String> {
    frames
        .iter()
        .map(|address| {
            capture.symbols().iter().find(|symbol| symbol.address == *address).map_or_else(
                || format!("0x{:x}", address.get()),
                |symbol| {
                    let name = symbol.name.as_deref().unwrap_or("<unknown>");
                    match (&symbol.filename, symbol.line, symbol.column) {
                        (Some(file), Some(line), Some(column)) => format!("{name} ({file}:{line}:{column})"),
                        (Some(file), Some(line), None) => format!("{name} ({file}:{line})"),
                        _ => name.to_owned(),
                    }
                },
            )
        })
        .collect()
}

fn detail(event: &EventRef<'_>) -> String {
    match event.payload() {
        EventPayload::Reallocation(resize) => format!(
            "resize 0x{:x} / {} B -> 0x{:x} / {} B align={} heap={} ({})",
            resize.old_address.get(),
            resize.old_size,
            resize.new_address.get(),
            resize.new_size,
            resize.alignment,
            resize.heap_id.get(),
            if resize.old_address == resize.new_address {
                "in place"
            } else {
                "moved"
            },
        ),
        EventPayload::Allocation(allocation) => format!(
            "requested={} B align={} address=0x{:x} heap={} allocator-thread={}{}",
            allocation.size,
            allocation.alignment,
            allocation.address.get(),
            allocation.heap_id.get(),
            allocation.event_thread_id.get(),
            if allocation.freed_after_heap_release {
                " after heap release"
            } else {
                ""
            },
        ),
        EventPayload::Numeric(value) => format!("{:?}; value={}", event.kind(), value.value),
        _ => format!("{:?}; address observation (lifetime not recorded)", event.kind()),
    }
}

fn directed(ordering: std::cmp::Ordering, descending: bool) -> std::cmp::Ordering {
    if descending { ordering.reverse() } else { ordering }
}

fn operation_sort_index(sort: TaskEventOperationSort) -> usize {
    match sort {
        TaskEventOperationSort::Operation => 0,
        TaskEventOperationSort::Events => 1,
    }
}

fn occurrence_sort_index(sort: TaskOccurrenceSort) -> usize {
    match sort {
        TaskOccurrenceSort::Time => 0,
        TaskOccurrenceSort::Thread => 1,
        TaskOccurrenceSort::Sequence => 2,
        TaskOccurrenceSort::Object => 3,
    }
}
