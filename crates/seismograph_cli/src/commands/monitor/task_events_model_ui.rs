// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Chronological operations attributed to one selected task poll.

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::Paragraph;
use seismograph::recorder::event::{Address, EventClock, EventPayload};
use seismograph_model::operations::Operation;
use seismograph_model::runtime::TaskKey;
use seismograph_model::task_history::HistoryId;
use seismograph_model::{EventCollection, EventId, EventRef, ObjectIdentity};

use super::app::{RuntimeDetailMode, RuntimeViewState, TaskEventsViewState};
use super::data::CapturedSnapshot;
use super::formatting::{format_runtime_duration, identity_note, operation_label};
use super::grid::{self, Column, Page, Presentation};
use super::mouse::{ListTarget, MouseRows};
use super::runtime::RuntimeTaskSummary;
use super::runtime_timeline::{PollExecution, PollIdentity};
use super::task_events::TaskEvent;

#[derive(Default)]
pub(super) struct Queries {
    poll: Option<(TaskKey, PollIdentity)>,
    rows: Vec<OccurrenceRow>,
    event: Option<(EventId, TaskEvent)>,
    stack_scroll_limit: usize,
}

struct OccurrenceRow {
    event_id: EventId,
    history_id: HistoryId,
    operation: Operation,
    object: u64,
    elapsed_ns: Option<u64>,
}

fn poll_rows(model: &seismograph_model::Model, task: &TaskKey, poll: PollIdentity, start: u64) -> Vec<OccurrenceRow> {
    let Some(history) = model.task_history().task(task) else {
        return Vec::new();
    };
    let capture = model.capture();
    let mut occurrences = history
        .operations()
        .iter()
        .flat_map(|group| {
            group.occurrences().iter().filter_map(move |occurrence| {
                let id = occurrence.poll_id()?;
                if id.thread_id().get() != poll.thread_id || id.finish_sequence().get() != poll.finish_sequence {
                    return None;
                }
                let event = capture.events().get(occurrence.event_id())?;
                Some((event.timestamp().ticks(), event.sequence(), occurrence, group.operation()))
            })
        })
        .collect::<Vec<_>>();
    occurrences.sort_unstable_by_key(|(time, sequence, occurrence, _)| (*time, *sequence, occurrence.event_id()));
    let mut previous = start;
    occurrences
        .into_iter()
        .map(|(time, _, occurrence, operation)| {
            let elapsed_ns = time
                .checked_sub(previous)
                .filter(|_| capture.clock() == EventClock::ProcessMonotonic);
            previous = time;
            OccurrenceRow {
                event_id: occurrence.event_id().clone(),
                history_id: occurrence.history_id().clone(),
                operation,
                object: match occurrence.identity() {
                    ObjectIdentity::Allocation(id) => id.get(),
                    ObjectIdentity::Address(id) => id.get(),
                },
                elapsed_ns,
            }
        })
        .collect()
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    [notice, operations, stack]: [Rect; 3],
    snapshot: &CapturedSnapshot,
    task: &RuntimeTaskSummary,
    view: RuntimeViewState,
) {
    let selected = view.selected_poll(task.runtime_id, task.task_id);
    let Some((
        index,
        PollExecution {
            interval,
            identity: Some(poll),
            ..
        },
    )) = selected.and_then(|index| task.metrics.poll_executions.get(index).copied().map(|execution| (index, execution)))
    else {
        let message = if task.metrics.poll_executions.is_empty() {
            "No completed poll to inspect."
        } else {
            "Select a poll to see its operations."
        };
        grid::draw_message(frame, operations.union(stack), " Poll operations ".into(), message, false);
        return;
    };
    let key = TaskKey::new(
        seismograph::recorder::runtime::RuntimeId::from_raw(task.runtime_id).expect("task detail comes from a model runtime ID"),
        seismograph::recorder::runtime::TaskId::from_raw(task.task_id).expect("task detail comes from a model task ID"),
    );
    let mut queries = snapshot.ui.task_history.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if queries
        .poll
        .as_ref()
        .is_none_or(|(last_task, last_poll)| last_task != &key || *last_poll != poll)
    {
        queries.rows = poll_rows(snapshot.model(), &key, poll, interval.start);
        queries.poll = Some((key, poll));
        queries.event = None;
    }
    let attribution = snapshot.model().task_history().summary();
    let controls = if view.detail_mode == RuntimeDetailMode::Events {
        "Shift+Up/Down: scroll stack"
    } else {
        "e: focus operations"
    };
    frame.render_widget(
        Paragraph::new(format!(
            "Task #{} | poll {} | capture: {} unassigned, {} ambiguous | {controls} | F1: details",
            task.task_id,
            index + 1,
            attribution.unassigned(),
            attribution.ambiguous()
        )),
        notice,
    );
    let page = Page::from_rows(&queries.rows, view.events.event_selected);
    draw_operations(frame, mouse, operations, &page, view);
    let event = page.selected(view.events.event_selected);
    if let Some(row) = event
        && queries.event.as_ref().is_none_or(|(id, _)| id != &row.event_id)
    {
        queries.event = presented_event(snapshot, row).map(|event| (row.event_id.clone(), event));
    }
    queries.stack_scroll_limit =
        super::ui::task_events_ui::draw_event_stack(frame, stack, queries.event.as_ref().map(|(_, event)| event), view.events);
}

fn draw_operations(frame: &mut ratatui::Frame<'_>, mouse: &MouseRows, area: Rect, page: &Page<'_, OccurrenceRow>, view: RuntimeViewState) {
    let columns = [
        Column {
            heading: "Operation",
            width: 25,
            alignment: Alignment::Left,
            sortable: false,
            format: |row: &OccurrenceRow| operation_label(row.operation).into(),
            target: ListTarget::TaskOperations,
        },
        Column {
            heading: "Since previous",
            width: 15,
            alignment: Alignment::Right,
            sortable: false,
            format: |row: &OccurrenceRow| row.elapsed_ns.map_or_else(|| "-".into(), format_runtime_duration),
            target: ListTarget::TaskOperations,
        },
        Column {
            heading: "Object",
            width: 18,
            alignment: Alignment::Right,
            sortable: false,
            format: |row: &OccurrenceRow| format!("0x{:x}", row.object),
            target: ListTarget::TaskOperations,
        },
    ];
    grid::draw(
        frame,
        mouse,
        area,
        page,
        Presentation {
            title: " Poll operations ".into(),
            context: String::new(),
            detail: None,
            empty: "No retained operations attributed to this poll.",
            columns: &columns,
            sort: 0,
            descending: false,
            selected: view.events.event_selected,
            focused: view.detail_mode == RuntimeDetailMode::Events,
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

pub(super) fn handle_key(code: KeyCode, modifiers: KeyModifiers, view: &mut TaskEventsViewState, snapshot: &CapturedSnapshot) -> bool {
    let queries = snapshot.ui.task_history.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if modifiers == KeyModifiers::SHIFT && matches!(code, KeyCode::Up | KeyCode::Down) {
        let scroll = view.stack_scroll.min(queries.stack_scroll_limit);
        view.stack_scroll = if code == KeyCode::Up {
            scroll.saturating_sub(1)
        } else {
            scroll.saturating_add(1).min(queries.stack_scroll_limit)
        };
        return true;
    }
    if grid::navigate(code, &mut view.event_selected, queries.rows.len()) {
        view.stack_scroll = 0;
        view.stack_horizontal_scroll = 0;
        return true;
    }
    match code {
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
            "requested={} B align={} address=0x{:x} heap={}{}",
            allocation.size,
            allocation.alignment,
            allocation.address.get(),
            allocation.heap_id.get(),
            if allocation.freed_after_heap_release {
                " after heap release"
            } else {
                ""
            },
        ),
        EventPayload::Numeric(value) => format!("value={}", value.value),
        _ => "address observation (lifetime not recorded)".into(),
    }
}
