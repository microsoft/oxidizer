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
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Task operation occurrences are created only while a task poll is active, so every occurrence in this task history has a poll identity.")]
                let id = occurrence.poll_id()?;
                if id.thread_id().get() != poll.thread_id || id.finish_sequence().get() != poll.finish_sequence {
                    return None;
                }
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Every occurrence event identity is copied from this immutable capture's event collection.")]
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
    use seismograph::recorder::event::{Event, EventKind, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, WorkerId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};
    use seismograph::snapshot::{DecodedSnapshot, Symbol};

    use super::*;
    use crate::commands::monitor::runtime_timeline::{ExecutionMetrics, Interval};

    fn capture(stack: &[u64], symbols: &[(u64, &str)]) -> Box<CapturedSnapshot> {
        super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                events: vec![Event {
                    thread_id: ThreadId::new(1),
                    sequence: EventSequence::new(1),
                    timestamp: EventTimestamp::from_ticks(1),
                    kind: EventKind::MutexAccess,
                    payload: EventPayload::Object(ObjectId::new(1)),
                    call_stack: stack.iter().copied().map(Address::new).collect(),
                }],
                ..Events::default()
            },
            symbols: symbols
                .iter()
                .map(|(address, name)| Symbol {
                    address: Address::new(*address),
                    name: Some((*name).into()),
                    filename: None,
                    line: None,
                    column: None,
                })
                .collect(),
            ..DecodedSnapshot::default()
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
        let boundary = |kind, sequence, ticks| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(ticks),
            kind,
            payload: EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                worker_id: WorkerId::from_raw(1),
                type_id: None,
                subject_id: 1,
                related_id: 0,
                value_0: match kind {
                    EventKind::WorkerStarted => 1,
                    EventKind::TaskPollFinished => 60,
                    _ => 0,
                },
                value_1: 0,
            }),
            call_stack: Vec::new(),
        };
        let operation = |kind, sequence, ticks, object, stack: Vec<u64>| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(ticks),
            kind,
            payload: EventPayload::Object(ObjectId::new(object)),
            call_stack: stack.into_iter().map(Address::new).collect(),
        };
        DecodedSnapshot {
            events: Events {
                clock,
                recording: Policies {
                    runtime_tasks: Policy::all(false),
                    ..Policies::default()
                },
                events: vec![
                    boundary(EventKind::WorkerStarted, 1, 0),
                    boundary(EventKind::TaskPollStarted, 2, 100),
                    operation(EventKind::MutexAccess, 3, 107, 0x11, vec![0x1000, 0x2000]),
                    operation(EventKind::MutexRelease, 4, 125, 0x11, vec![0x3000]),
                    operation(EventKind::ArcClone, 5, 125, 0x22, vec![0x4000]),
                    boundary(EventKind::TaskPollFinished, 6, 160),
                ],
                ..Events::default()
            },
            symbols: vec![
                Symbol {
                    address: Address::new(0x1000),
                    name: Some("app::lock".into()),
                    filename: Some("src/task.rs".into()),
                    line: Some(10),
                    column: Some(2),
                },
                Symbol {
                    address: Address::new(0x2000),
                    name: Some("runtime::poll".into()),
                    filename: None,
                    line: None,
                    column: None,
                },
            ],
            ..DecodedSnapshot::default()
        }
    }

    fn fingerprint(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    }

    fn terminal_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn terminal_lines(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let area = terminal.backend().buffer().area;
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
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
                        scheduling_delay_nanos: None,
                        identity: Some(*identity),
                    })
                    .collect(),
                ..ExecutionMetrics::default()
            },
            ..RuntimeTaskSummary::default()
        }
    }

    fn draw_task(snapshot: &CapturedSnapshot, task: &RuntimeTaskSummary, view: RuntimeViewState) -> Terminal<TestBackend> {
        let mut terminal = Terminal::new(TestBackend::new(100, 14)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::new(0, 0, 100, 1), Rect::new(0, 1, 100, 6), Rect::new(0, 7, 100, 7)],
                    snapshot,
                    task,
                    view,
                );
            })
            .unwrap();
        terminal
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
        let boundary = |kind, sequence, ticks, stack: &[u64]| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(ticks),
            kind,
            payload: EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                worker_id: WorkerId::from_raw(1),
                type_id: None,
                subject_id: 1,
                related_id: 0,
                value_0: match kind {
                    EventKind::WorkerStarted => 1,
                    EventKind::TaskPollFinished => 40,
                    _ => 0,
                },
                value_1: 0,
            }),
            call_stack: stack.iter().copied().map(Address::new).collect(),
        };
        let operation = |kind, sequence, ticks, stack: &[u64]| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(ticks),
            kind,
            payload: EventPayload::Object(ObjectId::new(0x11)),
            call_stack: stack.iter().copied().map(Address::new).collect(),
        };
        super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                clock: EventClock::ProcessMonotonic,
                recording: Policies {
                    runtime_tasks: Policy::all(false),
                    ..Policies::default()
                },
                events: vec![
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
                ],
                ..Events::default()
            },
            symbols: [
                (0x1000, "app::first"),
                (0x2000, "runtime::first"),
                (0x3000, "executor::first"),
                (0x5000, "app::second"),
                (0x6000, "runtime::second"),
                (0x7000, "executor::second"),
            ]
            .into_iter()
            .map(|(address, name)| Symbol {
                address: Address::new(address),
                name: Some(name.into()),
                filename: None,
                line: None,
                column: None,
            })
            .collect(),
            ..DecodedSnapshot::default()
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
        assert!(event.detail.contains("address observation"));
        assert_eq!(event.application_frames, ["app::lock (src/task.rs:10:2)", "runtime::poll"]);
        assert_eq!(event.complete_frames, event.application_frames);

        let page = Page::from_rows(&rows, 0);
        let mut view = RuntimeViewState::new();
        view.detail_mode = RuntimeDetailMode::Events;
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        terminal
            .draw(|frame| {
                draw_operations(frame, &MouseRows::default(), frame.area(), &page, view);
            })
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert_eq!(fingerprint(&rendered), 1_701_991_357_163_268_965);
        assert!(rendered.contains("Poll operations"));
        assert!(rendered.contains("Mutex acquisition"));
        assert!(rendered.contains("7ns"));
        assert!(rendered.contains("0x11"));
    }

    #[test]
    fn poll_panels_render_exact_empty_selection_and_focus_states() {
        let snapshot = task_snapshot();
        let empty = RuntimeTaskSummary {
            task_id: 1,
            runtime_id: 1,
            ..RuntimeTaskSummary::default()
        };
        let terminal = draw_task(&snapshot, &empty, RuntimeViewState::new());
        let text = terminal_text(&terminal);
        assert!(text.contains("Poll operations"));
        assert!(text.contains("No completed poll to inspect."));
        assert_eq!(terminal.backend().buffer()[(0, 1)].style().fg, Some(Color::DarkGray));

        let identity = poll_identity(&snapshot, &task_key());
        let task = task_summary(&[(100, 160, identity)]);
        let terminal = draw_task(&snapshot, &task, RuntimeViewState::new());
        assert!(terminal_text(&terminal).contains("Select a poll to see its operations."));

        let mut view = RuntimeViewState::new();
        view.selected_poll = Some((1, 1, 0));
        let terminal = draw_task(&snapshot, &task, view);
        let text = terminal_text(&terminal);
        assert!(text.contains("e: focus operations"));
        assert!(!text.contains("Shift+Up/Down: scroll stack"));

        view.detail_mode = RuntimeDetailMode::Events;
        let terminal = draw_task(&snapshot, &task, view);
        let text = terminal_text(&terminal);
        assert!(text.contains("Shift+Up/Down: scroll stack"));
        assert!(!text.contains("e: focus operations"));
        assert_eq!(terminal.backend().buffer()[(0, 1)].style().fg, Some(Color::Cyan));
    }

    #[test]
    fn operation_table_renders_missing_time_contention_style_and_nonsortable_headers() {
        let snapshot = super::super::snapshot::prepare(task_decoded(EventClock::Unspecified)).unwrap();
        let key = task_key();
        let rows = poll_rows(snapshot.model(), &key, poll_identity(&snapshot, &key), 100);
        let rendered_rows = [
            OccurrenceRow {
                event_id: rows[0].event_id.clone(),
                history_id: rows[0].history_id.clone(),
                operation: Operation::MutexContention,
                object: rows[0].object,
                elapsed_ns: rows[0].elapsed_ns,
            },
            OccurrenceRow {
                event_id: rows[2].event_id.clone(),
                history_id: rows[2].history_id.clone(),
                operation: rows[2].operation,
                object: rows[2].object,
                elapsed_ns: rows[2].elapsed_ns,
            },
        ];
        let page = Page::from_rows(&rendered_rows, 1);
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

        let lines = terminal_lines(&terminal);
        let contention = lines.iter().position(|line| line.contains("Mutex contention")).unwrap();
        let contention_column = lines[contention].find("Mutex contention").unwrap();
        assert!(lines[contention].contains("              -"));
        assert_eq!(
            terminal.backend().buffer()[(u16::try_from(contention_column).unwrap(), u16::try_from(contention).unwrap())]
                .style()
                .fg,
            Some(Color::Yellow)
        );
        let clone = lines.iter().position(|line| line.contains("0x22")).unwrap();
        let clone_column = lines[clone].find("0x22").unwrap();
        assert_eq!(
            terminal.backend().buffer()[(u16::try_from(clone_column).unwrap(), u16::try_from(clone).unwrap())]
                .style()
                .fg,
            Some(Color::Reset)
        );
        assert_eq!(mouse.at(area, 27, 1), None);
        assert_eq!(mouse.at(area, 43, 1), None);
    }

    #[test]
    fn empty_operation_table_renders_its_contract_and_focus() {
        let rows = Vec::<OccurrenceRow>::new();
        let page = Page::from_rows(&rows, 0);
        let mut view = RuntimeViewState::new();
        view.detail_mode = RuntimeDetailMode::Events;
        let mut terminal = Terminal::new(TestBackend::new(80, 5)).unwrap();
        terminal
            .draw(|frame| {
                draw_operations(frame, &MouseRows::default(), frame.area(), &page, view);
            })
            .unwrap();
        let text = terminal_text(&terminal);
        assert!(text.contains("Poll operations"));
        assert!(text.contains("No retained operations attributed to this poll."));
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::Cyan));
    }

    #[test]
    fn poll_rows_reject_other_polls_and_non_monotonic_clocks_hide_elapsed_values() {
        let snapshot = super::super::snapshot::prepare(task_decoded(EventClock::Unspecified)).unwrap();
        let key = task_key();
        let identity = poll_identity(&snapshot, &key);
        let rows = poll_rows(snapshot.model(), &key, identity, 100);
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
        let decoded = DecodedSnapshot {
            events: Events {
                events: [(1, vec![1, 2, 3]), (2, vec![9, 2, 3]), (3, vec![7])]
                    .into_iter()
                    .map(|(sequence, stack)| Event {
                        thread_id: ThreadId::new(1),
                        sequence: EventSequence::new(sequence),
                        timestamp: EventTimestamp::from_ticks(sequence),
                        kind: EventKind::MutexAccess,
                        payload: EventPayload::Object(ObjectId::new(sequence)),
                        call_stack: stack.into_iter().map(Address::new).collect(),
                    })
                    .collect(),
                ..Events::default()
            },
            ..DecodedSnapshot::default()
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
        let snapshot = super::super::snapshot::prepare(DecodedSnapshot {
            symbols: vec![
                Symbol {
                    address: Address::new(1),
                    name: None,
                    filename: None,
                    line: None,
                    column: None,
                },
                Symbol {
                    address: Address::new(2),
                    name: Some("app::line".into()),
                    filename: Some("src/line.rs".into()),
                    line: Some(19),
                    column: None,
                },
            ],
            ..DecodedSnapshot::default()
        })
        .unwrap();
        assert_eq!(
            format_frames(snapshot.model().capture(), &[Address::new(1), Address::new(2)]),
            ["<unknown>", "app::line (src/line.rs:19)"]
        );
    }

    #[test]
    fn presented_event_uses_the_selected_polls_boundaries() {
        let snapshot = multi_poll_snapshot();
        let rows = poll_rows(
            snapshot.model(),
            &task_key(),
            PollIdentity {
                thread_id: 1,
                finish_sequence: 9,
            },
            200,
        );
        let event = presented_event(&snapshot, &rows[0]).unwrap();
        assert_eq!(event.kind, EventKind::MutexAccess);
        assert!(event.relative_stack_known);
        assert_eq!(event.application_frames, ["app::second"]);
        assert_eq!(event.complete_frames, ["app::second", "runtime::second", "executor::second"]);
    }

    #[test]
    fn changing_to_an_empty_poll_clears_the_previous_event_stack() {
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
        assert!(terminal_text(&draw_task(&snapshot, &task, view)).contains("app::second"));

        view.selected_poll = Some((1, 1, 2));
        let text = terminal_text(&draw_task(&snapshot, &task, view));
        assert!(text.contains("No retained operations attributed to this poll."));
        assert!(text.contains("Select a poll operation."));
        assert!(!text.contains("app::second"));
    }

    #[test]
    fn event_details_cover_all_special_payloads() {
        use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};

        let allocation = Allocation {
            allocation_id: AllocationId::new(1),
            event_thread_id: EventThreadId::new(1),
            heap_id: HeapId::new(2),
            heap_kind: HeapKind::General,
            freed_after_heap_release: true,
            address: Address::new(0x1000),
            size: 64,
            alignment: 16,
        };
        let events = [
            (EventKind::Allocation, EventPayload::Allocation(allocation)),
            (
                EventKind::Reallocation,
                EventPayload::Reallocation(Reallocation {
                    allocation_id: allocation.allocation_id,
                    heap_id: allocation.heap_id,
                    heap_kind: allocation.heap_kind,
                    old_address: allocation.address,
                    new_address: allocation.address,
                    old_size: 64,
                    new_size: 128,
                    alignment: 16,
                }),
            ),
            (
                EventKind::CacheHit,
                EventPayload::Numeric(NumericEvent {
                    object_id: ObjectId::new(1),
                    value: 42,
                }),
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (kind, payload))| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(u64::try_from(index).unwrap() + 1),
            timestamp: EventTimestamp::from_ticks(1),
            kind,
            payload,
            call_stack: Vec::new(),
        })
        .collect();
        let snapshot = super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                events,
                ..Events::default()
            },
            ..DecodedSnapshot::default()
        })
        .unwrap();
        let events = snapshot.model().capture().events();
        assert!(detail(&events.iter().next().unwrap()).contains("after heap release"));
        assert!(detail(&events.iter().nth(1).unwrap()).contains("in place"));
        assert_eq!(detail(&events.iter().nth(2).unwrap()), "value=42");
    }

    #[test]
    fn task_event_navigation_scrolls_stacks_and_resets_on_row_changes() {
        let snapshot = task_snapshot();
        {
            let mut queries = snapshot.ui.task_history.lock().unwrap();
            let key = task_key();
            queries.rows = poll_rows(snapshot.model(), &key, poll_identity(&snapshot, &key), 100);
            queries.stack_scroll_limit = 2;
        }
        let mut view = TaskEventsViewState {
            event_selected: 0,
            stack_scroll: 0,
            stack_horizontal_scroll: 0,
            stack_filter: super::super::data::AllocationStackFilter::Application,
        };
        assert!(handle_key(KeyCode::Down, KeyModifiers::SHIFT, &mut view, &snapshot));
        assert_eq!(view.stack_scroll, 1);
        view.stack_scroll = 2;
        assert!(handle_key(KeyCode::Up, KeyModifiers::SHIFT, &mut view, &snapshot));
        assert_eq!(view.stack_scroll, 1);
        assert!(handle_key(KeyCode::Right, KeyModifiers::NONE, &mut view, &snapshot));
        assert_eq!(view.stack_horizontal_scroll, 8);
        assert!(handle_key(KeyCode::Right, KeyModifiers::NONE, &mut view, &snapshot));
        assert!(handle_key(KeyCode::Left, KeyModifiers::NONE, &mut view, &snapshot));
        assert_eq!(view.stack_horizontal_scroll, 8);
        assert!(handle_key(KeyCode::Right, KeyModifiers::SHIFT, &mut view, &snapshot));
        assert_eq!((view.stack_scroll, view.stack_horizontal_scroll), (1, 16));
        assert!(handle_key(KeyCode::Down, KeyModifiers::NONE, &mut view, &snapshot));
        assert_eq!((view.event_selected, view.stack_scroll, view.stack_horizontal_scroll), (1, 0, 0));
        view.stack_scroll = 1;
        view.stack_horizontal_scroll = 8;
        assert!(handle_key(KeyCode::Char('f'), KeyModifiers::NONE, &mut view, &snapshot));
        assert_eq!(view.stack_filter, super::super::data::AllocationStackFilter::All);
        assert_eq!((view.stack_scroll, view.stack_horizontal_scroll), (0, 0));
        assert!(!handle_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut view, &snapshot));
    }
}
