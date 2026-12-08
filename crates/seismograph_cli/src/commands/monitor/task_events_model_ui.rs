// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Chronological operations attributed to one selected task poll.

use std::sync::OnceLock;

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::Paragraph;
use seismograph::recorder::event::{Address, EventClock, EventPayload};
use seismograph_model::filter::{Filter, Match, RuntimeStackMode, StackProvenance};
use seismograph_model::operations::Operation;
use seismograph_model::runtime::TaskKey;
use seismograph_model::task_history::HistoryId;
use seismograph_model::{CallSite, EventCollection, EventId, EventRef, ObjectIdentity};

use super::app::{RuntimeDetailMode, RuntimeViewState, TaskEventsViewState};
use super::data::CapturedSnapshot;
use super::formatting::{format_location, format_location_tail, format_runtime_duration, identity_note, operation_label};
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
    call_site: CallSite,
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
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Task operation occurrences are created only while a task poll is active, so every occurrence in this task history has a poll identity.")]
                let id = occurrence.poll_id()?;
                if id.thread_id().get() != poll.thread_id || id.finish_sequence().get() != poll.finish_sequence {
                    return None;
                }
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Every occurrence event identity is copied from this immutable capture's event collection.")]
                let event = capture.events().get(occurrence.event_id())?;
                Some((
                    event.timestamp().ticks(),
                    event.sequence(),
                    event.call_site().clone(),
                    occurrence,
                    group.operation(),
                ))
            })
        })
        .collect::<Vec<_>>();
    occurrences.sort_unstable_by_key(|(time, sequence, _, occurrence, _)| (*time, *sequence, occurrence.event_id()));
    let mut previous = start;
    occurrences
        .into_iter()
        .map(|(time, _, call_site, occurrence, operation)| {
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
                call_site,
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
    let refresh = queries.poll.as_ref().is_none_or(|(last_task, last_poll)| {
        // #[gamma::skip(relational.ne_to_eq, tag = "equivalent", reason = "A poll identity is the globally unique thread and finish-event sequence, so the same poll identity cannot belong to a different task; refreshing the same immutable rows is observably identical.")]
        let task_changed = last_task != &key;
        // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "A different poll identity already identifies the owning task, so the task comparison cannot independently require a refresh.")]
        task_changed || *last_poll != poll
    });
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Refreshing the same selected poll only recomputes the same rows and selected event from the immutable snapshot.")]
    if refresh {
        queries.rows = poll_rows(snapshot.model(), &key, poll, interval.start);
        // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "equivalent", reason = "This field is only a cache key; leaving it absent recomputes the same immutable poll rows on the next draw.")]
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
            width: 14,
            alignment: Alignment::Right,
            sortable: false,
            format: |row: &OccurrenceRow| format!("0x{:x}", row.object),
            target: ListTarget::TaskOperations,
        },
        Column {
            heading: "Location",
            // #[gamma::skip(literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, tag = "non-contractual", reason = "Minimum column width floor when the poll-operations panel is narrower than the preceding fixed columns; Ratatui clamps column constraints to the panel inner width.")]
            width: area.width.saturating_sub(58).max(12),
            alignment: Alignment::Left,
            // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "Every poll-operation column is deliberately nonsortable and sort is fixed at column 0, so column 3 never displays a sort indicator.")]
            sortable: false,
            format: |row: &OccurrenceRow| format_location(row.call_site.location()),
            target: ListTarget::TaskOperations,
        },
    ];
    grid::draw_formatted(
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
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Every poll-operation column is deliberately nonsortable, so the selected sort-column index is never observed.")]
            sort: 0,
            // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "Every poll-operation column is deliberately nonsortable, so sort direction is never rendered or applied.")]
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
        |row, index, width| {
            if index == 3 {
                format_location_tail(&format_location(row.call_site.location()), usize::from(width))
            } else {
                (columns[index].format)(row)
            }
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
    // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Occurrence rows retain the canonical history identity supplied by this immutable task-history model.")]
    let history = model.history(&selected.history_id)?;
    // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Occurrence rows retain an event identity from the same canonical history event that supplied the row.")]
    let history_event = history.events().iter().find(|event| event.event_id() == &selected.event_id)?;
    let events = snapshot.model().capture().events();
    // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Occurrence rows retain an event identity copied from this immutable capture's event collection.")]
    let event = events.get(&selected.event_id)?;
    let complete = event.stack().unwrap_or_default();
    let boundary = boundary_stack(events, history_event.boundaries());
    let application = relative_stack(snapshot.model().capture(), complete, boundary);
    Some(TaskEvent {
        kind: event.kind(),
        detail: detail(&event),
        location: event.call_site().location().map(ToString::to_string),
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

fn relative_stack<'a>(capture: &seismograph_model::Capture, raw: &'a [Address], boundary: &[Address]) -> &'a [Address] {
    let common = common_suffix(raw, boundary).len();
    let root = (common >= 2 && common < raw.len())
        .then_some(raw.len() - common)
        .or_else(|| instrumentation_root(capture, raw));
    root.map_or(raw, |root| &raw[..root])
}

fn instrumentation_root(capture: &seismograph_model::Capture, raw: &[Address]) -> Option<usize> {
    static ROOTS: OnceLock<Filter> = OnceLock::new();
    let roots = ROOTS.get_or_init(|| {
        Filter::parse(
            "function:oxidizer_rt::seismograph::TaskTelemetryFuture::poll \
             module:oxidizer_rt::seismograph::TaskTelemetryFuture::poll \
             function:oxidizer_rt::tasks::remote_task_future::RemoteTaskFuture::poll \
             module:oxidizer_rt::tasks::remote_task_future::RemoteTaskFuture::poll",
            "",
            // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "show_unknown affects Filter::accepts only; this private filter compares Filter::classify directly, so the value is unobserved.")]
            false,
            RuntimeStackMode::Event,
        )
        .expect("hard-coded runtime wrapper roots are valid filter paths")
    });
    raw.iter().enumerate().skip(1).find_map(|(index, address)| {
        let symbol = capture.symbols().iter().find(|symbol| symbol.address == *address)?;
        let provenance = StackProvenance::from_symbols([symbol.name.as_deref()]);
        (roots.classify(&provenance) == Match::Included).then_some(index)
    })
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

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::{Constraint, Layout};
    use seismograph::recorder::event::{Event, EventKind, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};
    use seismograph::snapshot::{DecodedSnapshot, Symbol};
    use seismograph_protocol::io::MonitorIo;

    use super::super::app::{App, MonitorTab, Screen};
    use super::super::test_ui::buffer_text;
    use super::*;
    use crate::commands::monitor::runtime_timeline::{ExecutionMetrics, Interval};

    fn capture(stack: &[u64], symbols: &[(u64, &str)]) -> Box<CapturedSnapshot> {
        super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = vec![
                    Event::new(
                        ThreadId::new(1),
                        EventSequence::new(1),
                        EventKind::MutexAccess,
                        EventPayload::Object(ObjectId::new(1)),
                    )
                    .timestamp(EventTimestamp::from_ticks(1))
                    .call_stack(stack.iter().copied().map(Address::new).collect()),
                ];
                value
            };
            value.symbols = symbols
                .iter()
                .map(|(address, name)| {
                    let mut value = Symbol::new(Address::new(*address));
                    value.name = Some((*name).into());
                    value
                })
                .collect();
            value
        })
        .unwrap()
    }

    #[test]
    fn instrumented_future_wrappers_supply_a_relative_root_without_boundary_stacks() {
        let raw = [Address::new(1), Address::new(2), Address::new(3), Address::new(4)];
        for wrapper in [
            "<oxidizer_rt::seismograph::TaskTelemetryFuture<app::Task> as core::future::future::Future>::poll::{{closure}}",
            "<oxidizer_rt::tasks::remote_task_future::RemoteTaskFuture<app::Task, ()> as core::future::Future>::poll",
        ] {
            let snapshot = capture(
                &[1, 2, 3, 4],
                &[
                    (1, "app::inner_future"),
                    (2, "app::outer_future"),
                    (3, wrapper),
                    (4, "oxidizer_executor::ExecutorCore::poll"),
                ],
            );
            assert_eq!(relative_stack(snapshot.model().capture(), &raw, &[]), &raw[..2]);
        }
    }

    #[test]
    fn wrapper_names_inside_user_generic_arguments_do_not_supply_a_root() {
        let raw = [Address::new(1), Address::new(2)];
        let snapshot = capture(
            &[1, 2],
            &[
                (1, "app::work"),
                (2, "app::consume<oxidizer_rt::seismograph::TaskTelemetryFuture<app::Task>>::poll"),
            ],
        );
        assert_eq!(relative_stack(snapshot.model().capture(), &raw, &[]), raw);
    }

    fn task_decoded(clock: EventClock) -> DecodedSnapshot {
        let boundary = |kind, sequence, ticks| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                EventPayload::Runtime(
                    RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                        .subject_id(1)
                        .value_0(match kind {
                            EventKind::WorkerStarted => 1,
                            EventKind::TaskPollFinished => 60,
                            _ => 0,
                        }),
                ),
            )
            .timestamp(EventTimestamp::from_ticks(ticks))
        };
        let operation = |kind, sequence, ticks, object, stack: Vec<u64>| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                EventPayload::Object(ObjectId::new(object)),
            )
            .timestamp(EventTimestamp::from_ticks(ticks))
            .call_stack(stack.into_iter().map(Address::new).collect())
        };
        {
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.clock = clock;
                value.recording = Policies::new().runtime_tasks(Policy::enabled());
                value.events = vec![
                    boundary(EventKind::WorkerStarted, 1, 0),
                    boundary(EventKind::TaskPollStarted, 2, 100),
                    operation(EventKind::MutexAccess, 3, 107, 0x11, vec![0x1000, 0x2000]),
                    operation(EventKind::MutexRelease, 4, 125, 0x11, vec![0x3000]),
                    operation(EventKind::ArcClone, 5, 125, 0x22, vec![0x4000]),
                    boundary(EventKind::TaskPollFinished, 6, 160),
                ];
                value
            };
            value.symbols = vec![
                {
                    let mut value = Symbol::new(Address::new(0x1000));
                    value.name = Some("app::lock".into());
                    value.filename = Some("src/task.rs".into());
                    value.line = Some(10);
                    value.column = Some(2);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x2000));
                    value.name = Some("runtime::poll".into());
                    value
                },
            ];
            value
        }
    }

    fn task_summary(polls: &[(u64, u64, PollIdentity)]) -> RuntimeTaskSummary {
        RuntimeTaskSummary {
            task_id: 1,
            runtime_id: 1,
            metrics: ExecutionMetrics {
                poll_executions: polls
                    .iter()
                    .map(|(start, end, identity)| PollExecution {
                        interval: Interval { start: *start, end: *end },
                        poll_delay: None,
                        identity: Some(*identity),
                    })
                    .collect(),
                ..ExecutionMetrics::default()
            },
            ..RuntimeTaskSummary::default()
        }
    }

    fn draw_task(
        terminal: &mut Terminal<TestBackend>,
        mouse: &MouseRows,
        snapshot: &CapturedSnapshot,
        task: &RuntimeTaskSummary,
        view: RuntimeViewState,
    ) {
        terminal
            .draw(|frame| {
                mouse.begin(frame.area());
                let areas = Layout::vertical([Constraint::Length(1), Constraint::Length(6), Constraint::Min(0)]).areas(frame.area());
                draw(frame, mouse, areas, snapshot, task, view);
            })
            .unwrap();
    }

    fn task_snapshot() -> Box<CapturedSnapshot> {
        super::super::snapshot::prepare(task_decoded(EventClock::ProcessMonotonic)).unwrap()
    }

    fn task_key() -> TaskKey {
        TaskKey::new(
            RuntimeId::from_raw(1).unwrap(),
            seismograph::recorder::runtime::TaskId::from_raw(1).unwrap(),
        )
    }

    fn poll_identity(snapshot: &CapturedSnapshot, key: &TaskKey) -> PollIdentity {
        let id = snapshot
            .model()
            .task_history()
            .task(key)
            .unwrap()
            .operations()
            .iter()
            .flat_map(seismograph_model::task_history::TaskOperation::occurrences)
            .find_map(seismograph_model::task_history::Occurrence::poll_id)
            .unwrap();
        PollIdentity {
            thread_id: id.thread_id().get(),
            finish_sequence: id.finish_sequence().get(),
        }
    }

    fn multi_poll_snapshot() -> Box<CapturedSnapshot> {
        let boundary = |kind, sequence, ticks, stack: &[u64]| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                EventPayload::Runtime(
                    RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                        .subject_id(1)
                        .value_0(match kind {
                            EventKind::WorkerStarted => 1,
                            EventKind::TaskPollFinished => 40,
                            _ => 0,
                        }),
                ),
            )
            .timestamp(EventTimestamp::from_ticks(ticks))
            .call_stack(stack.iter().copied().map(Address::new).collect())
        };
        let operation = |kind, sequence, ticks, stack: &[u64]| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                EventPayload::Object(ObjectId::new(0x11)),
            )
            .timestamp(EventTimestamp::from_ticks(ticks))
            .call_stack(stack.iter().copied().map(Address::new).collect())
        };
        super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.clock = EventClock::ProcessMonotonic;
                value.recording = Policies::new().runtime_tasks(Policy::enabled());
                value.events = vec![
                    boundary(EventKind::WorkerStarted, 1, 0, &[]),
                    boundary(EventKind::TaskPollStarted, 2, 100, &[0x2000, 0x3000]),
                    operation(EventKind::MutexAccess, 3, 110, &[0x1000, 0x2000, 0x3000]),
                    operation(EventKind::MutexRelease, 4, 120, &[0x1000, 0x2000, 0x3000]),
                    boundary(EventKind::TaskPollFinished, 5, 140, &[0x2000, 0x3000]),
                    boundary(EventKind::TaskPollStarted, 6, 200, &[0x6000, 0x7000]),
                    operation(EventKind::MutexAccess, 7, 210, &[0x5000, 0x6000, 0x7000]),
                    operation(EventKind::MutexRelease, 8, 220, &[0x5000, 0x6000, 0x7000]),
                    boundary(EventKind::TaskPollFinished, 9, 240, &[0x6000, 0x7000]),
                    boundary(EventKind::TaskPollStarted, 10, 300, &[0x8000]),
                    boundary(EventKind::TaskPollFinished, 11, 340, &[0x8000]),
                ];
                value
            };
            value.symbols = [
                (0x1000, "app::first"),
                (0x2000, "runtime::first"),
                (0x3000, "executor::first"),
                (0x5000, "app::second"),
                (0x6000, "runtime::second"),
                (0x7000, "executor::second"),
            ]
            .into_iter()
            .map(|(address, name)| {
                let mut value = Symbol::new(Address::new(address));
                value.name = Some(name.into());
                value
            })
            .collect();
            value
        })
        .unwrap()
    }

    #[test]
    fn poll_rows_are_chronological_and_measure_from_poll_start_then_previous_operation() {
        let snapshot = task_snapshot();
        let key = task_key();
        let rows = poll_rows(snapshot.model(), &key, poll_identity(&snapshot, &key), 100);
        assert_eq!(
            rows.iter()
                .map(|row| (row.operation, row.object, row.elapsed_ns))
                .collect::<Vec<_>>(),
            [
                (Operation::MutexAccess, 0x11, Some(7)),
                (Operation::MutexRelease, 0x11, Some(18)),
                (Operation::ArcClone, 0x22, Some(0)),
            ]
        );

        let event = presented_event(&snapshot, &rows[0]).unwrap();
        assert_eq!(event.kind, EventKind::MutexAccess);
        assert_eq!(event.application_frames, ["app::lock (src/task.rs:10:2)", "runtime::poll"]);
        assert_eq!(event.complete_frames, event.application_frames);
    }

    #[test]
    fn poll_selection_and_stack_navigation_render_the_current_operation() {
        let snapshot = task_snapshot();
        let empty = RuntimeTaskSummary {
            task_id: 1,
            runtime_id: 1,
            ..RuntimeTaskSummary::default()
        };
        let (io, _) = MonitorIo::new_mocked();
        let mut app = App::with_io(io);
        app.screen = Screen::Offline {
            path: "capture.seismograph".into(),
            tab: MonitorTab::RuntimeTask,
            snapshot: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        let render = |terminal: &mut Terminal<TestBackend>, app: &App, task: &RuntimeTaskSummary| {
            draw_task(terminal, &app.panels.rows, &snapshot, task, app.runtime_view);
        };
        render(&mut terminal, &app, &empty);
        insta::assert_snapshot!("poll_panels_without_completed_poll", buffer_text(&terminal));
        assert_eq!(terminal.backend().buffer()[(0, 1)].style().fg, Some(Color::DarkGray));

        let task = task_summary(&[(100, 160, poll_identity(&snapshot, &task_key()))]);
        render(&mut terminal, &app, &task);
        insta::assert_snapshot!("poll_panels_without_selection", buffer_text(&terminal));

        app.activate_mouse_row(ListTarget::RuntimeTaskPolls(1, 1), 0);
        render(&mut terminal, &app, &task);
        insta::assert_snapshot!("poll_panels_selected_poll", buffer_text(&terminal));

        let area = Rect::new(0, 0, 100, 12);
        let (target, index) = app.panels.rows.at(area, 2, 3).unwrap();
        assert_eq!((target, index), (ListTarget::TaskOperations, 0));
        app.activate_mouse_row(target, index);
        render(&mut terminal, &app, &task);
        insta::assert_snapshot!("poll_panels_operations_focused", buffer_text(&terminal));
        assert_eq!(terminal.backend().buffer()[(0, 1)].style().fg, Some(Color::Cyan));
        assert_eq!(snapshot.ui.task_history.lock().unwrap().stack_scroll_limit, 3);

        let press = |app: &mut App, key, modifiers| handle_key(key, modifiers, &mut app.runtime_view.events, &snapshot);
        assert!(press(&mut app, KeyCode::Down, KeyModifiers::SHIFT));
        render(&mut terminal, &app, &task);
        insta::assert_snapshot!("poll_stack_scrolled_one_line", buffer_text(&terminal));
        assert!(press(&mut app, KeyCode::Down, KeyModifiers::SHIFT));
        assert!(press(&mut app, KeyCode::Up, KeyModifiers::SHIFT));

        // The renderer clamps distinct stored offsets to the same visible column, so keep the state assertions.
        assert!(press(&mut app, KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.runtime_view.events.stack_horizontal_scroll, 8);
        assert!(press(&mut app, KeyCode::Right, KeyModifiers::NONE));
        assert!(press(&mut app, KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.runtime_view.events.stack_horizontal_scroll, 8);
        assert!(press(&mut app, KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(app.runtime_view.events.stack_horizontal_scroll, 16);
        render(&mut terminal, &app, &task);
        insta::assert_snapshot!("poll_stack_scrolled_after_navigation", buffer_text(&terminal));

        assert!(press(&mut app, KeyCode::Down, KeyModifiers::NONE));
        render(&mut terminal, &app, &task);
        insta::assert_snapshot!("poll_stack_after_row_change", buffer_text(&terminal));

        assert!(press(&mut app, KeyCode::Down, KeyModifiers::SHIFT));
        assert!(press(&mut app, KeyCode::Right, KeyModifiers::NONE));
        render(&mut terminal, &app, &task);
        insta::assert_snapshot!("poll_stack_before_filter_toggle", buffer_text(&terminal));
        assert!(press(&mut app, KeyCode::Char('f'), KeyModifiers::NONE));
        render(&mut terminal, &app, &task);
        insta::assert_snapshot!("poll_stack_after_filter_toggle", buffer_text(&terminal));
        assert!(!press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE));
    }

    #[test]
    fn operation_table_renders_missing_time_contention_style_and_nonsortable_headers() {
        let snapshot = super::super::snapshot::prepare(task_decoded(EventClock::Unspecified)).unwrap();
        let key = task_key();
        let identity = poll_identity(&snapshot, &key);
        let mut rows = poll_rows(snapshot.model(), &key, identity, 100);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.elapsed_ns.is_none()));
        assert!(
            poll_rows(
                snapshot.model(),
                &key,
                PollIdentity {
                    thread_id: identity.thread_id + 1,
                    finish_sequence: identity.finish_sequence,
                },
                100,
            )
            .is_empty()
        );
        rows[0].operation = Operation::MutexContention;
        rows.remove(1);
        let page = Page::from_rows(&rows, 1);
        let mut view = RuntimeViewState::new();
        view.detail_mode = RuntimeDetailMode::Group;
        view.events.event_selected = 1;
        let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
        let mouse = MouseRows::default();
        let area = Rect::new(0, 0, 100, 8);
        mouse.begin(area);
        terminal
            .draw(|frame| {
                draw_operations(frame, &mouse, area, &page, view);
            })
            .unwrap();

        insta::assert_snapshot!("poll_operations_without_elapsed_time", buffer_text(&terminal));
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 2)].style().fg, Some(Color::Yellow));
        assert_eq!(buffer[(57, 3)].style().fg, Some(Color::Reset));
        assert_eq!(mouse.at(area, 27, 1), None);
        assert_eq!(mouse.at(area, 43, 1), None);
    }

    #[test]
    fn stack_helpers_preserve_suffix_boundaries_and_symbol_fallbacks() {
        let left = [Address::new(1), Address::new(2), Address::new(3)];
        let right = [Address::new(9), Address::new(2), Address::new(3)];
        assert_eq!(common_suffix(&left, &right), &left[1..]);
        assert!(common_suffix(&left, &[]).is_empty());
        let empty = capture(&[], &[]);
        assert_eq!(relative_stack(empty.model().capture(), &left, &[Address::new(3)]), left);
        assert_eq!(relative_stack(empty.model().capture(), &left, &left), left);

        let snapshot = capture(&[1, 2], &[(1, "app::one")]);
        assert_eq!(format_frames(snapshot.model().capture(), &left[..2]), ["app::one", "0x2"]);
        assert_eq!(relative_stack(snapshot.model().capture(), &left, &right), &left[..1]);
    }

    #[test]
    fn boundary_stacks_preserve_single_events_and_shared_suffixes() {
        let decoded = {
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = [(1, vec![1, 2, 3]), (2, vec![9, 2, 3]), (3, vec![7])]
                    .into_iter()
                    .map(|(sequence, stack)| {
                        Event::new(
                            ThreadId::new(1),
                            EventSequence::new(sequence),
                            EventKind::MutexAccess,
                            EventPayload::Object(ObjectId::new(sequence)),
                        )
                        .timestamp(EventTimestamp::from_ticks(sequence))
                        .call_stack(stack.into_iter().map(Address::new).collect())
                    })
                    .collect();
                value
            };
            value
        };
        let snapshot = super::super::snapshot::prepare(decoded).unwrap();
        let events = snapshot.model().capture().events();
        let ids = events.iter().map(|event| event.id()).collect::<Vec<_>>();
        assert_eq!(
            boundary_stack(events, (Some(&ids[0]), Some(&ids[1]))),
            [Address::new(2), Address::new(3)]
        );
        assert_eq!(boundary_stack(events, (Some(&ids[2]), None)), [Address::new(7)]);
        assert!(boundary_stack(events, (None, None)).is_empty());
    }

    #[test]
    fn instrumentation_roots_ignore_outermost_and_case_mismatched_names() {
        let wrapper = "oxidizer_rt::seismograph::TaskTelemetryFuture::poll";
        let raw = [Address::new(1), Address::new(2), Address::new(3)];
        let outermost = capture(&[1, 2, 3], &[(1, wrapper), (2, "app::work"), (3, "runtime::poll")]);
        assert_eq!(relative_stack(outermost.model().capture(), &raw, &[]), raw);

        let inner = capture(&[1, 2, 3], &[(1, "app::work"), (2, wrapper), (3, "runtime::poll")]);
        assert_eq!(relative_stack(inner.model().capture(), &raw, &[]), &raw[..1]);

        let wrong_case = capture(
            &[1, 2, 3],
            &[
                (1, "app::work"),
                (2, "OXIDIZER_RT::SEISMOGRAPH::TASKTELEMETRYFUTURE::POLL"),
                (3, "runtime::poll"),
            ],
        );
        assert_eq!(relative_stack(wrong_case.model().capture(), &raw, &[]), raw);
    }

    #[test]
    fn frame_formatting_preserves_unknown_names_and_line_only_locations() {
        let snapshot = super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.symbols = vec![Symbol::new(Address::new(1)), {
                let mut value = Symbol::new(Address::new(2));
                value.name = Some("app::line".into());
                value.filename = Some("src/line.rs".into());
                value.line = Some(19);
                value
            }];
            value
        })
        .unwrap();
        assert_eq!(
            format_frames(snapshot.model().capture(), &[Address::new(1), Address::new(2)]),
            ["<unknown>", "app::line (src/line.rs:19)"]
        );
    }

    #[test]
    fn poll_selection_uses_its_own_boundaries_and_clears_stale_stacks() {
        let snapshot = multi_poll_snapshot();
        let task = task_summary(&[
            (
                100,
                140,
                PollIdentity {
                    thread_id: 1,
                    finish_sequence: 5,
                },
            ),
            (
                200,
                240,
                PollIdentity {
                    thread_id: 1,
                    finish_sequence: 9,
                },
            ),
            (
                300,
                340,
                PollIdentity {
                    thread_id: 1,
                    finish_sequence: 11,
                },
            ),
        ]);
        let mut view = RuntimeViewState::new();
        view.detail_mode = RuntimeDetailMode::Events;
        view.selected_poll = Some((1, 1, 1));
        let mut terminal = Terminal::new(TestBackend::new(100, 14)).unwrap();
        let mouse = MouseRows::default();
        draw_task(&mut terminal, &mouse, &snapshot, &task, view);
        insta::assert_snapshot!("poll_interaction_selected_second", buffer_text(&terminal));

        view.selected_poll = Some((1, 1, 2));
        draw_task(&mut terminal, &mouse, &snapshot, &task, view);
        insta::assert_snapshot!("poll_interaction_selected_empty", buffer_text(&terminal));
        assert_eq!(terminal.backend().buffer()[(0, 1)].style().fg, Some(Color::Cyan));
    }

    #[test]
    fn event_details_cover_all_special_payloads() {
        use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};

        let allocation = Allocation::new(
            AllocationId::new(1),
            EventThreadId::new(1),
            HeapId::new(2),
            HeapKind::General,
            Address::new(0x1000),
        )
        .freed_after_heap_release(true)
        .size(64)
        .alignment(16);
        let events = [
            (EventKind::Allocation, EventPayload::Allocation(allocation)),
            (
                EventKind::Reallocation,
                EventPayload::Reallocation(
                    Reallocation::new(
                        allocation.allocation_id,
                        allocation.heap_id,
                        allocation.heap_kind,
                        allocation.address,
                        allocation.address,
                    )
                    .old_size(64)
                    .new_size(128)
                    .alignment(16),
                ),
            ),
            (
                EventKind::CacheHit,
                EventPayload::Numeric(NumericEvent::new(ObjectId::new(1)).value(42)),
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (kind, payload))| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(u64::try_from(index).unwrap() + 1),
                kind,
                payload,
            )
            .timestamp(EventTimestamp::from_ticks(1))
        })
        .collect();
        let snapshot = super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = events;
                value
            };
            value
        })
        .unwrap();
        let details = snapshot
            .model()
            .capture()
            .events()
            .iter()
            .map(|event| detail(&event))
            .collect::<Vec<_>>()
            .join("\n");
        insta::assert_snapshot!("poll_event_payload_details", details);
    }

    #[test]
    fn poll_operations_render_recorded_location_and_placeholder() {
        let runtime_event = |sequence, ticks, kind| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(1),
            )
            .timestamp(EventTimestamp::from_ticks(ticks))
        };
        let mut decoded = DecodedSnapshot::new();
        decoded.events = Events::new()
            .clock(EventClock::ProcessMonotonic)
            .recording(Policies::new().general_events(Policy::enabled()).runtime_tasks(Policy::enabled()))
            .events(vec![
                runtime_event(1, 100, EventKind::TaskPollStarted),
                Event::new(ThreadId::new(1), EventSequence::new(2), EventKind::MutexAccess, ObjectId::new(0x11))
                    .timestamp(EventTimestamp::from_ticks(110))
                    .location(seismograph::Location::new("src/worker.rs", 88, 13)),
                Event::new(
                    ThreadId::new(1),
                    EventSequence::new(3),
                    EventKind::MutexRelease,
                    ObjectId::new(0x11),
                )
                .timestamp(EventTimestamp::from_ticks(120)),
                runtime_event(4, 130, EventKind::TaskPollFinished),
            ]);
        let snapshot = super::super::snapshot::prepare(decoded).unwrap();
        let task = task_summary(&[(
            100,
            130,
            PollIdentity {
                thread_id: 1,
                finish_sequence: 4,
            },
        )]);
        let mut view = RuntimeViewState::new();
        view.detail_mode = RuntimeDetailMode::Events;
        view.selected_poll = Some((1, 1, 0));
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        let mouse = MouseRows::default();
        draw_task(&mut terminal, &mouse, &snapshot, &task, view);
        let first = buffer_text(&terminal);
        assert!(first.contains("src/worker.rs:88:13"));
        assert!(first.contains("Location: src/worker.rs:88:13"));
        assert!(first.contains("not captured"));

        view.events.event_selected = 1;
        draw_task(&mut terminal, &mouse, &snapshot, &task, view);
        let second = buffer_text(&terminal);
        assert!(second.contains("Location: not captured"));

        let long_path = "crates/my_service/src/handlers/checkout/lock_guard.rs";
        let mut long_decoded = DecodedSnapshot::new();
        long_decoded.events = Events::new()
            .clock(EventClock::ProcessMonotonic)
            .recording(Policies::new().general_events(Policy::enabled()).runtime_tasks(Policy::enabled()))
            .events(vec![
                runtime_event(1, 100, EventKind::TaskPollStarted),
                Event::new(ThreadId::new(1), EventSequence::new(2), EventKind::MutexAccess, ObjectId::new(0x11))
                    .timestamp(EventTimestamp::from_ticks(110))
                    .location(seismograph::Location::new(long_path, 77, 5)),
                runtime_event(3, 130, EventKind::TaskPollFinished),
            ]);
        let long_snapshot = super::super::snapshot::prepare(long_decoded).unwrap();
        let long_task = task_summary(&[(
            100,
            130,
            PollIdentity {
                thread_id: 1,
                finish_sequence: 3,
            },
        )]);
        view.events.event_selected = 0;
        let mut narrow = Terminal::new(TestBackend::new(82, 12)).unwrap();
        draw_task(&mut narrow, &mouse, &long_snapshot, &long_task, view);
        let rendered = buffer_text(&narrow);
        assert!(rendered.contains("…kout/lock_guard.rs:77:5"), "{rendered}");
    }
}
