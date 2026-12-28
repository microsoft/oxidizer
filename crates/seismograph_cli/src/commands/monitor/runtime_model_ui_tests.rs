// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Style};
use seismograph::recorder::event::{Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};
use seismograph::recorder::thread::ThreadLog;
use seismograph::recorder::{Policies, Policy};
use seismograph::snapshot::{DecodedSnapshot, Symbol};
use seismograph_model::runtime::TaskState;
use seismograph_protocol::io::MonitorIo;

use super::super::app::{App, MonitorTab, Screen};
use super::super::runtime::{BlockingWorkerSummary, DurationSummary, RuntimeTaskKind};
use super::super::runtime_timeline::{ExecutionMetrics, Interval, PollIdentity, TimeWindow};
use super::super::test_ui::buffer_text;
use super::columns::*;
use super::detail::{duration_summary, extend_window, selected, task_kind, task_metrics, task_summary};
use super::*;

fn event(sequence: u64, kind: EventKind, task: u64, worker: Option<u64>, value_0: u64) -> Event {
    Event::new(
        ThreadId::new(worker.unwrap_or(1)),
        EventSequence::new(sequence),
        kind,
        EventPayload::Runtime(
            RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                .subject_id(task)
                .related_id(17)
                .value_0(value_0),
        ),
    )
    .timestamp(EventTimestamp::from_ticks(sequence))
}

fn capture() -> Box<CapturedSnapshot> {
    let mut events = vec![runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0)];
    let mut sequence = 2;
    for task in 1..=29 {
        events.push(runtime_event(sequence, sequence, EventKind::TaskSpawned, task, None, 0, 17, 0));
        events.push(runtime_event(
            sequence + 1,
            sequence + 1,
            EventKind::TaskPollStarted,
            task,
            Some(1),
            17,
            0,
            1,
        ));
        events.push(runtime_event(
            sequence + 2,
            sequence + 2,
            EventKind::TaskPollFinished,
            task,
            Some(1),
            17,
            0,
            0,
        ));
        sequence += 3;
    }
    let full_width = u64::MAX - 1;
    events.push(runtime_event(
        sequence,
        sequence,
        EventKind::TaskSpawned,
        full_width,
        None,
        0,
        17,
        0,
    ));
    events.push(runtime_event(
        sequence + 1,
        sequence + 1,
        EventKind::TaskPollStarted,
        full_width,
        Some(1),
        17,
        0,
        1,
    ));
    events.push(runtime_event(
        sequence + 2,
        sequence + 2,
        EventKind::TaskPollFinished,
        full_width,
        Some(1),
        17,
        0,
        0,
    ));
    super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::default();
        value.events = {
            let mut value = Events::new();
            value.clock = EventClock::ProcessMonotonic;
            value.total_events = u64::try_from(events.len()).unwrap();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.threads = vec![ThreadLog::new(ThreadId::new(1)).total_events(u64::try_from(events.len()).unwrap())];
            value.events = events;
            value
        };
        value
    })
    .unwrap()
}

#[expect(clippy::too_many_arguments, reason = "test events expose the fixed runtime payload")]
fn runtime_event(
    sequence: u64,
    timestamp: u64,
    kind: EventKind,
    task: u64,
    worker: Option<u64>,
    related: u64,
    value_0: u64,
    value_1: u64,
) -> Event {
    runtime_event_for(1, 1, sequence, timestamp, kind, task, worker, related, value_0, value_1)
}

#[expect(clippy::too_many_arguments, reason = "test events expose the fixed runtime payload")]
fn runtime_event_for(
    runtime: u64,
    thread: u64,
    sequence: u64,
    timestamp: u64,
    kind: EventKind,
    task: u64,
    _worker: Option<u64>,
    related: u64,
    value_0: u64,
    value_1: u64,
) -> Event {
    let location_id = match kind {
        EventKind::TaskSpawned => value_0,
        EventKind::TaskReady
        | EventKind::TaskPollStarted
        | EventKind::TaskPollFinished
        | EventKind::TaskCompleted
        | EventKind::TaskCanceled
        | EventKind::TaskPanicked
        | EventKind::BlockingTaskSpawned
        | EventKind::BlockingTaskStarted
        | EventKind::BlockingTaskCompleted
        | EventKind::BlockingTaskCanceled
        | EventKind::BlockingTaskPanicked => related,
        _ => 0,
    };
    let (related_id, value_0, value_1) = match kind {
        EventKind::TaskSpawned | EventKind::BlockingTaskSpawned => (related, value_1.saturating_sub(1), 0),
        EventKind::BlockingTaskStarted => (0, value_0, value_1.saturating_sub(1)),
        EventKind::TaskReady
        | EventKind::TaskPollStarted
        | EventKind::TaskPollFinished
        | EventKind::TaskCompleted
        | EventKind::TaskCanceled
        | EventKind::TaskPanicked
        | EventKind::BlockingTaskCompleted
        | EventKind::BlockingTaskCanceled
        | EventKind::BlockingTaskPanicked => (0, value_0, value_1),
        _ => (related, value_0, value_1),
    };
    let event = Event::new(
        ThreadId::new(thread),
        EventSequence::new(sequence),
        kind,
        RuntimeEvent::new(RuntimeId::from_raw(runtime).unwrap())
            .subject_id(task)
            .related_id(related_id)
            .value_0(value_0)
            .value_1(value_1),
    )
    .timestamp(EventTimestamp::from_ticks(timestamp));
    if location_id != 0 {
        event.location(seismograph::Location::new(
            format!("src/task_{location_id}.rs"),
            u32::try_from(location_id).unwrap(),
            1,
        ))
    } else {
        event
    }
}

fn prepare(events: Vec<Event>) -> Box<CapturedSnapshot> {
    super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.clock = EventClock::ProcessMonotonic;
            value.total_events = u64::try_from(events.len()).unwrap();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = events;
            value
        };
        value
    })
    .unwrap()
}

fn blocking_capture() -> Box<CapturedSnapshot> {
    prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 3, Some(3), 0, 2, 0),
        runtime_event(2, 3, EventKind::BlockingTaskSpawned, 8, None, 18, 0, 0),
        runtime_event(3, 10, EventKind::BlockingTaskStarted, 8, Some(3), 18, 0, 65),
        runtime_event(4, 20, EventKind::BlockingTaskCompleted, 8, Some(3), 18, 10, 0),
    ])
}

fn multi_runtime_capture() -> Box<CapturedSnapshot> {
    prepare(vec![
        runtime_event_for(1, 1, 1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event_for(1, 1, 2, 2, EventKind::TaskSpawned, 1, None, 0, 17, 33),
        runtime_event_for(1, 1, 3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 1),
        runtime_event_for(1, 1, 4, 4, EventKind::TaskPollFinished, 1, Some(1), 17, 1, 0),
        runtime_event_for(1, 1, 5, 5, EventKind::TaskSpawned, 3, None, 0, 19, 17),
        runtime_event_for(1, 1, 6, 6, EventKind::TaskPollStarted, 3, Some(1), 19, 0, 1),
        runtime_event_for(1, 1, 7, 8, EventKind::TaskPollFinished, 3, Some(1), 19, 2, 0),
        runtime_event_for(1, 1, 8, 9, EventKind::TaskSpawned, 4, None, 0, 17, 33),
        runtime_event_for(1, 1, 9, 10, EventKind::TaskPollStarted, 4, Some(1), 17, 0, 1),
        runtime_event_for(1, 1, 10, 10, EventKind::TaskPollFinished, 4, Some(1), 17, 0, 0),
        runtime_event_for(1, 2, 1, 1, EventKind::WorkerStarted, 2, Some(2), 0, 1, 0),
        runtime_event_for(1, 2, 2, 2, EventKind::TaskSpawned, 2, None, 0, 18, 65),
        runtime_event_for(1, 2, 3, 3, EventKind::TaskPollStarted, 2, Some(2), 18, 0, 1),
        runtime_event_for(1, 2, 4, 8, EventKind::TaskPollFinished, 2, Some(2), 18, 5, 0),
        runtime_event_for(1, 2, 5, 9, EventKind::TaskCompleted, 2, Some(2), 18, 0, 0),
        runtime_event_for(2, 3, 1, 1, EventKind::WorkerStarted, 5, Some(5), 0, 1, 0),
        runtime_event_for(2, 3, 2, 2, EventKind::TaskSpawned, 5, None, 0, 25, 17),
        runtime_event_for(2, 3, 3, 3, EventKind::TaskPollStarted, 5, Some(5), 25, 0, 1),
        runtime_event_for(2, 3, 4, 6, EventKind::TaskPollFinished, 5, Some(5), 25, 3, 0),
    ])
}

fn active_worker_capture() -> Box<CapturedSnapshot> {
    prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event(2, 2, EventKind::WorkerParked, 1, Some(1), 0, 0, 0),
        runtime_event(3, 3, EventKind::WorkerUnparked, 1, Some(1), 0, 0, 0),
        runtime_event(4, 4, EventKind::TaskSpawned, 7, None, 0, 17, 0),
        runtime_event(5, 5, EventKind::TaskPollStarted, 7, Some(1), 17, 0, 0),
    ])
}

fn mixed_worker_capture() -> Box<CapturedSnapshot> {
    prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 0, 17, 0),
        runtime_event(3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 0),
        runtime_event(4, 4, EventKind::TaskPollFinished, 1, Some(1), 17, 1, 0),
        runtime_event(5, 5, EventKind::TaskSpawned, 3, None, 0, 17, 0),
        runtime_event(6, 6, EventKind::TaskPollStarted, 3, Some(1), 17, 0, 0),
        runtime_event(7, 7, EventKind::TaskPollFinished, 3, Some(1), 17, 1, 0),
        runtime_event(8, 8, EventKind::BlockingTaskStarted, 2, Some(1), 17, 1, 0),
        runtime_event(9, 9, EventKind::BlockingTaskCompleted, 2, Some(1), 17, 1, 0),
    ])
}

fn blocking_outcome_capture() -> Box<CapturedSnapshot> {
    prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 3, Some(3), 0, 2, 0),
        runtime_event(2, 10, EventKind::BlockingTaskSpawned, 8, None, 18, 0, 0),
        runtime_event(3, 50_000_010, EventKind::BlockingTaskStarted, 8, Some(3), 18, 0, 0),
        runtime_event(4, 300_000_010, EventKind::BlockingTaskCompleted, 8, Some(3), 18, 250_000_000, 0),
        runtime_event(5, 300_000_010, EventKind::BlockingTaskSpawned, 9, None, 18, 0, 0),
        runtime_event(6, 350_000_010, EventKind::BlockingTaskStarted, 9, Some(3), 18, 0, 0),
        runtime_event(7, 600_000_010, EventKind::BlockingTaskCanceled, 9, Some(3), 18, 250_000_000, 0),
        runtime_event(8, 600_000_010, EventKind::BlockingTaskSpawned, 10, None, 18, 0, 0),
        runtime_event(9, 650_000_010, EventKind::BlockingTaskStarted, 10, Some(3), 18, 0, 0),
        runtime_event(10, 900_000_010, EventKind::BlockingTaskPanicked, 10, Some(3), 18, 250_000_000, 0),
    ])
}

fn many_workers_capture() -> Box<CapturedSnapshot> {
    prepare(
        (1_u64..=30)
            .map(|worker| runtime_event_for(1, worker, 1, worker, EventKind::WorkerStarted, worker, Some(worker), 0, 1, 0))
            .collect(),
    )
}

fn many_groups_capture() -> Box<CapturedSnapshot> {
    let mut events = vec![runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0)];
    let mut sequence = 2;
    for task in 1_u64..=30 {
        let descriptor = 100 + task;
        events.push(runtime_event(
            sequence,
            sequence,
            EventKind::TaskSpawned,
            task,
            None,
            0,
            descriptor,
            0,
        ));
        events.push(runtime_event(
            sequence + 1,
            sequence + 1,
            EventKind::TaskPollStarted,
            task,
            Some(1),
            descriptor,
            0,
            1,
        ));
        events.push(runtime_event(
            sequence + 2,
            sequence + 2,
            EventKind::TaskPollFinished,
            task,
            Some(1),
            descriptor,
            0,
            0,
        ));
        sequence += 3;
    }
    prepare(events)
}

/// Draws one runtime panel at a controlled width without allocating space to unrelated panels.
fn draw_panel(terminal: &mut Terminal<TestBackend>, mouse: &MouseRows, panel: usize, snapshot: &CapturedSnapshot, view: RuntimeViewState) {
    terminal
        .draw(|frame| {
            let mut areas = [Rect::default(); 5];
            areas[panel] = frame.area();
            draw(frame, mouse, areas, Some(snapshot), None, view);
        })
        .unwrap();
}

fn offline_runtime_app(snapshot: Box<CapturedSnapshot>) -> App {
    let (io, _) = MonitorIo::new_mocked();
    let mut app = App::with_io(io);
    app.screen = Screen::Offline {
        path: "capture.seismograph".into(),
        tab: MonitorTab::Runtime,
        snapshot: Some(snapshot),
    };
    app
}

fn worker_detail(snapshot: &CapturedSnapshot, runtime: &seismograph_model::runtime::Runtime, worker_index: usize) -> RuntimeWorkerSummary {
    let worker = &runtime.workers()[worker_index];
    let mut view = RuntimeViewState::new();
    view.focus = if is_blocking(worker) {
        RuntimeWorkersFocus::Blocking
    } else {
        RuntimeWorkersFocus::Asynchronous
    };
    let selected = sorted_workers(snapshot, runtime, view)
        .iter()
        .position(|candidate| candidate.key() == worker.key())
        .unwrap();
    match view.focus {
        RuntimeWorkersFocus::Asynchronous => view.asynchronous_selected = selected,
        RuntimeWorkersFocus::Blocking => view.blocking_selected = selected,
    }
    let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
    draw_panel(&mut terminal, &MouseRows::default(), 1, snapshot, view);
    snapshot
        .ui
        .runtime
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .worker_detail
        .as_ref()
        .map(|(_, detail)| detail.clone())
        .unwrap()
}

#[test]
fn runtime_totals_and_detail_cache_follow_visible_selection() {
    let snapshot = capture();
    assert_eq!(runtime_count(&prepare(Vec::new())), 0);
    let mut view = RuntimeViewState::new();
    assert_eq!(runtime_count(&snapshot), 1);
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::Workers), 1);
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 1);
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 30);

    view.focus = RuntimeWorkersFocus::Blocking;
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::Workers), 0);
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 0);
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 0);

    view = RuntimeViewState::new();
    view.runtime_selected = usize::MAX;
    view.group_selected_explicitly = true;
    view.task_selected_explicitly = true;
    view.task_selected = 29;
    let first = detail_task_visible(&snapshot, view, true, true).unwrap();
    let public_detail = detail_task(&snapshot, view).unwrap();
    assert_eq!(public_detail.task.task_id, first.task.task_id);
    assert_eq!(public_detail.task.metrics, first.task.metrics);
    let cached = detail_task_visible(&snapshot, view, true, true).unwrap();
    assert!(Arc::ptr_eq(&first, &cached));
    assert_eq!(first.task.task_id, u64::MAX - 1);
    assert_eq!(first.task.metrics.poll_count, 1);

    let without_metrics = detail_task_visible(&snapshot, view, false, true).unwrap();
    assert!(!Arc::ptr_eq(&first, &without_metrics));
    assert_eq!(without_metrics.task.metrics, ExecutionMetrics::default());
    let without_hierarchy = detail_task_visible(&snapshot, view, false, false).unwrap();
    assert!(!Arc::ptr_eq(&without_metrics, &without_hierarchy));
    assert!(without_hierarchy.ancestors.is_empty());

    view.task_selected_explicitly = false;
    assert!(detail_task(&snapshot, view).is_none());

    view.asynchronous_selected = 7;
    view.blocking_selected = 8;
    view.asynchronous_task_selected = 9;
    view.blocking_task_selected = 10;
    view.focus = RuntimeWorkersFocus::Asynchronous;
    assert_eq!(worker_selected(view), 7);
    assert_eq!(group_selected(view), 9);
    view.focus = RuntimeWorkersFocus::Blocking;
    assert_eq!(worker_selected(view), 8);
    assert_eq!(group_selected(view), 10);

    view.task_selected_explicitly = true;
    let empty = prepare(Vec::new());
    assert!(detail_task_visible(&empty, view, true, true).is_none());
    assert!(selected(&mut Queries::default(), &empty, view).is_none());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario exercises cache identity, sorting, paging, and selection together"
)]
fn multi_runtime_queries_honor_selected_runtime_worker_group_and_sort() {
    let snapshot = multi_runtime_capture();
    assert_eq!(runtime_count(&snapshot), 2);
    assert_eq!(
        total(&prepare(Vec::new()), RuntimeViewState::new(), RuntimeSectionFocus::Workers),
        0
    );

    let mut view = RuntimeViewState::new();
    let first = selected_runtime(&snapshot, view).unwrap();
    assert_eq!(first.id().get(), 1);
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::Workers), 2);

    view.asynchronous_worker_sort = RuntimeWorkerSort::ThreadId;
    view.asynchronous_worker_descending = true;
    view.asynchronous_selected = 0;
    assert_eq!(
        sorted_workers(&snapshot, first, view)[0].key().thread_id().map(ThreadId::get),
        Some(2)
    );
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 1);
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 1);

    let mut workers_grid = Grid::default();
    let workers_page = load_workers(&mut workers_grid, &snapshot, first, view);
    assert_eq!(
        workers_page.rows().iter().map(|row| row.thread_id).collect::<Vec<_>>(),
        [Some(2), Some(1)]
    );
    assert_eq!(workers_page.selected(0).unwrap().worker_index, 1);

    view.asynchronous_worker_descending = false;
    let workers_page = load_workers(&mut workers_grid, &snapshot, first, view);
    assert_eq!(
        workers_page.rows().iter().map(|row| row.thread_id).collect::<Vec<_>>(),
        [Some(1), Some(2)]
    );
    view.asynchronous_worker_sort = RuntimeWorkerSort::Tasks;
    let workers_page = load_workers(&mut workers_grid, &snapshot, first, view);
    assert_eq!(
        workers_page.rows().iter().map(|row| row.thread_id).collect::<Vec<_>>(),
        [Some(2), Some(1)]
    );
    view.asynchronous_worker_sort = RuntimeWorkerSort::ThreadId;

    view.asynchronous_selected = 1;
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 1);
    let worker = sorted_workers(&snapshot, first, view)[1];
    assert_eq!(worker.key().thread_id().map(ThreadId::get), Some(2));
    let worker_index = first
        .workers()
        .iter()
        .position(|candidate| candidate.key() == worker.key())
        .unwrap();
    let worker_summary = worker_detail(&snapshot, first, worker_index);
    assert_eq!(worker_summary.thread_id, Some(2));
    assert_eq!(worker_summary.metrics.poll_count, 1);
    assert_eq!(worker_summary.metrics.max_poll_nanos, Some(5));
    let mut groups_grid = Grid::default();
    let groups_page = load_groups(&mut groups_grid, first, worker, view);
    assert_eq!(groups_page.rows().len(), 1);
    assert_eq!(groups_page.rows()[0].location.as_deref(), Some("src/task_18.rs:18:1"));
    assert_eq!(groups_page.rows()[0].group_index, 0);

    let group = &worker.task_groups()[0];
    let mut tasks_grid = Grid::default();
    let tasks_page = load_tasks(&mut tasks_grid, &snapshot, first, worker, group, view);
    assert_eq!(tasks_page.rows().len(), 1);
    assert_eq!(tasks_page.rows()[0].key.task_id().get(), 2);

    view.group_selected_explicitly = true;
    view.task_selected_explicitly = true;
    let mut queries = Queries::default();
    let selection = selected(&mut queries, &snapshot, view).unwrap();
    assert_eq!(selection.worker_index, worker_index);
    assert_eq!(selection.task.unwrap().task_id().get(), 2);

    view.asynchronous_selected = 0;
    view.task_type_sort = RuntimeTaskTypeSort::Total;
    view.task_type_sort_descending = true;
    view.asynchronous_task_selected = 1;
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 2);
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 1);
    view.asynchronous_task_selected = usize::MAX;
    assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 0);
    view.asynchronous_task_selected = 1;
    let worker_one = sorted_workers(&snapshot, first, view)[0];
    assert_eq!(worker_one.key().thread_id().map(ThreadId::get), Some(1));
    let groups_page = load_groups(&mut groups_grid, first, worker_one, view);
    assert_eq!(
        groups_page.rows().iter().map(|row| row.location.as_deref()).collect::<Vec<_>>(),
        [Some("src/task_17.rs:17:1"), Some("src/task_19.rs:19:1")]
    );
    assert_eq!(groups_page.rows().iter().map(|row| row.group_index).collect::<Vec<_>>(), [0, 1]);
    view.task_type_sort_descending = false;
    let groups_page = load_groups(&mut groups_grid, first, worker_one, view);
    assert_eq!(
        groups_page.rows().iter().map(|row| row.location.as_deref()).collect::<Vec<_>>(),
        [Some("src/task_19.rs:19:1"), Some("src/task_17.rs:17:1")]
    );
    view.task_type_sort = RuntimeTaskTypeSort::Location;
    let groups_page = load_groups(&mut groups_grid, first, worker_one, view);
    assert_eq!(
        groups_page.rows().iter().map(|row| row.location.as_deref()).collect::<Vec<_>>(),
        [Some("src/task_17.rs:17:1"), Some("src/task_19.rs:19:1")]
    );

    let group = worker_one
        .task_groups()
        .iter()
        .find(|group| group.location().is_some_and(|loc| loc.file() == "src/task_17.rs"))
        .unwrap();
    view.task_sort = RuntimeTaskRowSort::Task;
    view.task_sort_descending = true;
    let tasks_page = load_tasks(&mut tasks_grid, &snapshot, first, worker_one, group, view);
    assert_eq!(
        tasks_page.rows().iter().map(|row| row.key.task_id().get()).collect::<Vec<_>>(),
        [4, 1]
    );
    view.task_sort_descending = false;
    let tasks_page = load_tasks(&mut tasks_grid, &snapshot, first, worker_one, group, view);
    assert_eq!(
        tasks_page.rows().iter().map(|row| row.key.task_id().get()).collect::<Vec<_>>(),
        [1, 4]
    );
    view.task_sort = RuntimeTaskRowSort::MaximumPoll;
    let tasks_page = load_tasks(&mut tasks_grid, &snapshot, first, worker_one, group, view);
    assert_eq!(
        tasks_page.rows().iter().map(|row| row.key.task_id().get()).collect::<Vec<_>>(),
        [4, 1]
    );

    view.runtime_selected = 1;
    assert_eq!(selected_runtime(&snapshot, view).unwrap().id().get(), 2);
    view.runtime_selected = usize::MAX;
    assert_eq!(selected_runtime(&snapshot, view).unwrap().id().get(), 2);

    for task_id in [3, 4] {
        let found = find_task(&snapshot, RuntimeViewState::new(), task_id).unwrap();
        assert_eq!(detail_task(&snapshot, found).unwrap().task.task_id, task_id);
    }
    let mut sorted_view = RuntimeViewState::new();
    sorted_view.task_sort = RuntimeTaskRowSort::MaximumPoll;
    let found = find_task(&snapshot, sorted_view, 1).unwrap();
    assert_eq!(found.task_selected, 1);
    let mut group_sorted_view = RuntimeViewState::new();
    group_sorted_view.task_type_sort = RuntimeTaskTypeSort::Total;
    group_sorted_view.task_type_sort_descending = false;
    let found = find_task(&snapshot, group_sorted_view, 3).unwrap();
    assert_eq!(found.asynchronous_task_selected, 0);
}

#[test]
fn empty_runtime_rendering_reports_each_unavailable_state() {
    let areas = [
        Rect::new(0, 0, 48, 4),
        Rect::new(0, 4, 48, 4),
        Rect::new(0, 8, 48, 4),
        Rect::new(48, 0, 48, 6),
        Rect::new(48, 6, 48, 6),
    ];
    let mut terminal = Terminal::new(TestBackend::new(96, 12)).unwrap();
    terminal
        .draw(|frame| {
            draw(
                frame,
                &MouseRows::default(),
                areas,
                None,
                Some("Runtime analysis unavailable."),
                RuntimeViewState::new(),
            );
        })
        .unwrap();
    insta::assert_snapshot!("runtime_analysis_unavailable", buffer_text(&terminal));
    assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::DarkGray));

    terminal
        .draw(|frame| {
            draw(frame, &MouseRows::default(), areas, None, None, RuntimeViewState::new());
        })
        .unwrap();
    insta::assert_snapshot!("runtime_without_capture", buffer_text(&terminal));

    let snapshot = prepare(Vec::new());
    terminal
        .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, RuntimeViewState::new()))
        .unwrap();
    insta::assert_snapshot!("runtime_without_retained_runtimes", buffer_text(&terminal));
    for area in areas {
        assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
    }

    terminal
        .draw(|frame| {
            draw(
                frame,
                &MouseRows::default(),
                [Rect::default(); 5],
                Some(&snapshot),
                None,
                RuntimeViewState::new(),
            );
        })
        .unwrap();
    assert!(terminal.backend().buffer().content().iter().all(|cell| cell.symbol() == " "));
}

#[test]
fn draw_capture_reports_missing_workers_groups_and_gated_details() {
    let areas = [
        Rect::new(0, 0, 60, 6),
        Rect::new(0, 6, 60, 6),
        Rect::new(60, 0, 60, 6),
        Rect::new(60, 6, 60, 6),
        Rect::new(0, 12, 120, 6),
    ];
    let mut terminal = Terminal::new(TestBackend::new(120, 18)).unwrap();

    let snapshot = capture();
    let mut view = RuntimeViewState::new();
    view.focus = RuntimeWorkersFocus::Blocking;
    terminal
        .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view))
        .unwrap();
    insta::assert_snapshot!("runtime_without_blocking_workers", buffer_text(&terminal));
    for area in areas.into_iter().skip(2) {
        assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
    }

    for index in [3, 4] {
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        draw_panel(&mut terminal, &MouseRows::default(), index, &snapshot, view);
        assert!(buffer_text(&terminal).contains("Select a worker."), "panel {index}");
    }

    assert!(detail_task(&snapshot, view).is_none());

    let snapshot = capture();
    view = RuntimeViewState::new();
    let mut task_view = view;
    task_view.group_selected_explicitly = true;
    task_view.detail_mode = RuntimeDetailMode::Task;

    for view in [view, task_view] {
        draw_panel(&mut terminal, &MouseRows::default(), 4, &snapshot, view);
        assert!(terminal.backend().buffer().content().iter().all(|cell| cell.symbol() == " "));
        assert!(
            snapshot
                .ui
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .group_detail
                .is_none()
        );
    }
}

#[test]
fn a_worker_without_retained_task_types_shows_each_empty_panel() {
    let snapshot = prepare(vec![runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0)]);
    let view = RuntimeViewState::new();
    let areas = [
        Rect::default(),
        Rect::default(),
        Rect::new(0, 0, 80, 5),
        Rect::new(0, 5, 80, 5),
        Rect::new(0, 10, 80, 5),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 15)).unwrap();

    terminal
        .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view))
        .unwrap();

    insta::assert_snapshot!("runtime_worker_without_task_types", buffer_text(&terminal));
    assert!(
        detail_task(
            &snapshot,
            RuntimeViewState {
                task_selected_explicitly: true,
                ..view
            }
        )
        .is_none()
    );
    for area in [areas[3], areas[4]] {
        assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
    }
}

#[test]
fn sort_cache_identifiers_are_dense_and_unique() {
    let worker_sorts = [
        RuntimeWorkerSort::ThreadId,
        RuntimeWorkerSort::State,
        RuntimeWorkerSort::Tasks,
        RuntimeWorkerSort::Polls,
        RuntimeWorkerSort::Parks,
        RuntimeWorkerSort::Unparks,
        RuntimeWorkerSort::MedianPoll,
        RuntimeWorkerSort::MaxPoll,
        RuntimeWorkerSort::AveragePollDelay,
        RuntimeWorkerSort::MaximumPollDelay,
        RuntimeWorkerSort::Runs,
        RuntimeWorkerSort::Succeeded,
        RuntimeWorkerSort::Canceled,
        RuntimeWorkerSort::Panicked,
        RuntimeWorkerSort::AverageQueue,
        RuntimeWorkerSort::MaximumQueue,
        RuntimeWorkerSort::AverageExecution,
        RuntimeWorkerSort::MaximumExecution,
    ];
    let type_sorts = [
        RuntimeTaskTypeSort::Location,
        RuntimeTaskTypeSort::BodySize,
        RuntimeTaskTypeSort::Total,
        RuntimeTaskTypeSort::Live,
        RuntimeTaskTypeSort::PollsOrRuns,
        RuntimeTaskTypeSort::AverageReadyOrQueue,
        RuntimeTaskTypeSort::MaximumReadyOrQueue,
        RuntimeTaskTypeSort::AverageDuration,
        RuntimeTaskTypeSort::MaximumDuration,
    ];
    let task_sorts = [
        RuntimeTaskRowSort::Task,
        RuntimeTaskRowSort::State,
        RuntimeTaskRowSort::Operations,
        RuntimeTaskRowSort::Polls,
        RuntimeTaskRowSort::MaximumPoll,
        RuntimeTaskRowSort::Queue,
        RuntimeTaskRowSort::Execution,
    ];
    let mut worker_indices = worker_sorts.map(worker_sort_index);
    let mut type_indices = type_sorts.map(task_type_sort_index);
    let mut task_indices = task_sorts.map(task_sort_index);
    worker_indices.sort_unstable();
    type_indices.sort_unstable();
    task_indices.sort_unstable();
    assert!(worker_indices.into_iter().eq(0..18));
    assert!(type_indices.into_iter().eq(0..9));
    assert!(task_indices.into_iter().eq(0..7));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the table-driven cases cover every task sort and identity tiebreaker"
)]
fn row_sorting_uses_direction_and_stable_identity_tiebreakers() {
    let worker_left = WorkerRow {
        thread_id: Some(2),
        polls: 1,
        ..WorkerRow::default()
    };
    let worker_right = WorkerRow {
        thread_id: Some(1),
        polls: 2,
        ..WorkerRow::default()
    };
    assert_eq!(
        compare_workers(&worker_left, &worker_right, RuntimeWorkerSort::Polls, false),
        Ordering::Less
    );
    assert_eq!(
        compare_workers(&worker_left, &worker_right, RuntimeWorkerSort::Polls, true),
        Ordering::Greater
    );
    let tied = WorkerRow { polls: 1, ..worker_right };
    assert_eq!(
        compare_workers(&worker_left, &tied, RuntimeWorkerSort::Polls, true),
        Ordering::Greater
    );

    let group_left = GroupRow {
        location: Some("src/b.rs:2:1".into()),
        tasks: 1,
        ..GroupRow::default()
    };
    let group_right = GroupRow {
        location: Some("src/a.rs:1:1".into()),
        tasks: 2,
        ..GroupRow::default()
    };
    assert_eq!(
        compare_groups(&group_left, &group_right, RuntimeTaskTypeSort::Total, false),
        Ordering::Less
    );
    assert_eq!(
        compare_groups(&group_left, &group_right, RuntimeTaskTypeSort::Total, true),
        Ordering::Greater
    );

    assert_eq!(optional(Some(1), Some(2)), Ordering::Less);
    assert_eq!(optional(Some(1), None), Ordering::Less);
    assert_eq!(optional(None, Some(1)), Ordering::Greater);
    assert_eq!(optional::<u8>(None, None), Ordering::Equal);

    let task_key = |id| TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(id).unwrap());
    let base = TaskRow {
        key: task_key(1),
        state: "same".into(),
        operations: 1,
        polls: 1,
        maximum_poll: Some(1),
        queue: Some(1),
        execution: Some(1),
    };
    let cases = [
        (
            RuntimeTaskRowSort::Task,
            TaskRow {
                key: task_key(2),
                ..base.clone()
            },
        ),
        (
            RuntimeTaskRowSort::State,
            TaskRow {
                state: "z".into(),
                ..base.clone()
            },
        ),
        (
            RuntimeTaskRowSort::Operations,
            TaskRow {
                operations: 2,
                ..base.clone()
            },
        ),
        (RuntimeTaskRowSort::Polls, TaskRow { polls: 2, ..base.clone() }),
        (
            RuntimeTaskRowSort::MaximumPoll,
            TaskRow {
                maximum_poll: Some(2),
                ..base.clone()
            },
        ),
        (
            RuntimeTaskRowSort::Queue,
            TaskRow {
                queue: Some(2),
                ..base.clone()
            },
        ),
        (
            RuntimeTaskRowSort::Execution,
            TaskRow {
                execution: Some(2),
                ..base.clone()
            },
        ),
    ];
    for (sort, right) in cases {
        assert_eq!(compare_tasks(&base, &right, sort, false), Ordering::Less, "{sort:?}");
        assert_eq!(compare_tasks(&base, &right, sort, true), Ordering::Greater, "{sort:?}");
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table-contract test checks all responsive row formatters and hotspot columns together"
)]
fn row_formatting_and_hotspots_match_visible_columns() {
    let worker = WorkerRow {
        thread_id: Some(7),
        display_name: "arty-async-7".into(),
        state: "Running".into(),
        tasks: 3,
        polls: 4,
        parks: 5,
        unparks: 6,
        median_poll: Some(1_000_000),
        maximum_poll: Some(10_000_000),
        average_poll_delay: Some(2_000_000),
        maximum_poll_delay: Some(10_000_000),
        poll_delay_samples: 3,
        runs: 8,
        succeeded: 9,
        canceled: 10,
        panicked: 11,
        average_queue: Some(12_000_000),
        maximum_queue: Some(50_000_000),
        average_execution: Some(14_000_000),
        maximum_execution: Some(1_000_000_000),
        ..WorkerRow::default()
    };
    let async_values = worker_columns(RuntimeWorkersFocus::Asynchronous, true, 145)
        .iter()
        .map(|column| (column.format)(&worker))
        .collect::<Vec<_>>();
    assert_eq!(
        async_values,
        [
            "arty-async-7",
            "Running",
            "3",
            "4",
            "5",
            "6",
            "1.00ms",
            "10.00ms",
            "2.00ms",
            "10.00ms",
        ]
    );
    let blocking_values = worker_columns(RuntimeWorkersFocus::Blocking, true, 145)
        .iter()
        .map(|column| (column.format)(&worker))
        .collect::<Vec<_>>();
    assert_eq!(
        blocking_values,
        [
            "arty-async-7",
            "Running",
            "8",
            "9",
            "10",
            "11",
            "5",
            "6",
            "12.00ms",
            "50.00ms",
            "14.00ms",
            "1.00s",
        ]
    );
    assert_eq!(
        worker_style(RuntimeWorkersFocus::Asynchronous, 145)(&worker, 7).fg,
        Some(Color::Yellow)
    );
    assert_eq!(
        worker_style(RuntimeWorkersFocus::Asynchronous, 145)(&worker, 9).fg,
        Some(Color::Yellow)
    );
    assert_eq!(worker_style(RuntimeWorkersFocus::Blocking, 145)(&worker, 9).fg, Some(Color::Yellow));
    assert_eq!(
        worker_style(RuntimeWorkersFocus::Blocking, 145)(&worker, 11).fg,
        Some(Color::Yellow)
    );
    assert_eq!(worker_style(RuntimeWorkersFocus::Blocking, 145)(&worker, 0), Style::default());

    let group = GroupRow {
        location: Some("src/task.rs:10:2".into()),
        body_size: Some(64),
        tasks: 20,
        active: 3,
        polls_or_runs: 3,
        average_wait: Some(2_000_000),
        maximum_wait: Some(50_000_000),
        wait_samples: 3,
        average_duration: Some(4_000_000),
        maximum_duration: Some(1_000_000_000),
        ..GroupRow::default()
    };
    let group_values = group_columns(true, true)
        .iter()
        .map(|column| (column.format)(&group))
        .collect::<Vec<_>>();
    assert_eq!(
        group_values,
        ["src/task.rs:10:2", "64", "20", "3", "3", "2.00ms", "50.00ms", "4.00ms", "1.00s"]
    );
    assert_eq!(group_style(true, true)(&group, 6).fg, Some(Color::Yellow));
    assert_eq!(group_style(true, true)(&group, 8).fg, Some(Color::Yellow));
    assert_eq!(group_style(true, true)(&group, 0), Style::default());

    let key = TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(9).unwrap());
    let task = TaskRow {
        key,
        state: "Waiting".into(),
        operations: 12,
        polls: 3,
        maximum_poll: Some(10_000_000),
        queue: Some(50_000_000),
        execution: Some(1_000_000_000),
    };
    assert_eq!(task_id(&task), "#9");
    assert_eq!(task_state_row(&task), "Waiting");
    assert_eq!(task_operations(&task), "12");
    assert_eq!(task_polls(&task), "3");
    assert_eq!(task_maximum_poll(&task), "10.00ms");
    assert_eq!(task_queue(&task), "50.00ms");
    assert_eq!(task_execution(&task), "1.00s");
    assert_eq!(task_style(&task, 3).fg, Some(Color::Yellow));
    assert_eq!(task_style(&task, 4).fg, Some(Color::Yellow));
    assert_eq!(task_style(&task, 0), Style::default());
    let poll_only = TaskRow {
        queue: None,
        execution: None,
        ..task.clone()
    };
    assert_eq!(task_style(&poll_only, 4).fg, Some(Color::Yellow));
    assert_eq!(task_style(&poll_only, 3), Style::default());
    let queue_only = TaskRow {
        maximum_poll: None,
        execution: None,
        ..task.clone()
    };
    assert_eq!(task_style(&queue_only, 3).fg, Some(Color::Yellow));
    assert_eq!(task_style(&queue_only, 4), Style::default());
    let execution_only = TaskRow {
        maximum_poll: None,
        queue: None,
        ..task.clone()
    };
    assert_eq!(task_style(&execution_only, 4).fg, Some(Color::Yellow));
    assert_eq!(task_style(&execution_only, 3), Style::default());
    let below_thresholds = TaskRow {
        maximum_poll: Some(9_999_999),
        queue: Some(49_999_999),
        execution: Some(249_999_999),
        ..task.clone()
    };
    assert_eq!(task_style(&below_thresholds, 3), Style::default());
    assert_eq!(task_style(&below_thresholds, 4), Style::default());
    let exact_execution = TaskRow {
        maximum_poll: None,
        queue: None,
        execution: Some(250_000_000),
        ..task
    };
    assert_eq!(task_style(&exact_execution, 4).fg, Some(Color::Yellow));

    assert_eq!(worker_display_name_row(&WorkerRow::default()), "unassigned");
    assert_eq!(group_location(&GroupRow::default()), "not captured");
    assert_eq!(group_body(&GroupRow::default()), "-");
    assert_eq!(group_tasks(&GroupRow::default()), "0");
    assert_eq!(group_active(&GroupRow::default()), "0");
    assert_eq!(group_polls(&GroupRow::default()), "0");
    assert_eq!(group_average_wait(&GroupRow::default()), "-");
    assert_eq!(group_maximum_wait(&GroupRow::default()), "-");
    assert_eq!(group_average_duration(&GroupRow::default()), "-");
    assert_eq!(group_maximum_duration(&GroupRow::default()), "-");
    assert_eq!(optional_duration(None), "-");

    let async_group = GroupRow {
        maximum_wait: Some(10_000_000),
        maximum_duration: Some(10_000_000),
        wait_samples: 3,
        polls_or_runs: 3,
        ..GroupRow::default()
    };
    assert_eq!(group_style(false, true)(&async_group, 6).fg, Some(Color::Yellow));
    assert_eq!(group_style(false, true)(&async_group, 8).fg, Some(Color::Yellow));
    assert_eq!(group_style(false, false)(&async_group, 5).fg, Some(Color::Yellow));
    assert_eq!(group_hotspot_columns(&async_group, false, false), [(usize::MAX, false), (5, true)]);
}

#[test]
fn summaries_preserve_outcomes_durations_and_windows() {
    let summary = duration_summary([Duration::from_nanos(2), Duration::from_nanos(5)]);
    assert_eq!(
        summary,
        DurationSummary {
            samples: 2,
            total_nanos: 7,
            max_nanos: Some(5),
        }
    );
    assert_eq!(duration_summary([]), DurationSummary::default());

    let mut outcomes = TaskOutcomeSummary::default();
    for state in [
        TaskState::Unknown,
        TaskState::Queued,
        TaskState::Running,
        TaskState::Waiting,
        TaskState::Completed,
        TaskState::Cancelled,
        TaskState::Panicked,
    ] {
        observe_outcome(&mut outcomes, &state);
    }
    assert_eq!(
        outcomes,
        TaskOutcomeSummary {
            tasks: 7,
            active: 3,
            completed: 1,
            canceled: 1,
            panicked: 1,
            workers: 0,
        }
    );

    let mut window = None;
    extend_window(&mut window, Interval { start: 10, end: 20 });
    extend_window(&mut window, Interval { start: 5, end: 15 });
    extend_window(&mut window, Interval { start: 25, end: 30 });
    assert_eq!(window, Some(TimeWindow { start: 5, end: 30 }));
    assert_eq!(duration_nanos(Duration::from_nanos(17)), 17);
    assert_eq!(duration_nanos(Duration::MAX), u64::MAX);
    assert_eq!(signed_duration(0), jiff::SignedDuration::from_nanos_i128(0));
    assert_eq!(signed_duration(17), jiff::SignedDuration::from_nanos_i128(17));
    assert_eq!(directed(Ordering::Less, false), Ordering::Less);
    assert_eq!(directed(Ordering::Less, true), Ordering::Greater);
    assert_eq!(task_kind(&TaskKind::Asynchronous), RuntimeTaskKind::Asynchronous);
    assert_eq!(task_kind(&TaskKind::Blocking), RuntimeTaskKind::Blocking);
    assert_eq!(task_kind(&TaskKind::Unknown), RuntimeTaskKind::Unknown);
}

#[test]
fn blocking_worker_group_and_task_summaries_keep_recorded_metrics() {
    let snapshot = blocking_capture();
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let worker = runtime.workers().iter().find(|worker| is_blocking(worker)).unwrap();
    let group = worker
        .task_groups()
        .iter()
        .find(|group| group.kind() == &TaskKind::Blocking)
        .unwrap();
    let task = group.tasks().next().unwrap();

    let row = worker_row(0, worker);
    assert_eq!((row.runs, row.succeeded, row.canceled, row.panicked), (1, 1, 0, 0));
    assert_eq!((row.average_queue, row.maximum_queue), (Some(7), Some(7)));
    assert_eq!((row.average_execution, row.maximum_execution), (Some(10), Some(10)));
    let task_row = task_row(&snapshot, task, worker.key().thread_id());
    assert_eq!(task_row.state, "Completed");
    assert_eq!(task_row.operations, 0);
    assert_eq!(task_row.polls, 0);
    assert_eq!(task_row.queue, Some(7));
    assert_eq!(task_row.execution, Some(10));

    let GroupDetail::Blocking(group_summary) = group_detail(group) else {
        panic!("blocking group must produce blocking details");
    };
    let blocking_row = group_row(4, group);
    assert_eq!(blocking_row.group_index, 4);
    assert_eq!(blocking_row.polls_or_runs, 1);
    assert_eq!(blocking_row.average_wait, Some(7));
    assert_eq!(blocking_row.average_duration, Some(10));
    assert_eq!(group_summary.location.as_deref(), Some("src/task_18.rs:18:1"));
    assert_eq!(group_summary.body_size_bytes, Some(64));
    assert_eq!(group_summary.outcomes.completed, 1);
    assert_eq!(group_summary.outcomes.workers, 1);
    assert_eq!(group_summary.executions, 1);
    assert_eq!(
        group_summary.queue_time,
        DurationSummary {
            samples: 1,
            total_nanos: 7,
            max_nanos: Some(7),
        }
    );
    assert_eq!(
        group_summary.execution_time,
        DurationSummary {
            samples: 1,
            total_nanos: 10,
            max_nanos: Some(10),
        }
    );
    assert_eq!(group_summary.queue_samples, [7]);
    assert_eq!(group_summary.execution_samples, [10]);

    let task_summary = task_summary(&snapshot, task, worker.key().thread_id(), true, true);
    assert_eq!(task_summary.kind, RuntimeTaskKind::Blocking);
    assert!(task_summary.blocking.started);
    assert_eq!(task_summary.blocking.queue_time, Some(Duration::from_nanos(7)));
    assert_eq!(task_summary.blocking.execution_duration, Some(Duration::from_nanos(10)));

    let worker_index = runtime
        .workers()
        .iter()
        .position(|candidate| candidate.key() == worker.key())
        .unwrap();
    let worker_summary = worker_detail(&snapshot, runtime, worker_index);
    assert_eq!(worker_summary.runtime_id, runtime.id().get());
    assert_eq!(worker_summary.runtime_name, runtime.name());
    assert_eq!(worker_summary.thread_id, worker.key().thread_id().map(ThreadId::get));
    assert_eq!(worker_summary.role, format!("{:?}", worker.kind()));
    assert_eq!(
        worker_summary.state,
        worker.state().map_or_else(|| "Unknown".into(), |state| format!("{state:?}"))
    );
    assert_eq!(
        worker_summary.thread_id,
        worker.thread_id().map(seismograph::recorder::thread::ThreadId::get)
    );
    assert_eq!(worker_summary.current_task, worker.current_task().map(TaskId::get));
    assert_eq!(worker_summary.observed_tasks, 1);
    assert_eq!(worker_summary.blocking.executions, 1);
    assert_eq!(worker_summary.blocking.succeeded, 1);
    assert_eq!(worker_summary.window, Some(TimeWindow { start: 10, end: 20 }));
}

#[test]
fn blocking_worker_classification_uses_recorded_execution() {
    let role_only = prepare(vec![runtime_event(1, 1, EventKind::WorkerStarted, 3, Some(3), 0, 2, 0)]);
    let role_worker = &role_only.model().runtime().runtimes()[0].workers()[0];
    assert_eq!(role_worker.kind(), &WorkerKind::Unknown);
    assert_eq!(role_worker.summary().executions, 0);
    assert!(!is_blocking(role_worker));

    let execution_only = prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 3, Some(3), 0, 1, 0),
        runtime_event(2, 2, EventKind::BlockingTaskStarted, 8, Some(3), 18, 1, 0),
        runtime_event(3, 3, EventKind::BlockingTaskCompleted, 8, Some(3), 18, 1, 0),
    ]);
    let execution_worker = &execution_only.model().runtime().runtimes()[0].workers()[0];
    assert_eq!(execution_worker.kind(), &WorkerKind::Blocking);
    assert_eq!(execution_worker.summary().executions, 1);
    assert!(is_blocking(execution_worker));

    let blocking_found = find_task(&blocking_capture(), RuntimeViewState::new(), 8).unwrap();
    assert_eq!(blocking_found.focus, RuntimeWorkersFocus::Blocking);

    let mixed = mixed_worker_capture();
    let runtime = &mixed.model().runtime().runtimes()[0];
    let worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().thread_id().is_some_and(|id| id.get() == 1))
        .unwrap();
    assert_eq!(worker.kind(), &WorkerKind::Unknown);
    assert!(is_blocking(worker));
    assert_eq!(groups(worker, RuntimeWorkersFocus::Asynchronous).count(), 1);
    assert_eq!(groups(worker, RuntimeWorkersFocus::Blocking).count(), 1);
    assert_eq!(workers(runtime, RuntimeWorkersFocus::Asynchronous).count(), 1);
    assert_eq!(workers(runtime, RuntimeWorkersFocus::Blocking).count(), 1);

    let mut grid = Grid::default();
    let mut view = RuntimeViewState::new();
    let mut workers_grid = Grid::default();
    assert_eq!(load_workers(&mut workers_grid, &mixed, runtime, view).rows()[0].thread_id, Some(1));
    assert_eq!(
        find_task(&mixed, RuntimeViewState::new(), 1).unwrap().focus,
        RuntimeWorkersFocus::Asynchronous
    );
    assert_eq!(
        find_task(&mixed, RuntimeViewState::new(), 2).unwrap().focus,
        RuntimeWorkersFocus::Blocking
    );
    view.focus = RuntimeWorkersFocus::Blocking;
    assert_eq!(load_workers(&mut workers_grid, &mixed, runtime, view).rows()[0].thread_id, Some(1));
    view.focus = RuntimeWorkersFocus::Asynchronous;
    let async_page = load_groups(&mut grid, runtime, worker, view);
    assert_eq!(async_page.rows()[0].location.as_deref(), Some("src/task_17.rs:17:1"));
    let async_group = worker
        .task_groups()
        .iter()
        .find(|group| group.kind() == &TaskKind::Asynchronous)
        .unwrap();
    view.focus = RuntimeWorkersFocus::Blocking;
    let blocking_page = load_groups(&mut grid, runtime, worker, view);
    assert_eq!(blocking_page.rows()[0].location.as_deref(), Some("src/task_17.rs:17:1"));
    let blocking_group = worker
        .task_groups()
        .iter()
        .find(|group| group.kind() == &TaskKind::Blocking)
        .unwrap();
    let mut tasks_grid = Grid::default();
    view.focus = RuntimeWorkersFocus::Asynchronous;
    assert_eq!(
        load_tasks(&mut tasks_grid, &mixed, runtime, worker, async_group, view).rows()[0]
            .key
            .task_id()
            .get(),
        1
    );
    view.focus = RuntimeWorkersFocus::Blocking;
    assert_eq!(
        load_tasks(&mut tasks_grid, &mixed, runtime, worker, blocking_group, view).rows()[0]
            .key
            .task_id()
            .get(),
        2
    );

    let frame_area = Rect::new(0, 0, 120, 20);
    let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
    let mouse = MouseRows::default();
    mouse.begin(frame_area);
    terminal
        .draw(|frame| {
            let [workers, groups] = Layout::vertical([Constraint::Length(10); 2]).areas(frame.area());
            draw(
                frame,
                &mouse,
                [workers, Rect::default(), groups, Rect::default(), Rect::default()],
                Some(&mixed),
                None,
                view,
            );
        })
        .unwrap();
    insta::assert_snapshot!("runtime_mixed_worker_blocking_view", buffer_text(&terminal));
    assert_eq!(mouse.at(frame_area, 2, 12), Some((ListTarget::BlockingTaskGroups, 0)));

    let found = find_task(&mixed, RuntimeViewState::new(), 2).unwrap();
    assert_eq!(found.focus, RuntimeWorkersFocus::Blocking);
    assert_eq!(detail_task(&mixed, found).unwrap().task.task_id, 2);
}

#[test]
fn worker_detail_preserves_active_task_and_park_activity() {
    let snapshot = active_worker_capture();
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let detail = worker_detail(&snapshot, runtime, 0);
    let row = worker_row(7, &runtime.workers()[0]);
    assert_eq!(row.worker_index, 7);
    assert_eq!(row.state, "Running");
    assert_eq!(detail.thread_id, Some(1));
    assert_eq!(detail.current_task, Some(7));
    assert_eq!(detail.park_events, 1);
    assert_eq!(detail.unpark_events, 1);
    assert_eq!(detail.observed_tasks, 1);
    assert_eq!(detail.metrics.poll_count, 0);
    assert_eq!(detail.blocking, BlockingWorkerSummary::default());

    let outcomes = blocking_outcome_capture();
    let runtime = &outcomes.model().runtime().runtimes()[0];
    let detail = worker_detail(&outcomes, runtime, 0);
    assert_eq!(detail.blocking.executions, 3);
    assert_eq!(detail.blocking.succeeded, 1);
    assert_eq!(detail.blocking.canceled, 1);
    assert_eq!(detail.blocking.panicked, 1);
    assert_eq!(detail.blocking.queue_time.samples, 3);
    assert_eq!(detail.blocking.execution_time.samples, 3);

    let unknown = prepare(vec![runtime_event(1, 1, EventKind::BlockingTaskStarted, 8, Some(7), 18, 0, 0)]);
    let runtime = &unknown.model().runtime().runtimes()[0];
    let worker = &runtime.workers()[0];
    assert_eq!(worker_row(0, worker).state, "Unknown");
    let detail = worker_detail(&unknown, runtime, 0);
    assert_eq!(detail.role, "Blocking");
    assert_eq!(detail.state, "Unknown");
}

#[test]
fn task_rows_and_find_task_keep_first_execution_worker() {
    let snapshot = prepare(vec![
        runtime_event_for(1, 1, 1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event_for(1, 2, 1, 2, EventKind::WorkerStarted, 2, Some(2), 0, 1, 0),
        runtime_event_for(1, 3, 1, 3, EventKind::WorkerStarted, 3, Some(3), 0, 1, 0),
        runtime_event_for(1, 1, 2, 4, EventKind::TaskSpawned, 8, Some(1), 0, 17, 0),
        runtime_event_for(1, 2, 2, 5, EventKind::TaskPollStarted, 8, Some(2), 17, 0, 0),
        runtime_event_for(1, 2, 3, 6, EventKind::TaskPollFinished, 8, Some(2), 17, 1, 0),
        runtime_event_for(1, 1, 3, 7, EventKind::TaskReady, 8, None, 17, 0, 0),
        runtime_event_for(1, 3, 2, 8, EventKind::TaskPollStarted, 8, Some(3), 17, 0, 0),
        runtime_event_for(1, 3, 3, 9, EventKind::TaskPollFinished, 8, Some(3), 17, 1, 0),
        runtime_event_for(1, 1, 4, 10, EventKind::TaskReady, 8, None, 17, 0, 0),
        runtime_event_for(1, 3, 4, 11, EventKind::TaskPollStarted, 8, Some(3), 17, 0, 0),
        runtime_event_for(1, 3, 5, 16, EventKind::TaskPollFinished, 8, Some(3), 17, 5, 0),
        runtime_event_for(1, 1, 5, 17, EventKind::TaskSpawned, 9, Some(1), 0, 18, 0),
        runtime_event_for(1, 1, 6, 18, EventKind::TaskSpawned, 10, Some(1), 0, 19, 0),
        runtime_event_for(1, 1, 7, 19, EventKind::TaskPollStarted, 10, Some(1), 19, 0, 0),
        runtime_event_for(1, 1, 8, 20, EventKind::TaskPollFinished, 10, Some(1), 19, 1, 0),
    ]);
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let migrating = runtime.tasks().find(|task| task.key().task_id().get() == 8).unwrap();
    let local = task_row(&snapshot, migrating, Some(ThreadId::new(3)));
    assert_eq!(local.polls, 2);
    assert_eq!(local.maximum_poll, Some(5));

    let found = find_task(&snapshot, RuntimeViewState::new(), 8).unwrap();
    let workers = sorted_workers(&snapshot, runtime, found);
    assert_eq!(workers[found.asynchronous_selected].key().thread_id().map(ThreadId::get), Some(2));
}

#[test]
fn stack_formatting_uses_symbols_and_falls_back_to_addresses() {
    let mut spawned = runtime_event(1, 1, EventKind::TaskSpawned, 8, None, 17, 17, 0);
    spawned.call_stack = vec![
        Address::new(0x1000),
        Address::new(0x2000),
        Address::new(0x3000),
        Address::new(0x4000),
    ];
    let snapshot = super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = vec![spawned];
            value
        };
        value.symbols = vec![
            {
                let mut value = Symbol::new(Address::new(0x1000));
                value.name = Some("app::spawn".into());
                value.filename = Some("src/task.rs".into());
                value.line = Some(12);
                value.column = Some(3);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x2000));
                value.filename = Some("src/unknown.rs".into());
                value.line = Some(20);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x4000));
                value.name = Some("plain::symbol".into());
                value
            },
        ];
        value
    })
    .unwrap();
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let task = runtime.tasks().next().unwrap();
    assert_eq!(
        task_summary(&snapshot, task, None, false, true).spawn_stack,
        [
            "app::spawn (src/task.rs:12:3)",
            "<unknown> (src/unknown.rs:20)",
            "0x3000",
            "plain::symbol",
        ]
    );
    assert!(task_summary(&snapshot, task, None, false, false).spawn_stack.is_empty());
}

#[test]
fn source_locations_format_exactly_and_prevent_redundant_ancestor_stacks() {
    let mut parent = runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 0, 17, 0);
    parent.call_stack = vec![Address::new(0x1000)];
    let snapshot = super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = vec![
                runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
                parent.location(seismograph::Location::new("src/task.rs", 4, 5)),
                runtime_event(3, 3, EventKind::TaskPollStarted, 1, None, 17, 0, 0).location(seismograph::Location::new(
                    "src/task.rs",
                    4,
                    5,
                )),
                runtime_event(4, 4, EventKind::TaskPollFinished, 1, None, 17, 0, 0).location(seismograph::Location::new(
                    "src/task.rs",
                    4,
                    5,
                )),
                runtime_event(5, 5, EventKind::TaskSpawned, 2, None, 1, 18, 0),
                runtime_event(6, 6, EventKind::TaskPollStarted, 2, Some(1), 18, 0, 0),
                runtime_event(7, 7, EventKind::TaskPollFinished, 2, Some(1), 18, 0, 0),
            ];
            value
        };
        value.symbols = vec![{
            let mut value = Symbol::new(Address::new(0x1000));
            value.name = Some("app::parent".into());
            value.filename = Some("src/parent.rs".into());
            value.line = Some(12);
            value.column = Some(3);
            value
        }];
        value
    })
    .unwrap();
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let parent_view = find_task(&snapshot, RuntimeViewState::new(), 1).unwrap();
    assert_eq!(
        detail_task_visible(&snapshot, parent_view, false, true).unwrap().task.spawn_stack,
        ["app::parent (src/parent.rs:12:3)"]
    );
    assert!(
        detail_task_visible(&snapshot, parent_view, false, false)
            .unwrap()
            .task
            .spawn_stack
            .is_empty()
    );
    let group = runtime.workers()[0]
        .task_groups()
        .iter()
        .find(|group| group.location().is_some_and(|loc| loc.file() == "src/task.rs"))
        .unwrap();
    assert_eq!(group_row(0, group).location.as_deref(), Some("src/task.rs:4:5"));

    let view = find_task(&snapshot, RuntimeViewState::new(), 2).unwrap();
    let detail = detail_task_visible(&snapshot, view, false, true).unwrap();
    assert_eq!(detail.ancestors.len(), 1);
    assert_eq!(detail.ancestors[0].location.as_deref(), Some("src/task.rs:4:5"));
    assert!(detail.ancestors[0].spawn_stack.is_empty());
    assert_eq!(detail.ancestors[0].metrics, ExecutionMetrics::default());

    let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
    draw_panel(&mut terminal, &MouseRows::default(), 2, &snapshot, RuntimeViewState::new());
    insta::assert_snapshot!("runtime_task_type_recorded_source_location", buffer_text(&terminal));
}

#[test]
fn find_task_resets_dependent_navigation_and_reports_missing_ids() {
    let snapshot = capture();
    let mut view = RuntimeViewState::new();
    view.runtime_selected = 7;
    view.focus = RuntimeWorkersFocus::Blocking;
    view.section = RuntimeSectionFocus::TaskTypes;
    view.asynchronous_selected = 4;
    view.blocking_selected = 5;
    view.asynchronous_task_selected = 6;
    view.blocking_task_selected = 7;
    view.task_selected = 8;
    view.selected_poll = Some((1, 2, 3));
    view.detail_mode = RuntimeDetailMode::Events;
    view.activity_scroll = 9;
    view.events.event_selected = 10;

    let found = find_task(&snapshot, view, u64::MAX - 1).unwrap();
    assert_eq!(found.runtime_selected, 0);
    assert_eq!(found.focus, RuntimeWorkersFocus::Asynchronous);
    assert_eq!(found.asynchronous_selected, 0);
    assert_eq!(found.asynchronous_task_selected, 0);
    assert_eq!(found.task_selected, 29);
    assert_eq!(found.selected_poll, None);
    assert_eq!(found.section, RuntimeSectionFocus::GroupTasks);
    assert!(found.group_selected_explicitly);
    assert!(found.task_selected_explicitly);
    assert_eq!(found.detail_mode, RuntimeDetailMode::Task);
    assert_eq!(found.activity_scroll, 0);
    assert_eq!(found.events.event_selected, 0);

    assert_eq!(
        find_task(&snapshot, RuntimeViewState::new(), 123_456).unwrap_err(),
        "Task #123456 is not retained in this snapshot."
    );

    let unknown = prepare(vec![runtime_event(1, 1, EventKind::TransferStarted, 99, None, 42, 0, 0)]);
    assert_eq!(
        find_task(&unknown, RuntimeViewState::new(), 42).unwrap_err(),
        "Task #42 has no retained async or blocking category."
    );
}

#[test]
fn parent_hierarchy_and_async_group_details_use_retained_model_data() {
    let snapshot = prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 0, 17, 33),
        runtime_event(3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 1),
        runtime_event(4, 5, EventKind::TaskPollFinished, 1, Some(1), 17, 2, 0),
        runtime_event(5, 6, EventKind::TaskSpawned, 2, None, 1, 17, 33),
        runtime_event(6, 7, EventKind::TaskPollStarted, 2, Some(1), 17, 0, 1),
        runtime_event(7, 10, EventKind::TaskPollFinished, 2, Some(1), 17, 3, 0),
    ]);
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let worker = &runtime.workers()[0];
    let group = worker
        .task_groups()
        .iter()
        .find(|group| group.kind() == &TaskKind::Asynchronous)
        .unwrap();
    let child = group.tasks().find(|task| task.key().task_id().get() == 2).unwrap();
    let worker_row = worker_row(0, worker);
    assert_eq!(worker_row.thread_id, Some(1));
    assert_eq!(worker_row.tasks, 2);
    assert_eq!(worker_row.polls, 2);
    assert_eq!(worker_row.maximum_poll, Some(3));
    let group_row = group_row(0, group);
    assert_eq!(group_row.location.as_deref(), Some("src/task_17.rs:17:1"));
    assert_eq!(group_row.body_size, Some(32));
    assert_eq!(group_row.tasks, 2);
    assert_eq!(group_row.active, 2);
    assert_eq!(group_row.polls_or_runs, 2);
    assert_eq!(group_row.maximum_duration, Some(3));
    let child_row = task_row(&snapshot, child, worker.key().thread_id());
    assert_eq!(child_row.state, "Waiting");
    assert_eq!(child_row.operations, 0);
    assert_eq!(child_row.polls, 1);
    assert_eq!(child_row.maximum_poll, Some(3));
    assert_eq!(child_row.queue, None);
    assert_eq!(child_row.execution, None);
    let child_summary = task_summary(&snapshot, child, worker.key().thread_id(), true, true);
    assert_eq!(child_summary.parent_id, Some(1));
    assert_eq!(child_summary.future_size_bytes, Some(32));
    assert_eq!(child_summary.operations, 0);
    assert_eq!(child_summary.metrics.poll_count, 1);
    assert_eq!(child_summary.metrics.max_poll_nanos, Some(3));
    let GroupDetail::Asynchronous(group_summary) = group_detail(group) else {
        panic!("asynchronous group must produce asynchronous details");
    };
    assert_eq!(group_summary.location.as_deref(), Some("src/task_17.rs:17:1"));
    assert_eq!(group_summary.outcomes.tasks, 2);
    assert_eq!(group_summary.outcomes.active, 2);
    assert_eq!(group_summary.outcomes.workers, 1);
    assert_eq!(group_summary.polls, 2);
    assert_eq!(
        group_summary.ready_time,
        DurationSummary {
            samples: 2,
            total_nanos: 2,
            max_nanos: Some(1),
        }
    );
    assert_eq!(
        group_summary.poll_time,
        DurationSummary {
            samples: 2,
            total_nanos: 5,
            max_nanos: Some(3),
        }
    );
    assert_eq!(group_summary.poll_samples, [2, 3]);

    let view = find_task(&snapshot, RuntimeViewState::new(), 2).unwrap();
    let detail = detail_task_visible(&snapshot, view, true, true).unwrap();
    assert_eq!(detail.ancestors.len(), 1);
    assert_eq!(detail.ancestors[0].task_id, 1);
    assert_eq!(detail.ancestors[0].future_size_bytes, Some(32));
    assert_eq!(detail.ancestors[0].metrics, ExecutionMetrics::default());
    let without_hierarchy = detail_task_visible(&snapshot, view, true, false).unwrap();
    assert!(without_hierarchy.ancestors.is_empty());
}

#[test]
fn ancestor_queries_stop_at_cycles_and_missing_parents() {
    let snapshot = prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 2, 17, 0),
        runtime_event(3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 0),
        runtime_event(4, 4, EventKind::TaskPollFinished, 1, Some(1), 17, 1, 0),
        runtime_event(5, 5, EventKind::TaskSpawned, 2, None, 1, 18, 0),
        runtime_event(6, 6, EventKind::TaskPollStarted, 2, Some(1), 18, 0, 0),
        runtime_event(7, 7, EventKind::TaskPollFinished, 2, Some(1), 18, 1, 0),
        runtime_event(8, 8, EventKind::TaskSpawned, 3, None, 99, 19, 0),
        runtime_event(9, 9, EventKind::TaskPollStarted, 3, Some(1), 19, 0, 0),
        runtime_event(10, 10, EventKind::TaskPollFinished, 3, Some(1), 19, 1, 0),
    ]);
    let cycle_view = find_task(&snapshot, RuntimeViewState::new(), 1).unwrap();
    let cycle = detail_task_visible(&snapshot, cycle_view, false, true).unwrap();
    assert_eq!(cycle.ancestors.len(), 1);
    assert_eq!(cycle.ancestors[0].task_id, 2);
    assert_eq!(cycle.ancestors[0].parent_id, Some(1));

    let missing_view = find_task(&snapshot, RuntimeViewState::new(), 3).unwrap();
    assert!(
        detail_task_visible(&snapshot, missing_view, false, true)
            .unwrap()
            .ancestors
            .is_empty()
    );

    let chain = prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 2, 17, 0),
        runtime_event(3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 0),
        runtime_event(4, 4, EventKind::TaskPollFinished, 1, Some(1), 17, 1, 0),
        runtime_event(5, 5, EventKind::TaskSpawned, 2, None, 3, 18, 0),
        runtime_event(6, 6, EventKind::TaskPollStarted, 2, Some(1), 18, 0, 0),
        runtime_event(7, 7, EventKind::TaskPollFinished, 2, Some(1), 18, 1, 0),
        runtime_event(8, 8, EventKind::TaskSpawned, 3, None, 0, 19, 0),
        runtime_event(9, 9, EventKind::TaskPollStarted, 3, Some(1), 19, 0, 0),
        runtime_event(10, 10, EventKind::TaskPollFinished, 3, Some(1), 19, 1, 0),
    ]);
    let view = find_task(&chain, RuntimeViewState::new(), 1).unwrap();
    let detail = detail_task_visible(&chain, view, false, true).unwrap();
    assert_eq!(detail.ancestors.iter().map(|ancestor| ancestor.task_id).collect::<Vec<_>>(), [2, 3]);
}

#[test]
fn full_runtime_render_shows_async_and_blocking_metrics() {
    let mut terminal = Terminal::new(TestBackend::new(180, 50)).unwrap();
    let mouse = MouseRows::default();
    for (snapshot, focus, name) in [
        (capture(), RuntimeWorkersFocus::Asynchronous, "runtime_full_async"),
        (blocking_capture(), RuntimeWorkersFocus::Blocking, "runtime_full_blocking"),
    ] {
        let mut view = RuntimeViewState::new();
        view.focus = focus;
        view.group_selected_explicitly = true;
        terminal
            .draw(|frame| {
                let areas = Layout::vertical([
                    Constraint::Length(10),
                    Constraint::Length(8),
                    Constraint::Length(10),
                    Constraint::Length(10),
                    Constraint::Min(0),
                ])
                .areas(frame.area());
                draw(frame, &mouse, areas, Some(&snapshot), None, view);
            })
            .unwrap();
        insta::assert_snapshot!(name, buffer_text(&terminal));
        assert_eq!(terminal.backend().buffer()[(0, 38)].style().fg, Some(Color::Cyan));
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one chronological fixture verifies task, group, worker, interval, and histogram metrics"
)]
fn scheduling_metrics_include_activation_without_attaching_it_to_the_first_poll() {
    let snapshot = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::default();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = vec![
                runtime_event(1, 0, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
                runtime_event(2, 5_000_000, EventKind::TaskSpawned, 7, None, 0, 17, 0),
                runtime_event(3, 20_000_000, EventKind::TaskPollStarted, 7, Some(1), 17, 0, 1),
                runtime_event(4, 21_000_000, EventKind::TaskPollFinished, 7, Some(1), 17, 1_000_000, 0),
                runtime_event(5, 27_000_000, EventKind::TaskReady, 7, None, 17, 0, 0),
                runtime_event(6, 28_000_000, EventKind::TaskPollStarted, 7, Some(1), 17, 0, 0),
                runtime_event(7, 29_000_000, EventKind::TaskPollFinished, 7, Some(1), 17, 1_000_000, 0),
                runtime_event(8, 18_000_000, EventKind::TaskSpawned, 8, None, 0, 17, 0),
                runtime_event(9, 30_000_000, EventKind::TaskPollStarted, 8, Some(1), 17, 0, 1),
            ];
            value
        };
        value
    })
    .unwrap();
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let worker = &runtime.workers()[0];
    let group = &worker.task_groups()[0];
    let metrics = task_metrics(group.tasks().next().unwrap(), worker.key().thread_id());
    assert_eq!(&*metrics.ready_samples, &[15_000_000, 1_000_000]);
    assert_eq!(
        &*metrics.ready,
        &[
            Interval {
                start: 5_000_000,
                end: 20_000_000
            },
            Interval {
                start: 27_000_000,
                end: 28_000_000
            }
        ]
    );
    assert_eq!(metrics.poll_executions[0].poll_delay, None);
    assert_eq!(metrics.poll_executions[1].poll_delay, Some(Duration::from_millis(1)));
    assert_eq!(
        metrics.polls,
        [
            Interval {
                start: 20_000_000,
                end: 21_000_000,
            },
            Interval {
                start: 28_000_000,
                end: 29_000_000,
            },
        ]
    );
    assert_eq!(
        metrics.poll_executions.iter().map(|poll| poll.identity).collect::<Vec<_>>(),
        [
            Some(PollIdentity {
                thread_id: 1,
                finish_sequence: 4,
            }),
            Some(PollIdentity {
                thread_id: 1,
                finish_sequence: 7,
            }),
        ]
    );
    let detail = worker_detail(&snapshot, runtime, 0);
    assert_eq!(detail.poll_delay_samples, [15_000_000, 1_000_000, 12_000_000]);
    assert_eq!(
        detail.poll_delay,
        DurationSummary {
            samples: 3,
            total_nanos: 28_000_000,
            max_nanos: Some(15_000_000),
        }
    );
    assert_eq!(detail.ready_time, detail.poll_delay);
    assert_eq!(detail.metrics.poll_count, 2);
    assert_eq!(detail.metrics.max_poll_nanos, Some(1_000_000));
    assert_eq!(detail.metrics.median_poll_nanos, Some(1_000_000));
    assert_eq!(detail.metrics.ready_samples.as_ref(), [15_000_000, 1_000_000, 12_000_000]);
    assert_eq!(
        detail.metrics.ready.as_ref(),
        [Interval {
            start: 5_000_000,
            end: 30_000_000,
        }]
    );
    let GroupDetail::Asynchronous(group_detail) = group_detail(group) else {
        panic!("asynchronous group must produce asynchronous details");
    };
    assert_eq!(
        group_detail.ready_time,
        DurationSummary {
            samples: 3,
            total_nanos: 28_000_000,
            max_nanos: Some(15_000_000),
        }
    );
    assert_eq!(
        detail.window,
        Some(TimeWindow {
            start: 5_000_000,
            end: 30_000_000
        })
    );
    // Three waits cross the highlight threshold even though only two polls finished.
    assert_eq!(
        worker_style(RuntimeWorkersFocus::Asynchronous, 145)(&worker_row(0, worker), 9).fg,
        Some(Color::Yellow)
    );
    assert_eq!(group_style(false, true)(&group_row(0, group), 6).fg, Some(Color::Yellow));
}

#[test]
fn down_key_crosses_runtime_list_page_boundaries() {
    let mut terminal = Terminal::new(TestBackend::new(180, 8)).unwrap();
    let render = |terminal: &mut Terminal<TestBackend>, app: &App, panel| {
        let Screen::Offline {
            snapshot: Some(snapshot), ..
        } = &app.screen
        else {
            panic!("expected an offline capture");
        };
        draw_panel(terminal, &app.panels.rows, panel, snapshot, app.runtime_view);
    };
    for (snapshot, section, panel, name) in [
        (many_workers_capture(), RuntimeSectionFocus::Workers, 0, "workers"),
        (many_groups_capture(), RuntimeSectionFocus::TaskTypes, 2, "groups"),
        (capture(), RuntimeSectionFocus::GroupTasks, 3, "tasks"),
    ] {
        let mut app = offline_runtime_app(snapshot);
        app.runtime_view.section = section;
        match section {
            RuntimeSectionFocus::Workers => app.runtime_view.asynchronous_selected = 24,
            RuntimeSectionFocus::TaskTypes => app.runtime_view.asynchronous_task_selected = 24,
            RuntimeSectionFocus::GroupTasks => {
                app.runtime_view.task_sort = RuntimeTaskRowSort::Queue;
                app.runtime_view.group_selected_explicitly = true;
                app.runtime_view.task_selected = 24;
            }
        }
        render(&mut terminal, &app, panel);
        insta::assert_snapshot!(format!("runtime_{name}_before_page_boundary"), buffer_text(&terminal));
        app.handle_key(KeyCode::Down);
        render(&mut terminal, &app, panel);
        insta::assert_snapshot!(format!("runtime_{name}_next_page"), buffer_text(&terminal));
        let first_row = if section == RuntimeSectionFocus::Workers { 3 } else { 2 };
        assert_eq!(
            terminal.backend().buffer()[(2, first_row)].style().bg,
            table_ui::selection_style(true).bg
        );
    }
}

#[test]
fn task_grid_cache_distinguishes_absent_and_present_locations() {
    let located_event = |sequence, kind, task, worker, file: Option<&str>| {
        let mut event = event(sequence, kind, task, worker, 0);
        if let EventPayload::Runtime(runtime) = &mut event.payload {
            runtime.related_id = 0;
        }
        if let Some(file) = file {
            event.location(seismograph::Location::new(file, 42, 7))
        } else {
            event
        }
    };
    let snapshot = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::default();
        value.events = {
            let mut value = Events::new();
            value.clock = EventClock::ProcessMonotonic;
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = vec![
                event(1, EventKind::WorkerStarted, 1, Some(1), 1),
                located_event(2, EventKind::TaskSpawned, 1, None, None),
                located_event(3, EventKind::TaskPollStarted, 1, Some(1), None),
                located_event(4, EventKind::TaskPollFinished, 1, Some(1), None),
                located_event(5, EventKind::TaskSpawned, 2, None, Some("src/work.rs")),
                located_event(6, EventKind::TaskPollStarted, 2, Some(1), Some("src/work.rs")),
                located_event(7, EventKind::TaskPollFinished, 2, Some(1), Some("src/work.rs")),
            ];
            value
        };
        value
    })
    .unwrap();
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let worker = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().thread_id().is_some_and(|id| id.get() == 1))
        .unwrap();
    let mut grid = Grid::default();
    let view = RuntimeViewState::new();
    for (file, task_id) in [(None, 1), (Some("src/work.rs"), 2), (None, 1)] {
        let group = worker
            .task_groups()
            .iter()
            .find(|group| group.location().map(seismograph::Location::file) == file)
            .unwrap();
        let page = load_tasks(&mut grid, &snapshot, runtime, worker, group, view);
        assert_eq!(page.selected(0).unwrap().key.task_id().get(), task_id);
    }
}

#[test]
fn each_runtime_panel_draws_independently() {
    let snapshot = capture();
    let mut view = RuntimeViewState::new();
    view.group_selected_explicitly = true;
    let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
    let mouse = MouseRows::default();
    for index in 0..5 {
        draw_panel(&mut terminal, &mouse, index, &snapshot, view);
        insta::assert_snapshot!(format!("runtime_panel_{index}"), buffer_text(&terminal));
    }
}

#[test]
fn worker_tabs_runtime_label_and_width_boundaries_render_exactly() {
    let snapshot = multi_runtime_capture();
    let mut view = RuntimeViewState::new();
    view.runtime_selected = 1;
    view.section = RuntimeSectionFocus::Workers;
    let frame_area = Rect::new(0, 0, 120, 10);
    let mouse = MouseRows::default();
    mouse.begin(frame_area);
    let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
    draw_panel(&mut terminal, &mouse, 0, &snapshot, view);
    insta::assert_snapshot!("runtime_worker_tabs_second_runtime", buffer_text(&terminal));
    let async_x = 46;
    assert_eq!(mouse.at(frame_area, async_x - 1, 0), None);
    assert_eq!(mouse.at(frame_area, async_x, 0), Some((ListTarget::AsynchronousWorkersTab, 0)));
    assert_eq!(mouse.at(frame_area, async_x + 12, 0), Some((ListTarget::AsynchronousWorkersTab, 0)));
    assert_eq!(mouse.at(frame_area, async_x + 13, 0), None);
    assert_eq!(mouse.at(frame_area, async_x + 15, 0), None);
    assert_eq!(mouse.at(frame_area, async_x + 16, 0), Some((ListTarget::BlockingWorkersTab, 0)));
    assert_eq!(mouse.at(frame_area, async_x + 31, 0), Some((ListTarget::BlockingWorkersTab, 0)));
    assert_eq!(mouse.at(frame_area, async_x + 32, 0), None);
    assert_eq!(terminal.backend().buffer()[(0, 1)].style().fg, Some(Color::Cyan));

    for width in [144, 145] {
        let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
        draw_panel(&mut terminal, &MouseRows::default(), 0, &snapshot, RuntimeViewState::new());
        insta::assert_snapshot!(format!("runtime_worker_width_{width}"), buffer_text(&terminal));
    }

    view.runtime_selected = 0;
    view.asynchronous_worker_sort = RuntimeWorkerSort::Parks;
    let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
    draw_panel(&mut terminal, &MouseRows::default(), 0, &snapshot, view);
    insta::assert_snapshot!("runtime_workers_narrow_hidden_sort", buffer_text(&terminal));
    assert_eq!(worker_columns(RuntimeWorkersFocus::Asynchronous, false, 100)[2].heading, "Tasks");
}

#[test]
fn nonzero_worker_selection_highlights_the_selected_row() {
    let snapshot = multi_runtime_capture();
    let selected = table_ui::selection_style(true);
    let mut view = RuntimeViewState::new();
    view.asynchronous_selected = 1;
    view.section = RuntimeSectionFocus::Workers;
    let mut terminal = Terminal::new(TestBackend::new(120, 12)).unwrap();
    let mouse = MouseRows::default();
    draw_panel(&mut terminal, &mouse, 0, &snapshot, view);
    assert_ne!(terminal.backend().buffer()[(2, 3)].style().bg, selected.bg);
    assert_eq!(terminal.backend().buffer()[(2, 4)].style().bg, selected.bg);
}

#[test]
fn clicking_a_task_type_refreshes_the_group_details() {
    let mut app = offline_runtime_app(multi_runtime_capture());
    app.runtime_view.section = RuntimeSectionFocus::TaskTypes;
    app.runtime_view.group_selected_explicitly = true;
    app.runtime_view.task_type_sort = RuntimeTaskTypeSort::Total;
    app.runtime_view.task_type_sort_descending = true;
    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    insta::assert_snapshot!("runtime_first_group_detail", buffer_text(&terminal));

    let area = Rect::new(0, 0, 120, 32);
    let [body, ..] = app.screen_areas(area);
    let [_, content] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(body);
    let groups = app.panels.arrange_runtime(content).areas[2];
    let column = groups.x + 2;
    let row = groups.y + 3;
    assert_eq!(app.panels.rows.at(area, column, row), Some((ListTarget::AsynchronousTaskGroups, 1)));
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
        area,
    );
    terminal.draw(|frame| app.draw(frame)).unwrap();
    insta::assert_snapshot!("runtime_second_group_detail", buffer_text(&terminal));
    let selected = table_ui::selection_style(true);
    assert_ne!(terminal.backend().buffer()[(column, row - 1)].style().bg, selected.bg);
    assert_eq!(terminal.backend().buffer()[(column, row)].style().bg, selected.bg);
}

#[test]
fn worker_matches_focus_handles_idle_blocking_and_unassigned_blocking_workers() {
    let snapshot = prepare(vec![
        runtime_event_for(1, 1, 1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event_for(1, 2, 1, 2, EventKind::BlockingTaskStarted, 0, Some(2), 0, 0, 0),
        runtime_event_for(1, 3, 1, 3, EventKind::BlockingTaskSpawned, 9, None, 18, 0, 0),
    ]);
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let idle_async = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().thread_id() == Some(ThreadId::new(1)))
        .unwrap();
    let idle_blocking = runtime
        .workers()
        .iter()
        .find(|worker| worker.key().thread_id() == Some(ThreadId::new(2)))
        .unwrap();
    let unassigned_blocking = runtime.workers().iter().find(|worker| worker.key().thread_id().is_none()).unwrap();

    assert!(worker_matches_focus(idle_async, RuntimeWorkersFocus::Asynchronous));
    assert!(!worker_matches_focus(idle_async, RuntimeWorkersFocus::Blocking));
    assert!(!worker_matches_focus(idle_blocking, RuntimeWorkersFocus::Asynchronous));
    assert!(worker_matches_focus(idle_blocking, RuntimeWorkersFocus::Blocking));
    assert!(!worker_matches_focus(unassigned_blocking, RuntimeWorkersFocus::Asynchronous));
    assert!(worker_matches_focus(unassigned_blocking, RuntimeWorkersFocus::Blocking));
}

#[test]
fn group_and_task_panels_honor_width_boundaries_and_header_targets() {
    let blocking = blocking_capture();
    let mut blocking_view = RuntimeViewState::new();
    blocking_view.focus = RuntimeWorkersFocus::Blocking;
    blocking_view.section = RuntimeSectionFocus::TaskTypes;
    blocking_view.task_type_sort = RuntimeTaskTypeSort::MaximumDuration;
    let mouse = MouseRows::default();
    for width in [144, 145] {
        let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
        draw_panel(&mut terminal, &mouse, 2, &blocking, blocking_view);
        insta::assert_snapshot!(format!("runtime_blocking_groups_width_{width}"), buffer_text(&terminal));
    }

    blocking_view.task_type_sort = RuntimeTaskTypeSort::AverageDuration;
    let mut terminal = Terminal::new(TestBackend::new(144, 10)).unwrap();
    draw_panel(&mut terminal, &mouse, 2, &blocking, blocking_view);
    insta::assert_snapshot!("runtime_blocking_groups_narrow_hidden_sort", buffer_text(&terminal));

    let hot = blocking_outcome_capture();
    let mut hot_view = RuntimeViewState::new();
    hot_view.focus = RuntimeWorkersFocus::Blocking;
    hot_view.section = RuntimeSectionFocus::Workers;
    for (width, queue_x, execution_x) in [(144, 84, 97), (145, 97, 123)] {
        let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
        draw_panel(&mut terminal, &mouse, 2, &hot, hot_view);
        assert_eq!(terminal.backend().buffer()[(queue_x, 2)].style().fg, Some(Color::Yellow));
        assert_eq!(terminal.backend().buffer()[(execution_x, 2)].style().fg, Some(Color::Yellow));
    }

    let snapshot = capture();
    for (width, state_x) in [(99, 10), (100, 23)] {
        let frame_area = Rect::new(0, 0, width, 10);
        let mouse = MouseRows::default();
        mouse.begin(frame_area);
        let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
        let mut view = RuntimeViewState::new();
        view.section = RuntimeSectionFocus::GroupTasks;
        draw_panel(&mut terminal, &mouse, 3, &snapshot, view);
        assert_eq!(
            mouse.at(frame_area, state_x, 1),
            Some((ListTarget::RuntimeTaskHeader(RuntimeTaskRowSort::State), 0)),
            "width {width}"
        );
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::Cyan));
        insta::assert_snapshot!(format!("runtime_tasks_width_{width}"), buffer_text(&terminal));
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one boundary matrix covers every responsive worker, group, and task hotspot mapping"
)]
fn responsive_hotspot_styles_follow_the_visible_metrics() {
    let asynchronous = WorkerRow {
        maximum_poll_delay: Some(10_000_000),
        poll_delay_samples: 3,
        ..WorkerRow::default()
    };
    let blocking = WorkerRow {
        maximum_queue: Some(50_000_000),
        runs: 3,
        ..WorkerRow::default()
    };
    let blocking_group = GroupRow {
        maximum_wait: Some(50_000_000),
        polls_or_runs: 3,
        wait_samples: 3,
        ..GroupRow::default()
    };
    for width in [80, 105, 150] {
        let asynchronous_columns = worker_columns(RuntimeWorkersFocus::Asynchronous, width >= 145, width);
        let scheduling = asynchronous_columns
            .iter()
            .position(|column| {
                column.target == ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Asynchronous, RuntimeWorkerSort::MaximumPollDelay)
            })
            .unwrap();
        assert_eq!(
            worker_style(RuntimeWorkersFocus::Asynchronous, width)(&asynchronous, scheduling).fg,
            Some(Color::Yellow),
            "async scheduling at width {width}"
        );

        let blocking_columns = worker_columns(RuntimeWorkersFocus::Blocking, width >= 145, width);
        let queue = blocking_columns
            .iter()
            .position(|column| {
                column.target == ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Blocking, RuntimeWorkerSort::MaximumQueue)
            })
            .unwrap();
        assert_eq!(
            worker_style(RuntimeWorkersFocus::Blocking, width)(&blocking, queue).fg,
            Some(Color::Yellow),
            "blocking worker queue at width {width}"
        );

        let blocking_group_columns = group_columns(true, width >= 145);
        let queue = blocking_group_columns
            .iter()
            .position(|column| column.target == ListTarget::RuntimeTaskTypeHeader(RuntimeTaskTypeSort::MaximumReadyOrQueue))
            .unwrap();
        assert_eq!(
            group_style(true, width >= 145)(&blocking_group, queue).fg,
            Some(Color::Yellow),
            "blocking group queue at width {width}"
        );
    }
    assert_eq!(
        worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 80),
        [(3, true), (usize::MAX, false)]
    );
    assert_eq!(
        worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 105),
        [(4, false), (6, true)]
    );
    assert_eq!(
        worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 150),
        [(7, false), (9, true)]
    );
    assert_eq!(
        worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 94),
        [(3, true), (usize::MAX, false)]
    );
    assert_eq!(
        worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 95),
        [(4, false), (6, true)]
    );
    assert_eq!(
        worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 144),
        [(4, false), (6, true)]
    );
    assert_eq!(
        worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 145),
        [(7, false), (9, true)]
    );
    assert_eq!(
        worker_hotspot_style(&asynchronous, 7, RuntimeWorkersFocus::Asynchronous, 145),
        Style::default()
    );
    assert_eq!(
        worker_hotspot_style(&asynchronous, 3, RuntimeWorkersFocus::Asynchronous, 94).fg,
        Some(Color::Yellow)
    );
    assert_eq!(
        worker_hotspot_columns(&blocking, RuntimeWorkersFocus::Blocking, 80),
        [(3, true), (4, false)]
    );
    assert_eq!(
        worker_hotspot_columns(&blocking, RuntimeWorkersFocus::Blocking, 150),
        [(9, true), (11, false)]
    );
    assert_eq!(group_hotspot_columns(&blocking_group, true, false), [(5, true), (6, false)]);
    assert_eq!(group_hotspot_columns(&blocking_group, true, true), [(6, true), (8, false)]);
    assert_eq!(group_hotspot_style(&blocking_group, 8, true, true), Style::default());
    assert_eq!(blocking_group_style_wide(&blocking_group, 6).fg, Some(Color::Yellow));

    for width in [94, 95, 144, 145] {
        let columns = worker_columns(RuntimeWorkersFocus::Asynchronous, width >= 145, width);
        let scheduling = columns
            .iter()
            .position(|column| {
                column.target == ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Asynchronous, RuntimeWorkerSort::MaximumPollDelay)
            })
            .unwrap();
        assert_eq!(
            worker_style(RuntimeWorkersFocus::Asynchronous, width)(&asynchronous, scheduling).fg,
            Some(Color::Yellow),
            "boundary width {width}"
        );
    }

    let below_async = WorkerRow {
        maximum_poll: Some(9_999_999),
        polls: 3,
        maximum_poll_delay: Some(9_999_999),
        poll_delay_samples: 3,
        ..WorkerRow::default()
    };
    assert_eq!(
        worker_hotspot_columns(&below_async, RuntimeWorkersFocus::Asynchronous, 150),
        [(7, false), (9, false)]
    );
    let below_blocking = WorkerRow {
        maximum_queue: Some(49_999_999),
        runs: 3,
        maximum_execution: Some(249_999_999),
        ..WorkerRow::default()
    };
    assert_eq!(
        worker_hotspot_columns(&below_blocking, RuntimeWorkersFocus::Blocking, 150),
        [(9, false), (11, false)]
    );
    let exact_blocking_execution = WorkerRow {
        maximum_execution: Some(250_000_000),
        ..WorkerRow::default()
    };
    assert_eq!(
        worker_hotspot_columns(&exact_blocking_execution, RuntimeWorkersFocus::Blocking, 150),
        [(9, false), (11, true)]
    );
    let below_group = GroupRow {
        maximum_wait: Some(49_999_999),
        polls_or_runs: 3,
        maximum_duration: Some(249_999_999),
        ..GroupRow::default()
    };
    assert_eq!(group_hotspot_columns(&below_group, true, true), [(6, false), (8, false)]);
    assert_eq!(group_hotspot_style(&below_group, 6, true, true), Style::default());
    assert_eq!(group_hotspot_style(&below_group, 8, true, true), Style::default());
    let blocking_wait_only = GroupRow {
        maximum_wait: Some(10_000_000),
        polls_or_runs: 2,
        wait_samples: 3,
        ..GroupRow::default()
    };
    assert_eq!(group_hotspot_columns(&blocking_wait_only, true, true), [(6, false), (8, false)]);
    assert_eq!(blocking_group_style_wide(&blocking_wait_only, 6), Style::default());
    let blocking_duration_only = GroupRow {
        maximum_duration: Some(20_000_000),
        polls_or_runs: 3,
        ..GroupRow::default()
    };
    assert_eq!(blocking_duration_only.maximum_duration, Some(20_000_000));
    assert_eq!(group_hotspot_columns(&blocking_duration_only, true, true), [(6, false), (8, false)]);
}

#[test]
fn worker_display_names_sort_naturally_and_match_between_grid_and_task_lookup() {
    assert_eq!(compare_natural("arty-async-2", "arty-async-10"), Ordering::Less);
    assert_eq!(compare_natural("arty-async-10", "arty-async-2"), Ordering::Greater);
    assert_eq!(compare_natural("worker-2a", "worker-10a"), Ordering::Less);
    assert_eq!(compare_natural("worker-10a", "worker-2a"), Ordering::Greater);
    assert_eq!(compare_natural("#2", "#10"), Ordering::Less);
    assert_eq!(compare_natural("worker-01", "worker-1"), Ordering::Greater);
    assert_eq!(compare_natural("worker-1", "worker-01"), Ordering::Less);
    assert_eq!(compare_natural("002", "2"), Ordering::Greater);
    assert_eq!(compare_natural("2", "002"), Ordering::Less);
    assert_eq!(compare_natural("002", "10"), Ordering::Less);
    assert_eq!(compare_natural("10", "002"), Ordering::Greater);
    assert_eq!(compare_natural("01", "002"), Ordering::Less);
    assert_eq!(compare_natural("0", "00"), Ordering::Less);
    assert_eq!(compare_natural("a1", "1a"), Ordering::Greater);
    assert_eq!(compare_natural("1a", "a1"), Ordering::Less);
    assert_eq!(compare_natural("worker-10", "worker-a"), Ordering::Less);
    assert_eq!(compare_natural("worker-a", "worker-10"), Ordering::Greater);
    assert_eq!(compare_natural("worker-!", "worker-1"), Ordering::Less);
    assert_eq!(compare_natural("a-1-b", "a-1-a"), Ordering::Greater);
    assert_eq!(compare_natural("a-1", "b-1"), Ordering::Less);
    assert_eq!(compare_natural("worker-x", "worker-y"), Ordering::Less);
    assert_eq!(compare_natural("worker-1", "worker-1"), Ordering::Equal);
    assert_eq!(compare_natural("worker", "worker-1"), Ordering::Less);
    assert_eq!(compare_natural("worker-1", "worker"), Ordering::Greater);

    let unassigned_snapshot = prepare(vec![runtime_event(1, 1, EventKind::TaskSpawned, 5, None, 17, 17, 0)]);
    let unassigned_worker = &unassigned_snapshot.model().runtime().runtimes()[0].workers()[0];
    assert_eq!(worker_display_name(&unassigned_snapshot, unassigned_worker), "unassigned");

    let mut decoded = DecodedSnapshot::new().events(
        Events::new()
            .clock(EventClock::ProcessMonotonic)
            .recording(Policies::new().runtime_tasks(Policy::enabled()))
            .threads(vec![
                ThreadLog::new(ThreadId::new(2)).name("arty-async-10"),
                ThreadLog::new(ThreadId::new(10)).name("arty-async-2"),
            ])
            .events(vec![
                runtime_event_for(1, 2, 1, 1, EventKind::WorkerStarted, 0, None, 0, 0, 0),
                runtime_event_for(1, 10, 1, 2, EventKind::WorkerStarted, 0, None, 0, 0, 0),
                runtime_event_for(1, 2, 2, 3, EventKind::TaskPollStarted, 101, None, 17, 0, 0),
                runtime_event_for(1, 2, 3, 4, EventKind::TaskPollFinished, 101, None, 17, 0, 0),
                runtime_event_for(1, 10, 2, 5, EventKind::TaskPollStarted, 102, None, 18, 0, 0),
                runtime_event_for(1, 10, 3, 6, EventKind::TaskPollFinished, 102, None, 18, 0, 0),
            ]),
    );
    decoded.events.total_events = 6;
    let snapshot = super::super::snapshot::prepare(decoded).unwrap();
    let runtime = &snapshot.model().runtime().runtimes()[0];
    let view = RuntimeViewState::new();

    let mut grid = Grid::default();
    let page = load_workers(&mut grid, &snapshot, runtime, view);
    let grid_order = page.rows().iter().map(|row| row.thread_id).collect::<Vec<_>>();
    let sorted_order = sorted_workers(&snapshot, runtime, view)
        .into_iter()
        .map(|worker| worker.key().thread_id().map(ThreadId::get))
        .collect::<Vec<_>>();
    assert_eq!(grid_order, [Some(10), Some(2)]);
    assert_eq!(sorted_order, grid_order);

    let found_first = find_task(&snapshot, view, 102).unwrap();
    let found_second = find_task(&snapshot, view, 101).unwrap();
    assert_eq!(found_first.asynchronous_selected, 0);
    assert_eq!(found_second.asynchronous_selected, 1);

    let long_path = "crates/my_service/src/runtime/schedulers/background_worker.rs";
    let long_snapshot = prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 0, None, 0, 0, 0),
        runtime_event(2, 2, EventKind::TaskSpawned, 5, None, 64, 0, 0).location(seismograph::Location::new(long_path, 128, 9)),
        runtime_event(3, 3, EventKind::TaskPollStarted, 5, None, 0, 1, 0).location(seismograph::Location::new(long_path, 128, 9)),
        runtime_event(4, 4, EventKind::TaskPollFinished, 5, None, 10, 0, 0).location(seismograph::Location::new(long_path, 128, 9)),
    ]);
    let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
    let mouse = MouseRows::default();
    let areas = [
        Rect::new(0, 0, 120, 1),
        Rect::new(0, 1, 120, 5),
        Rect::new(0, 6, 120, 6),
        Rect::new(0, 12, 60, 8),
        Rect::new(60, 12, 60, 8),
    ];
    terminal
        .draw(|frame| draw(frame, &mouse, areas, Some(&long_snapshot), None, RuntimeViewState::new()))
        .unwrap();
    insta::assert_snapshot!("runtime_long_task_location", buffer_text(&terminal));
}

#[test]
fn async_worker_activity_shows_average_cycle_length_and_tasks() {
    let snapshot = prepare(vec![
        runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
        runtime_event(2, 10, EventKind::WorkerCycleStarted, 0, None, 0, 0, 0),
        runtime_event(3, 40, EventKind::WorkerCycleFinished, 0, None, 0, 2, 1),
        runtime_event(4, 50, EventKind::WorkerCycleStarted, 0, None, 0, 0, 0),
        runtime_event(5, 100, EventKind::WorkerCycleFinished, 0, None, 0, 1, 3),
    ]);
    let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
    draw_panel(&mut terminal, &MouseRows::default(), 1, &snapshot, RuntimeViewState::new());
    insta::assert_snapshot!("runtime_async_worker_activity_cycles", buffer_text(&terminal));

    let mut view = RuntimeViewState::new();
    view.task_selected_explicitly = true;
    assert!(detail_task_visible(&snapshot, view, true, true).is_none());
}
