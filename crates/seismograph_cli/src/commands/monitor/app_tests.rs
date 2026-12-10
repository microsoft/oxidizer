// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::SystemTime;

use super::*;

#[test]
fn cycle_wraps_in_both_directions() {
    let values = [10, 20, 30, 40];

    assert_eq!(cycle(10, &values, true), 20);
    assert_eq!(cycle(10, &values, false), 40);
    assert_eq!(cycle(40, &values, true), 10);
    assert_eq!(cycle(40, &values, false), 30);
}

#[test]
fn offline_refresh_schedules_the_deadline_without_starting_workers() {
    let (io, control) = MonitorIo::new_mocked();
    let mut app = App::with_io(io);
    app.screen = Screen::Offline {
        path: "capture.seismograph".into(),
        tab: MonitorTab::Info,
        snapshot: None,
    };
    let before = app.next_refresh();
    control.advance_time(Duration::from_secs(1));

    assert!(!app.refresh());
    assert!(app.next_refresh() > before);
    assert!(app.discovery_receiver.is_none());
    assert!(app.statistics_receiver.is_none());
}

#[test]
fn refresh_with_an_existing_browser_worker_stays_idle() {
    let mut app = App::new();
    let (_sender, receiver) = unbounded();
    app.discovery_receiver = Some(receiver);

    assert!(!app.refresh_with(|| panic!("must not start another discovery"), |_| panic!("not connected")));
}

#[test]
fn animated_status_tracks_capture_and_filter_workers_independently() {
    let mut app = App::new();
    assert!(!app.has_animated_status());

    app.capture_started_at = Some(app.io.instant());
    assert!(app.has_animated_status());

    app.capture_started_at = None;
    app.filters.mark_running(app.io.instant());
    assert!(app.has_animated_status());
}

#[test]
fn allocation_address_search_accepts_decimal_and_prefixed_hexadecimal_only() {
    fn render(app: &App) -> String {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 28)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        super::super::test_ui::buffer_text(&terminal)
    }

    let capture = recorded_navigation_capture(0x1a);
    let expected = super::super::allocation_ui::find_address(&capture, 0x1a).unwrap();
    let mut app = App::offline("capture.seismograph".into());
    app.screen = Screen::Offline {
        path: "capture.seismograph".into(),
        tab: MonitorTab::Allocations,
        snapshot: Some(capture),
    };
    app.allocation_view.stack_scroll = 9;
    assert!(!app.handle_key_with_modifiers(KeyCode::Char('x'), KeyModifiers::CONTROL));
    assert!(app.task_search_popup.is_none());
    app.handle_key_with_modifiers(KeyCode::Char('f'), KeyModifiers::CONTROL);
    assert!(app.task_search_popup.as_ref().unwrap().allocation_address);
    assert!(!app.handle_key(KeyCode::Char('q')));

    for character in "0x1ag".chars() {
        app.handle_key(KeyCode::Char(character));
    }
    assert_eq!(app.task_search_popup.as_ref().unwrap().task_id, "0x1a");
    insta::assert_snapshot!("allocation_address_search_input", render(&app));
    app.handle_key(KeyCode::Enter);

    assert_eq!(
        (
            app.allocation_view.events,
            app.allocation_view.selected,
            app.allocation_view.stack_scroll,
            app.task_search_popup.is_none(),
        ),
        (true, expected, 0, true)
    );
    insta::assert_snapshot!("allocation_address_search_result", render(&app));

    app.handle_key_with_modifiers(KeyCode::Char('f'), KeyModifiers::CONTROL);
    for character in "0X1A".chars() {
        app.handle_key(KeyCode::Char(character));
    }
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.allocation_view.selected, expected);
    assert!(app.task_search_popup.is_none());

    app.handle_key_with_modifiers(KeyCode::Char('f'), KeyModifiers::CONTROL);
    for character in "0x".chars() {
        app.handle_key(KeyCode::Char(character));
    }
    app.handle_key(KeyCode::Enter);
    let error = app.task_search_popup.as_ref().unwrap().error.as_deref().unwrap();
    assert!(error.starts_with("Enter a decimal address or a hexadecimal address with 0x:"));
    insta::assert_snapshot!("allocation_address_search_invalid", render(&app));
    app.handle_key(KeyCode::Backspace);
    let popup = app.task_search_popup.as_ref().unwrap();
    assert_eq!((popup.task_id.as_str(), popup.error.as_deref()), ("0", None));
    app.handle_key(KeyCode::Esc);
    assert!(app.task_search_popup.is_none());

    app.task_search_popup = Some(TaskSearchPopup::default());
    for character in "1aXx".chars() {
        app.handle_task_search_key(KeyCode::Char(character));
    }
    assert_eq!(app.task_search_popup.as_ref().unwrap().task_id, "1");

    app.screen = Screen::Browse;
    app.task_search_popup = Some(TaskSearchPopup {
        task_id: "1".into(),
        allocation_address: true,
        ..TaskSearchPopup::default()
    });
    app.handle_task_search_key(KeyCode::Enter);
    assert_eq!(
        app.task_search_popup.as_ref().unwrap().error.as_deref(),
        Some("No allocation snapshot is loaded.")
    );
}

fn runtime_capture(runtime_ids: &[u64]) -> Box<CapturedSnapshot> {
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};

    let events = runtime_ids
        .iter()
        .enumerate()
        .map(|(index, runtime_id)| {
            Event::new(
                ThreadId::new(u64::try_from(index + 1).unwrap()),
                EventSequence::new(1),
                EventKind::WorkerStarted,
                EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(*runtime_id).unwrap()).value_0(1)),
            )
            .timestamp(EventTimestamp::from_ticks(u64::try_from(index + 1).unwrap()))
        })
        .collect::<Vec<_>>();
    super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = u64::try_from(events.len()).unwrap();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = events;
            value
        };
        value
    })
    .unwrap()
}

fn runtime_task_capture() -> Box<CapturedSnapshot> {
    runtime_task_capture_with_worker(false)
}

fn runtime_task_capture_with_worker(blocking: bool) -> Box<CapturedSnapshot> {
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};

    let event = |sequence, kind, value_0| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            kind,
            EventPayload::Runtime(
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                    .subject_id(if kind == EventKind::WorkerStarted { 0 } else { 7 })
                    .related_id(17)
                    .value_0(value_0),
            ),
        )
        .timestamp(EventTimestamp::from_ticks(sequence * 10))
    };
    let events = if blocking {
        vec![
            event(1, EventKind::WorkerStarted, 2),
            event(2, EventKind::BlockingTaskSpawned, 0),
            event(3, EventKind::BlockingTaskStarted, 0),
            event(4, EventKind::BlockingTaskCompleted, 10),
        ]
    } else {
        vec![
            event(1, EventKind::WorkerStarted, 1),
            event(2, EventKind::TaskSpawned, 0),
            event(3, EventKind::TaskPollStarted, 0),
            event(4, EventKind::TaskPollFinished, 10),
        ]
    };
    super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = u64::try_from(events.len()).unwrap();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = events;
            value
        };
        value
    })
    .unwrap()
}

#[test]
fn runtime_switching_requires_multiple_runtimes_and_resets_drilldown_state() {
    let one = runtime_capture(&[1]);
    let two = runtime_capture(&[1, 2]);
    let before_switch = RuntimeViewState {
        runtime_selected: 0,
        section: RuntimeSectionFocus::GroupTasks,
        asynchronous_selected: 4,
        blocking_selected: 5,
        asynchronous_task_selected: 2,
        blocking_task_selected: 3,
        group_selected_explicitly: true,
        task_selected: 6,
        task_selected_explicitly: true,
        selected_poll: Some((1, 1, 0)),
        activity_scroll: 7,
        detail_mode: RuntimeDetailMode::Events,
        events: TaskEventsViewState {
            event_selected: 2,
            stack_scroll: 3,
            stack_horizontal_scroll: 4,
            stack_filter: AllocationStackFilter::All,
        },
        ..RuntimeViewState::new()
    };

    let mut view = before_switch;
    assert!(!handle_runtime_key(KeyCode::Char('['), &mut view, Some(&one)));
    assert!(!handle_runtime_key(KeyCode::Char(']'), &mut view, Some(&one)));
    assert_eq!(view.runtime_selected, 0);
    assert!(handle_runtime_key(KeyCode::Char(']'), &mut view, Some(&two)));
    assert_eq!(view.runtime_selected, 1);
    assert!(handle_runtime_key(KeyCode::Char('['), &mut view, Some(&two)));
    assert_eq!(view.runtime_selected, 0);
    assert!(handle_runtime_key(KeyCode::Char(']'), &mut view, Some(&two)));
    let cleared_drilldown = RuntimeViewState {
        detail_mode: RuntimeDetailMode::Events,
        events: TaskEventsViewState {
            stack_filter: AllocationStackFilter::All,
            ..TaskEventsViewState::new()
        },
        ..RuntimeViewState::new()
    };
    assert_eq!(
        view,
        RuntimeViewState {
            runtime_selected: 1,
            ..cleared_drilldown
        }
    );
    let three = runtime_capture(&[1, 2, 3]);
    view = RuntimeViewState {
        runtime_selected: 2,
        ..before_switch
    };
    assert!(handle_runtime_key(KeyCode::Char('['), &mut view, Some(&three)));
    assert_eq!(
        view,
        RuntimeViewState {
            runtime_selected: 1,
            ..cleared_drilldown
        }
    );
}

#[test]
fn selecting_a_runtime_worker_discards_drilldown_state_for_the_old_worker() {
    let capture = runtime_capture(&[1, 1, 1]);
    let previous = RuntimeViewState {
        asynchronous_selected: 1,
        blocking_selected: 2,
        asynchronous_task_selected: 3,
        blocking_task_selected: 4,
        group_selected_explicitly: true,
        task_selected: 5,
        task_selected_explicitly: true,
        selected_poll: Some((1, 7, 0)),
        activity_scroll: 8,
        detail_mode: RuntimeDetailMode::Events,
        events: TaskEventsViewState {
            event_selected: 6,
            stack_scroll: 7,
            stack_horizontal_scroll: 9,
            stack_filter: AllocationStackFilter::All,
        },
        ..RuntimeViewState::new()
    };

    for (key, start, worker) in [
        (KeyCode::Up, 2, 1),
        (KeyCode::Down, 1, 2),
        (KeyCode::Home, 1, 0),
        (KeyCode::End, 1, 2),
    ] {
        let mut view = RuntimeViewState {
            asynchronous_selected: start,
            ..previous
        };
        assert!(handle_runtime_key(key, &mut view, Some(&capture)));
        assert_eq!(
            view,
            RuntimeViewState {
                asynchronous_selected: worker,
                blocking_selected: 2,
                events: TaskEventsViewState {
                    stack_filter: AllocationStackFilter::All,
                    ..TaskEventsViewState::new()
                },
                ..RuntimeViewState::new()
            },
            "{key:?}"
        );
    }

    let mut view = previous;
    assert!(handle_runtime_key(KeyCode::Char('b'), &mut view, Some(&capture)));
    assert_eq!(view.focus, RuntimeWorkersFocus::Blocking);
    assert!(!view.group_selected_explicitly);
    assert!(view.selected_poll.is_none());
    view = RuntimeViewState {
        focus: RuntimeWorkersFocus::Blocking,
        ..previous
    };
    assert!(handle_runtime_key(KeyCode::Char('a'), &mut view, Some(&capture)));
    assert_eq!(view.focus, RuntimeWorkersFocus::Asynchronous);
    assert!(!view.group_selected_explicitly);
    assert!(view.selected_poll.is_none());
}

#[test]
fn runtime_group_navigation_only_selects_a_group_when_one_exists() {
    let capture = runtime_task_capture();
    for (snapshot, has_group) in [(None, false), (Some(capture.as_ref()), true)] {
        let previous = RuntimeViewState {
            section: RuntimeSectionFocus::TaskTypes,
            group_selected_explicitly: !has_group,
            task_selected: 3,
            task_selected_explicitly: true,
            selected_poll: Some((1, 7, 0)),
            activity_scroll: 8,
            detail_mode: RuntimeDetailMode::Polls,
            ..RuntimeViewState::new()
        };
        for key in [KeyCode::Up, KeyCode::Down, KeyCode::Home, KeyCode::End] {
            let mut view = previous;
            assert!(handle_runtime_key(key, &mut view, snapshot));
            assert_eq!(
                view,
                RuntimeViewState {
                    group_selected_explicitly: has_group,
                    task_selected_explicitly: false,
                    activity_scroll: 0,
                    detail_mode: RuntimeDetailMode::Group,
                    ..previous
                },
                "{key:?}, group exists: {has_group}"
            );
        }

        let mut view = previous;
        assert!(handle_runtime_key(KeyCode::Enter, &mut view, snapshot));
        assert_eq!(
            view,
            RuntimeViewState {
                section: RuntimeSectionFocus::GroupTasks,
                group_selected_explicitly: has_group,
                task_selected: 0,
                task_selected_explicitly: false,
                selected_poll: None,
                activity_scroll: 0,
                detail_mode: RuntimeDetailMode::Group,
                ..previous
            }
        );
    }
}

#[test]
fn opening_a_runtime_task_discards_the_poll_from_the_previous_task() {
    let capture = runtime_task_capture();
    for (key, snapshot, opens_task) in [
        (KeyCode::Enter, Some(capture.as_ref()), true),
        (KeyCode::Enter, None, false),
        (KeyCode::Up, Some(capture.as_ref()), true),
        (KeyCode::Up, None, true),
        (KeyCode::Down, Some(capture.as_ref()), true),
        (KeyCode::Down, None, false),
        (KeyCode::Home, Some(capture.as_ref()), false),
        (KeyCode::End, Some(capture.as_ref()), false),
    ] {
        let selected_poll = Some((1, 8, 2));
        let mut view = RuntimeViewState {
            section: RuntimeSectionFocus::GroupTasks,
            selected_poll,
            activity_scroll: 8,
            detail_mode: RuntimeDetailMode::Events,
            ..RuntimeViewState::new()
        };
        assert!(handle_runtime_key(key, &mut view, snapshot));
        let expected = if opens_task {
            (true, None, RuntimeDetailMode::Task)
        } else {
            (false, selected_poll, RuntimeDetailMode::Events)
        };
        assert_eq!(
            (view.task_selected_explicitly, view.selected_poll, view.detail_mode),
            expected,
            "{key:?}, snapshot exists: {}",
            snapshot.is_some()
        );
        assert_eq!(view.activity_scroll, 0);
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one state-transition table verifies every nested sort resets only its dependent selections"
)]
fn sort_keys_cycle_each_navigation_table_and_reset_dependent_positions() {
    let mut primitive = PrimitiveViewState {
        primitive_selected: 4,
        operation_selected: 5,
        hotspot_selected: 6,
        stack_scroll: 7,
        ..PrimitiveViewState::new()
    };
    assert!(handle_primitive_key(KeyCode::Char('['), &mut primitive, None));
    assert_eq!(
        (
            primitive.type_sort,
            primitive.primitive_selected,
            primitive.operation_selected,
            primitive.hotspot_selected,
            primitive.stack_scroll,
        ),
        (PrimitiveTypeSort::Objects, 0, 0, 0, 0)
    );
    primitive.focus = PrimitiveFocus::Operations;
    primitive.operation_selected = 5;
    primitive.hotspot_selected = 6;
    primitive.stack_scroll = 7;
    assert!(handle_primitive_key(KeyCode::Char('['), &mut primitive, None));
    assert_eq!(
        (
            primitive.sort,
            primitive.operation_selected,
            primitive.hotspot_selected,
            primitive.stack_scroll
        ),
        (PrimitiveSort::Hotspots, 0, 0, 0)
    );
    primitive.focus = PrimitiveFocus::Hotspots;
    primitive.hotspot_selected = 6;
    primitive.stack_scroll = 7;
    assert!(handle_primitive_key(KeyCode::Char('['), &mut primitive, None));
    assert_eq!(
        (primitive.hotspot_sort, primitive.hotspot_selected, primitive.stack_scroll),
        (PrimitiveHotspotSort::Location, 0, 0)
    );

    let mut thread = ThreadViewState::new();
    for (focus, expected) in [
        (ThreadFocus::Threads, 0),
        (ThreadFocus::Operations, 1),
        (ThreadFocus::Participants, 2),
        (ThreadFocus::Objects, 3),
    ] {
        thread.focus = focus;
        thread.thread_selected = 4;
        thread.operation_selected = 5;
        thread.participant_selected = 6;
        thread.object_selected = 7;
        thread.stack_scroll = 8;
        assert!(handle_thread_key(KeyCode::Char('['), &mut thread, None));
        match expected {
            0 => assert_eq!(thread.thread_sort, ThreadListSort::Name),
            1 => assert_eq!(thread.operation_sort, ThreadOperationSort::Threads),
            2 => assert_eq!(thread.participant_sort, ThreadParticipantSort::Id),
            3 => assert_eq!(thread.object_sort, ThreadObjectSort::Related),
            _ => unreachable!(),
        }

        assert_eq!(thread.stack_scroll, 0);
    }
    thread.focus = ThreadFocus::Threads;
    thread.thread_selected = 4;
    thread.operation_selected = 5;
    thread.participant_selected = 6;
    thread.object_selected = 7;
    assert!(handle_thread_key(KeyCode::Char(']'), &mut thread, None));
    assert_eq!(
        (
            thread.thread_sort,
            thread.thread_selected,
            thread.operation_selected,
            thread.participant_selected,
            thread.object_selected,
        ),
        (ThreadListSort::Retained, 0, 0, 0, 0)
    );

    let mut runtime = RuntimeViewState::new();
    runtime.asynchronous_selected = 5;
    runtime.activity_scroll = 6;
    runtime.selected_poll = Some((1, 2, 3));
    assert!(handle_runtime_key(KeyCode::Char('{'), &mut runtime, None));
    assert_eq!(
        (
            runtime.asynchronous_worker_sort,
            runtime.asynchronous_selected,
            runtime.activity_scroll,
            runtime.selected_poll,
        ),
        (RuntimeWorkerSort::MaximumPollDelay, 0, 0, None)
    );
    runtime.focus = RuntimeWorkersFocus::Blocking;
    runtime.blocking_selected = 5;
    assert!(handle_runtime_key(KeyCode::Char('{'), &mut runtime, None));
    assert_eq!(
        (runtime.blocking_worker_sort, runtime.blocking_selected),
        (RuntimeWorkerSort::MaximumExecution, 0)
    );
    runtime.section = RuntimeSectionFocus::TaskTypes;
    runtime.blocking_task_selected = 5;
    assert!(handle_runtime_key(KeyCode::Char('{'), &mut runtime, None));
    assert_eq!(
        (runtime.task_type_sort, runtime.blocking_task_selected),
        (RuntimeTaskTypeSort::Live, 0)
    );
    runtime.section = RuntimeSectionFocus::GroupTasks;
    runtime.task_selected = 5;
    assert!(handle_runtime_key(KeyCode::Char('{'), &mut runtime, None));
    assert_eq!((runtime.task_sort, runtime.task_selected), (RuntimeTaskRowSort::Execution, 0));
    runtime.focus = RuntimeWorkersFocus::Asynchronous;
    runtime.task_sort = RuntimeTaskRowSort::Task;
    runtime.task_selected = 5;
    assert!(handle_runtime_key(KeyCode::Char('{'), &mut runtime, None));
    assert_eq!((runtime.task_sort, runtime.task_selected), (RuntimeTaskRowSort::MaximumPoll, 0));
    runtime.section = RuntimeSectionFocus::Workers;
    runtime.focus = RuntimeWorkersFocus::Asynchronous;
    assert!(handle_runtime_key(KeyCode::Char('}'), &mut runtime, None));
    assert_eq!(runtime.asynchronous_worker_sort, RuntimeWorkerSort::ThreadId);

    let mut io = IoViewState {
        resource_selected: 4,
        operation_selected: 5,
        ..IoViewState::new()
    };
    assert!(handle_io_key(KeyCode::Char('['), &mut io, None));
    assert_eq!(
        (io.resource_sort, io.resource_selected, io.operation_selected),
        (IoResourceSort::Requested, 0, 0)
    );
    io.focus = IoFocus::Operations;
    io.operation_selected = 5;
    assert!(handle_io_key(KeyCode::Char('['), &mut io, None));
    assert_eq!((io.operation_sort, io.operation_selected), (IoOperationSort::Completed, 0));
    io.focus = IoFocus::Resources;
    io.resource_selected = 4;
    io.operation_selected = 5;
    assert!(handle_io_key(KeyCode::Char(']'), &mut io, None));
    assert_eq!(
        (io.resource_sort, io.resource_selected, io.operation_selected),
        (IoResourceSort::Completed, 0, 0)
    );

    let mut cache = CacheViewState {
        tier_selected: 4,
        operation_selected: 5,
        ..CacheViewState::new()
    };
    assert!(handle_cache_key(KeyCode::Char('['), &mut cache, None));
    assert_eq!(
        (cache.tier_sort, cache.tier_selected, cache.operation_selected),
        (CacheTierSort::Role, 0, 0)
    );
    cache.focus = CacheFocus::Operations;
    cache.operation_selected = 5;
    assert!(handle_cache_key(KeyCode::Char('['), &mut cache, None));
    assert_eq!((cache.operation_sort, cache.operation_selected), (CacheOperationSort::Outcome, 0));
    cache.focus = CacheFocus::Tiers;
    cache.tier_selected = 4;
    cache.operation_selected = 5;
    assert!(handle_cache_key(KeyCode::Char(']'), &mut cache, None));
    assert_eq!(
        (cache.tier_sort, cache.tier_selected, cache.operation_selected),
        (CacheTierSort::Events, 0, 0)
    );

    let mut hotspot = HotspotViewState {
        selected: 5,
        ..HotspotViewState::new()
    };
    assert!(handle_hotspot_key(KeyCode::Char('['), &mut hotspot, None));
    assert_eq!((hotspot.sort, hotspot.selected), (HotspotSort::Location, 0));
}

#[test]
fn forward_sort_keys_and_empty_navigation_preserve_exact_contracts() {
    let mut primitive = PrimitiveViewState {
        focus: PrimitiveFocus::Types,
        primitive_selected: 3,
        operation_selected: 4,
        hotspot_selected: 5,
        stack_scroll: 6,
        ..PrimitiveViewState::new()
    };
    assert!(handle_primitive_key(KeyCode::Char(']'), &mut primitive, None));
    assert_eq!(
        (
            primitive.type_sort,
            primitive.primitive_selected,
            primitive.operation_selected,
            primitive.hotspot_selected,
            primitive.stack_scroll,
        ),
        (PrimitiveTypeSort::Type, 0, 0, 0, 0)
    );
    primitive.focus = PrimitiveFocus::Operations;
    primitive.operation_selected = 4;
    assert!(handle_primitive_key(KeyCode::Char(']'), &mut primitive, None));
    assert_eq!((primitive.sort, primitive.operation_selected), (PrimitiveSort::Objects, 0));
    primitive.focus = PrimitiveFocus::Hotspots;
    primitive.hotspot_selected = 5;
    assert!(handle_primitive_key(KeyCode::Char(']'), &mut primitive, None));
    assert_eq!(
        (primitive.hotspot_sort, primitive.hotspot_selected),
        (PrimitiveHotspotSort::Location, 0)
    );

    let mut thread = ThreadViewState {
        focus: ThreadFocus::Objects,
        stack_scroll: 5,
        ..ThreadViewState::new()
    };
    assert!(handle_thread_key(KeyCode::Home, &mut thread, None));
    assert_eq!(thread.stack_scroll, 0);

    let mut io = IoViewState {
        focus: IoFocus::Resources,
        operation_selected: 5,
        ..IoViewState::new()
    };
    assert!(handle_io_key(KeyCode::Home, &mut io, None));
    assert_eq!(io.operation_selected, 0);

    let mut cache = CacheViewState {
        focus: CacheFocus::Tiers,
        operation_selected: 5,
        ..CacheViewState::new()
    };
    assert!(handle_cache_key(KeyCode::Home, &mut cache, None));
    assert_eq!(cache.operation_selected, 0);
    cache.focus = CacheFocus::Operations;
    cache.operation_selected = 5;
    assert!(handle_cache_key(KeyCode::Char(']'), &mut cache, None));
    assert_eq!((cache.operation_sort, cache.operation_selected), (CacheOperationSort::Outcome, 0));
}

#[test]
fn primitive_hotspot_end_uses_the_real_row_count() {
    let capture = populated_navigation_fixture();
    let mut view = PrimitiveViewState {
        focus: PrimitiveFocus::Hotspots,
        ..PrimitiveViewState::new()
    };
    let total = super::super::primitive_ui::total(&capture, view);
    assert!(total > 1);

    assert!(handle_primitive_key(KeyCode::End, &mut view, Some(&capture)));

    assert_eq!(view.hotspot_selected, total - 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture establishes populated operation grids for both I/O and cache navigation contracts"
)]
fn io_and_cache_operation_navigation_preserves_nonzero_rows() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId};
    use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
    use seismograph::recorder::thread::ThreadId;

    let io_event = |sequence, kind, operation_id, outcome| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            kind,
            EventPayload::Io(
                IoEvent::new(
                    IoOperationId::from_raw(operation_id).unwrap(),
                    IoResourceId::from_raw(1).unwrap(),
                    IoResourceKind::File,
                    outcome,
                )
                .buffer_id(BufferId::from_raw(1).unwrap())
                .requested_bytes(8)
                .completed_bytes(if matches!(kind, EventKind::IoReadFinished) { 8 } else { 0 })
                .buffer_len(8)
                .buffer_span_count(1),
            ),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
    };
    let io_capture = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = 4;
            value.events = vec![
                io_event(1, EventKind::IoReadStarted, 1, IoOutcome::Pending),
                io_event(2, EventKind::IoReadFinished, 1, IoOutcome::Success),
                io_event(3, EventKind::IoReadStarted, 2, IoOutcome::Pending),
                io_event(4, EventKind::IoReadFinished, 2, IoOutcome::Error),
            ];
            value
        };
        value
    })
    .unwrap();
    let mut io_view = IoViewState {
        focus: IoFocus::Operations,
        ..IoViewState::new()
    };
    let mut terminal = Terminal::new(TestBackend::new(120, 12)).unwrap();
    terminal
        .draw(|frame| {
            super::super::io_ui::draw(
                frame,
                &super::super::mouse::MouseRows::default(),
                [Rect::new(0, 0, 120, 6), Rect::new(0, 6, 120, 6)],
                Some(&io_capture),
                None,
                io_view,
            );
        })
        .unwrap();
    assert_eq!(super::super::io_ui::total(&io_capture, IoFocus::Operations), 2);
    assert!(handle_io_key(KeyCode::Down, &mut io_view, Some(&io_capture)));
    assert_eq!(io_view.operation_selected, 1);
    terminal
        .draw(|frame| {
            super::super::io_ui::draw(
                frame,
                &super::super::mouse::MouseRows::default(),
                [Rect::new(0, 0, 120, 6), Rect::new(0, 6, 120, 6)],
                Some(&io_capture),
                None,
                io_view,
            );
        })
        .unwrap();
    insta::assert_snapshot!("io_operation_navigation", super::super::test_ui::buffer_text(&terminal));

    let cache_event = |sequence, kind| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            kind,
            EventPayload::Numeric(NumericEvent::new(ObjectId::new(1))),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
    };
    let cache_capture = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = 3;
            value.events = vec![
                cache_event(1, EventKind::CacheHit),
                cache_event(2, EventKind::CacheMiss),
                cache_event(3, EventKind::CacheGetError),
            ];
            value
        };
        value
    })
    .unwrap();
    let mut cache_view = CacheViewState {
        focus: CacheFocus::Operations,
        ..CacheViewState::new()
    };
    terminal
        .draw(|frame| {
            super::super::cache_ui::draw(
                frame,
                &super::super::mouse::MouseRows::default(),
                [Rect::new(0, 0, 120, 6), Rect::new(0, 6, 120, 6)],
                Some(&cache_capture),
                None,
                cache_view,
            );
        })
        .unwrap();
    assert_eq!(super::super::cache_ui::total(&cache_capture, CacheFocus::Operations), 3);
    assert!(handle_cache_key(KeyCode::Down, &mut cache_view, Some(&cache_capture)));
    assert_eq!(cache_view.operation_selected, 1);
    terminal
        .draw(|frame| {
            super::super::cache_ui::draw(
                frame,
                &super::super::mouse::MouseRows::default(),
                [Rect::new(0, 0, 120, 6), Rect::new(0, 6, 120, 6)],
                Some(&cache_capture),
                None,
                cache_view,
            );
        })
        .unwrap();
    insta::assert_snapshot!("cache_operation_navigation", super::super::test_ui::buffer_text(&terminal));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table-driven test verifies independent direction and reset state for every focused table"
)]
fn sort_direction_keys_toggle_only_the_focused_table_and_reset_selection() {
    let mut primitive = PrimitiveViewState::new();
    for focus in [PrimitiveFocus::Types, PrimitiveFocus::Operations, PrimitiveFocus::Hotspots] {
        primitive.focus = focus;
        primitive.primitive_selected = 3;
        primitive.operation_selected = 4;
        primitive.hotspot_selected = 5;
        primitive.stack_scroll = 6;
        assert!(handle_primitive_key(KeyCode::Char('r'), &mut primitive, None));
        match focus {
            PrimitiveFocus::Types => {
                assert!(!primitive.type_descending);
                assert_eq!(
                    (
                        primitive.primitive_selected,
                        primitive.operation_selected,
                        primitive.hotspot_selected,
                        primitive.stack_scroll
                    ),
                    (0, 0, 0, 0)
                );
            }
            PrimitiveFocus::Operations => {
                assert!(!primitive.descending);
                assert_eq!(
                    (primitive.operation_selected, primitive.hotspot_selected, primitive.stack_scroll),
                    (0, 0, 0)
                );
            }
            PrimitiveFocus::Hotspots => {
                assert!(!primitive.hotspot_descending);
                assert_eq!((primitive.hotspot_selected, primitive.stack_scroll), (0, 0));
            }
        }
    }

    let mut thread = ThreadViewState::new();
    for focus in [
        ThreadFocus::Threads,
        ThreadFocus::Operations,
        ThreadFocus::Participants,
        ThreadFocus::Objects,
    ] {
        thread.focus = focus;
        thread.thread_selected = 1;
        thread.operation_selected = 2;
        thread.participant_selected = 3;
        thread.object_selected = 4;
        assert!(handle_thread_key(KeyCode::Char('r'), &mut thread, None));
        match focus {
            ThreadFocus::Threads => {
                assert_eq!(
                    (
                        thread.thread_selected,
                        thread.operation_selected,
                        thread.participant_selected,
                        thread.object_selected,
                    ),
                    (0, 0, 0, 0)
                );
            }
            ThreadFocus::Operations => {
                assert_eq!(
                    (thread.operation_selected, thread.participant_selected, thread.object_selected),
                    (0, 0, 0)
                );
            }
            ThreadFocus::Participants => {
                assert_eq!((thread.participant_selected, thread.object_selected), (0, 0));
            }
            ThreadFocus::Objects => assert_eq!(thread.object_selected, 0),
        }
    }
    assert_eq!(
        (
            thread.thread_descending,
            thread.operation_descending,
            thread.participant_descending,
            thread.object_descending,
            thread.thread_selected,
            thread.operation_selected,
            thread.participant_selected,
            thread.object_selected,
        ),
        (false, true, true, false, 1, 2, 3, 0)
    );

    let mut runtime = RuntimeViewState::new();
    for (focus, section) in [
        (RuntimeWorkersFocus::Asynchronous, RuntimeSectionFocus::Workers),
        (RuntimeWorkersFocus::Blocking, RuntimeSectionFocus::Workers),
        (RuntimeWorkersFocus::Blocking, RuntimeSectionFocus::TaskTypes),
        (RuntimeWorkersFocus::Blocking, RuntimeSectionFocus::GroupTasks),
    ] {
        runtime.focus = focus;
        runtime.section = section;
        *runtime_selection(&mut runtime) = 4;
        runtime.activity_scroll = 5;
        runtime.selected_poll = Some((1, 2, 3));
        assert!(handle_runtime_key(KeyCode::Char('r'), &mut runtime, None));
        assert_eq!(
            (*runtime_selection(&mut runtime), runtime.activity_scroll, runtime.selected_poll),
            (0, 0, None)
        );
        match (focus, section) {
            (RuntimeWorkersFocus::Asynchronous, RuntimeSectionFocus::Workers) => {
                assert!(runtime.asynchronous_worker_descending);
                assert!(!runtime.blocking_worker_descending);
            }
            (RuntimeWorkersFocus::Blocking, RuntimeSectionFocus::Workers) => {
                assert!(runtime.blocking_worker_descending);
            }
            (_, RuntimeSectionFocus::TaskTypes) => assert!(!runtime.task_type_sort_descending),
            (_, RuntimeSectionFocus::GroupTasks) => assert!(runtime.task_sort_descending),
        }
    }
    assert_eq!(
        (
            runtime.asynchronous_worker_descending,
            runtime.blocking_worker_descending,
            runtime.task_type_sort_descending,
            runtime.task_sort_descending,
        ),
        (true, true, false, true)
    );

    let mut io = IoViewState {
        resource_selected: 3,
        operation_selected: 4,
        ..IoViewState::new()
    };
    assert!(handle_io_key(KeyCode::Char('r'), &mut io, None));
    assert_eq!((io.resource_descending, io.resource_selected, io.operation_selected), (false, 0, 0));
    io.focus = IoFocus::Operations;
    io.operation_selected = 4;
    assert!(handle_io_key(KeyCode::Char('r'), &mut io, None));
    assert_eq!((io.operation_descending, io.operation_selected), (false, 0));

    let mut cache = CacheViewState {
        tier_selected: 3,
        operation_selected: 4,
        ..CacheViewState::new()
    };
    assert!(handle_cache_key(KeyCode::Char('r'), &mut cache, None));
    assert_eq!(
        (cache.tier_descending, cache.tier_selected, cache.operation_selected),
        (false, 0, 0)
    );
    cache.focus = CacheFocus::Operations;
    cache.operation_selected = 4;
    assert!(handle_cache_key(KeyCode::Char('r'), &mut cache, None));
    assert_eq!((cache.operation_descending, cache.operation_selected), (false, 0));
}

#[test]
fn poll_sorting_and_navigation_follow_the_selected_contract() {
    use super::super::runtime::RuntimeTaskSummary;
    use super::super::runtime_timeline::{ExecutionMetrics, Interval, PollExecution};

    let task = RuntimeTaskSummary {
        task_id: 7,
        runtime_id: 3,
        metrics: ExecutionMetrics {
            poll_executions: vec![
                PollExecution {
                    interval: Interval { start: 10, end: 20 },
                    poll_delay: Some(std::time::Duration::from_nanos(30)),
                    identity: None,
                },
                PollExecution {
                    interval: Interval { start: 30, end: 60 },
                    poll_delay: None,
                    identity: None,
                },
                PollExecution {
                    interval: Interval { start: 70, end: 90 },
                    poll_delay: Some(std::time::Duration::from_nanos(30)),
                    identity: None,
                },
            ],
            ..ExecutionMetrics::default()
        },
        ..RuntimeTaskSummary::default()
    };
    let mut view = RuntimeViewState {
        detail_mode: RuntimeDetailMode::Polls,
        ..RuntimeViewState::new()
    };
    assert_eq!(sorted_task_poll_orders(&task, view), vec![0, 1, 2]);
    view.poll_sort = TaskPollSort::Duration;
    assert_eq!(sorted_task_poll_orders(&task, view), vec![0, 2, 1]);
    view.poll_descending = true;
    assert_eq!(sorted_task_poll_orders(&task, view), vec![1, 2, 0]);
    view.poll_sort = TaskPollSort::PollDelay;
    view.poll_descending = false;
    assert_eq!(sorted_task_poll_orders(&task, view), vec![0, 2, 1]);
    view.poll_descending = true;
    assert_eq!(sorted_task_poll_orders(&task, view), vec![1, 0, 2]);

    view.poll_sort = TaskPollSort::Order;
    view.poll_descending = false;
    assert!(handle_task_polls_key(KeyCode::Up, &mut view, &task));
    assert_eq!(view.selected_poll(3, 7), Some(0));
    assert_eq!(view.selected_poll(4, 7), None);
    assert_eq!(view.selected_poll(3, 8), None);
    assert_eq!(view.selected_poll(4, 8), None);
    assert!(handle_task_polls_key(KeyCode::End, &mut view, &task));
    assert_eq!(view.selected_poll(3, 7), Some(2));
    assert!(handle_task_polls_key(KeyCode::Down, &mut view, &task));
    assert_eq!(view.selected_poll(3, 7), Some(2));
    view.events.event_selected = 3;
    assert!(handle_task_polls_key(KeyCode::Up, &mut view, &task));
    assert_eq!(view.selected_poll(3, 7), Some(1));
    assert_eq!(view.events.event_selected, 0);
    view.selected_poll = None;
    assert!(handle_task_polls_key(KeyCode::Down, &mut view, &task));
    assert_eq!(view.selected_poll(3, 7), Some(0));
    assert!(handle_task_polls_key(KeyCode::PageUp, &mut view, &task));
    assert_eq!(view.selected_poll, Some((3, 7, 0)));
    assert!(handle_task_polls_key(KeyCode::PageDown, &mut view, &task));
    assert_eq!(view.selected_poll, Some((3, 7, 2)));
    view.poll_descending = true;
    view.events.event_selected = 5;
    view.events.stack_scroll = 4;
    view.events.stack_horizontal_scroll = 3;
    assert!(handle_task_polls_key(KeyCode::Char(']'), &mut view, &task));
    assert_eq!(
        (view.poll_sort, view.poll_descending, view.selected_poll),
        (TaskPollSort::Duration, false, None)
    );
    assert_eq!(view.events, TaskEventsViewState::new());
    view.selected_poll = Some((3, 7, 0));
    view.events.event_selected = 5;
    assert!(handle_task_polls_key(KeyCode::Char('r'), &mut view, &task));
    assert_eq!((view.poll_descending, view.selected_poll), (true, None));
    assert_eq!(view.events, TaskEventsViewState::new());
    assert!(handle_task_polls_key(KeyCode::Home, &mut view, &task));
    assert_eq!(view.selected_poll, Some((3, 7, 1)));
    view.events.event_selected = 5;
    view.events.stack_scroll = 4;
    assert!(handle_task_polls_key(KeyCode::Backspace, &mut view, &task));
    assert_eq!((view.detail_mode, view.selected_poll), (RuntimeDetailMode::Task, None));
    assert_eq!(view.events, TaskEventsViewState::new());
    let empty = RuntimeTaskSummary::default();
    let unchanged = view;
    assert!(!handle_task_polls_key(KeyCode::Char('r'), &mut view, &empty));
    assert_eq!(view, unchanged);
}

#[test]
fn paging_down_without_a_selected_poll_advances_one_page() {
    use super::super::runtime::RuntimeTaskSummary;
    use super::super::runtime_timeline::{ExecutionMetrics, Interval, PollExecution};

    let task = RuntimeTaskSummary {
        task_id: 8,
        runtime_id: 3,
        metrics: ExecutionMetrics {
            poll_executions: (0..30)
                .map(|index| PollExecution {
                    interval: Interval {
                        start: index * 10,
                        end: index * 10 + 1,
                    },
                    poll_delay: None,
                    identity: None,
                })
                .collect(),
            ..ExecutionMetrics::default()
        },
        ..RuntimeTaskSummary::default()
    };
    let mut view = RuntimeViewState {
        detail_mode: RuntimeDetailMode::Polls,
        ..RuntimeViewState::new()
    };
    assert!(handle_task_polls_key(KeyCode::PageDown, &mut view, &task));
    assert_eq!(view.selected_poll, Some((3, 8, super::super::grid::PAGE_SIZE)));
}

#[test]
fn poll_delay_comparison_preserves_ties_and_places_unknown_last() {
    let delay = std::time::Duration::from_nanos(30);
    assert_eq!(compare_poll_delays(Some(delay), Some(delay)), std::cmp::Ordering::Equal);
    assert_eq!(compare_poll_delays(Some(delay), None), std::cmp::Ordering::Less);
    assert_eq!(compare_poll_delays(None, Some(delay)), std::cmp::Ordering::Greater);
    assert_eq!(compare_poll_delays(None, None), std::cmp::Ordering::Equal);
}

#[test]
fn runtime_task_keys_are_consumed_before_top_level_tab_navigation() {
    let mut app = App::offline("capture.seismograph".into());
    app.screen = Screen::Offline {
        path: "capture.seismograph".into(),
        tab: MonitorTab::RuntimeTask,
        snapshot: Some(runtime_capture(&[1])),
    };
    app.runtime_view.detail_mode = RuntimeDetailMode::Group;
    app.runtime_view.group_selected_explicitly = true;

    assert!(!app.handle_key(KeyCode::Right));
    assert!(matches!(
        app.screen,
        Screen::Offline {
            tab: MonitorTab::RuntimeTask,
            ..
        }
    ));
    assert_eq!(app.runtime_view.activity_scroll, 1);
    assert!(!app.handle_key(KeyCode::Left));
    assert_eq!(app.runtime_view.activity_scroll, 0);
    app.runtime_view.activity_scroll = 3;
    assert!(!app.handle_key(KeyCode::Left));
    assert_eq!(app.runtime_view.activity_scroll, 2);
}

#[test]
fn runtime_without_a_task_does_not_consume_detail_navigation() {
    let mut view = RuntimeViewState {
        detail_mode: RuntimeDetailMode::Task,
        activity_scroll: 3,
        ..RuntimeViewState::new()
    };
    assert!(!handle_runtime_task_key(KeyCode::Left, KeyModifiers::NONE, &mut view, None));
    assert_eq!(view.activity_scroll, 3);
}

#[test]
fn histogram_toggle_does_not_act_on_an_individual_blocking_task() {
    let capture = runtime_task_capture_with_worker(true);
    let mut view = RuntimeViewState {
        focus: RuntimeWorkersFocus::Blocking,
        detail_mode: RuntimeDetailMode::Task,
        group_selected_explicitly: true,
        task_selected_explicitly: true,
        ..RuntimeViewState::new()
    };
    assert!(super::super::runtime_model_ui::detail_task(&capture, view).is_some());

    assert!(!handle_runtime_task_key(
        KeyCode::Char('t'),
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.group_histogram, GroupHistogram::Primary);
}

#[test]
fn task_search_reports_when_the_capture_disappears() {
    let mut app = connected_app(MonitorTab::RuntimeTask);
    let Screen::Connected { snapshot, .. } = &mut app.screen else {
        unreachable!();
    };
    *snapshot = Some(runtime_task_capture());
    app.handle_key_with_modifiers(KeyCode::Char('f'), KeyModifiers::CONTROL);
    let Screen::Connected { snapshot, .. } = &mut app.screen else {
        unreachable!();
    };
    *snapshot = None;
    app.handle_key(KeyCode::Char('7'));
    app.handle_key(KeyCode::Enter);

    assert_eq!(
        app.task_search_popup.unwrap().error.as_deref(),
        Some("No runtime snapshot is loaded.")
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one drilldown scenario verifies the dependent task, poll, event, and group transitions"
)]
fn runtime_task_drilldown_moves_between_task_polls_and_events() {
    let capture = runtime_task_capture();
    let mut view = RuntimeViewState {
        section: RuntimeSectionFocus::GroupTasks,
        group_selected_explicitly: true,
        task_selected_explicitly: true,
        detail_mode: RuntimeDetailMode::Task,
        ..RuntimeViewState::new()
    };

    assert!(handle_runtime_task_key(
        KeyCode::Enter,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.detail_mode, RuntimeDetailMode::Polls);
    assert_eq!(view.selected_poll, Some((1, 7, 0)));
    assert!(handle_runtime_task_key(
        KeyCode::Down,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));

    assert!(handle_runtime_task_key(
        KeyCode::Char('e'),
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.detail_mode, RuntimeDetailMode::Events);
    view.events.event_selected = 9;
    view.events.stack_scroll = 8;
    view.events.stack_horizontal_scroll = 7;
    view.detail_mode = RuntimeDetailMode::Polls;
    assert!(handle_runtime_task_key(
        KeyCode::Char('e'),
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.events, TaskEventsViewState::new());
    assert!(handle_runtime_task_key(
        KeyCode::Down,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.events.event_selected, 0);
    assert!(handle_runtime_task_key(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.detail_mode, RuntimeDetailMode::Polls);

    view.detail_mode = RuntimeDetailMode::Group;
    view.group_selected_explicitly = false;
    assert!(!handle_runtime_task_key(
        KeyCode::Right,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    view.group_selected_explicitly = true;
    view.selected_poll = Some((1, 7, 0));
    assert!(handle_runtime_task_key(
        KeyCode::Char('e'),
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.detail_mode, RuntimeDetailMode::Events);

    view.detail_mode = RuntimeDetailMode::Task;
    view.group_selected_explicitly = false;
    view.selected_poll = None;
    assert!(handle_runtime_task_key(
        KeyCode::Enter,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.detail_mode, RuntimeDetailMode::Polls);

    view.detail_mode = RuntimeDetailMode::Task;
    view.selected_poll = None;
    view.activity_scroll = 0;
    assert!(handle_runtime_task_key(
        KeyCode::Left,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(
        (view.detail_mode, view.activity_scroll, view.selected_poll),
        (RuntimeDetailMode::Task, 0, None)
    );

    view.detail_mode = RuntimeDetailMode::Polls;
    view.selected_poll = None;
    assert!(!handle_runtime_task_key(
        KeyCode::Enter,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.selected_poll, None);

    view.detail_mode = RuntimeDetailMode::Group;
    view.group_selected_explicitly = true;
    view.selected_poll = None;
    assert!(!handle_runtime_task_key(
        KeyCode::Enter,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
}

#[test]
fn group_shortcut_only_returns_to_a_selected_group_and_toggles_the_blocking_histogram() {
    let press = |view: &mut RuntimeViewState| handle_runtime_task_key(KeyCode::Char('g'), KeyModifiers::NONE, view, None);
    for focus in [RuntimeWorkersFocus::Asynchronous, RuntimeWorkersFocus::Blocking] {
        let mut view = RuntimeViewState {
            focus,
            detail_mode: RuntimeDetailMode::Task,
            activity_scroll: 9,
            ..RuntimeViewState::new()
        };
        let original = view;
        assert!(!press(&mut view));
        assert_eq!(view, original);

        view.group_selected_explicitly = true;
        assert!(press(&mut view));
        assert_eq!(view.detail_mode, RuntimeDetailMode::Group);
        assert_eq!(view.activity_scroll, 0);
        assert_eq!(
            view.group_histogram == original.group_histogram,
            focus == RuntimeWorkersFocus::Asynchronous
        );
        assert!(press(&mut view));
        assert_eq!(view.group_histogram, original.group_histogram);
    }
}

#[test]
fn runtime_group_detail_scroll_is_bounded_and_can_scroll_a_page() {
    let mut view = RuntimeViewState {
        detail_mode: RuntimeDetailMode::Group,
        group_selected_explicitly: true,
        ..RuntimeViewState::new()
    };
    for (key, expected) in [
        (KeyCode::Left, 0),
        (KeyCode::PageUp, 0),
        (KeyCode::Right, 1),
        (KeyCode::PageDown, 6),
        (KeyCode::PageUp, 1),
        (KeyCode::Left, 0),
    ] {
        assert!(handle_runtime_task_key(key, KeyModifiers::NONE, &mut view, None));
        assert_eq!(view.activity_scroll, expected);
    }

    let limit = usize::from(u16::MAX);
    for key in [KeyCode::Right, KeyCode::PageDown] {
        view.activity_scroll = limit;
        assert!(handle_runtime_task_key(key, KeyModifiers::NONE, &mut view, None));
        assert_eq!(view.activity_scroll, limit);
    }
    for (mode, focus) in [
        (RuntimeDetailMode::Group, RuntimeWorkersFocus::Asynchronous),
        (RuntimeDetailMode::Polls, RuntimeWorkersFocus::Blocking),
    ] {
        view.detail_mode = mode;
        view.focus = focus;
        let unchanged = view;
        assert!(!handle_runtime_task_key(KeyCode::Char('t'), KeyModifiers::NONE, &mut view, None));
        assert_eq!(view, unchanged);
    }
}

#[test]
fn applying_a_filter_clears_heap_runtime_and_hotspot_selections() {
    let mut app = connected_app(MonitorTab::Heaps);
    app.heap_view.native.selected_owner = Some(12);
    app.heap_view.mimalloc.selected_owner = Some(13);
    app.runtime_view.asynchronous_selected = 2;
    app.runtime_view.asynchronous_task_selected = 3;
    app.runtime_view.group_selected_explicitly = true;
    app.runtime_view.selected_poll = Some((1, 7, 0));
    app.hotspot_view.selected = 4;

    app.reset_filtered_views();

    assert_eq!(app.heap_view.native.selected_owner, None);
    assert_eq!(app.heap_view.mimalloc.selected_owner, None);
    assert_eq!(app.runtime_view, RuntimeViewState::new());
    assert_eq!(app.hotspot_view.selected, 0);
}

#[test]
fn stack_navigation_moves_one_line_and_filtering_returns_to_the_top() {
    let mut allocation = AllocationViewState::new();
    let mut primitive = PrimitiveViewState::new();
    let mut thread = ThreadViewState::new();
    for (key, expected) in [(KeyCode::PageDown, 1), (KeyCode::PageDown, 2), (KeyCode::PageUp, 1)] {
        assert!(handle_allocation_key(key, &mut allocation, None));
        assert!(handle_primitive_key(key, &mut primitive, None));
        assert!(handle_thread_key(key, &mut thread, None));
        assert_eq!(
            [allocation.stack_scroll, primitive.stack_scroll, thread.stack_scroll],
            [expected; 3]
        );
    }

    assert!(handle_thread_key(KeyCode::Char('f'), &mut thread, None));
    assert_eq!(thread.stack_scroll, 0);
}

#[test]
fn hotspot_navigation_uses_the_loaded_report_count() {
    use std::sync::OnceLock;

    use seismograph_model::hotspot::{Finding, FindingKind, Report, Severity};

    let finding = |title: &str| Finding {
        severity: Severity::High,
        kind: FindingKind::Allocation,
        title: title.into(),
        evidence: String::new(),
        location: String::new(),
        explanation: String::new(),
        next_step: String::new(),
        score: 1,
        source: None,
    };
    let mut capture = empty_capture();
    capture.hotspots = OnceLock::from(Ok(Report {
        findings: vec![finding("first"), finding("second")],
        ..Report::default()
    }));
    let mut view = HotspotViewState::new();

    assert!(handle_hotspot_key(KeyCode::Down, &mut view, Some(&capture)));
    assert_eq!(view.selected, 1);
    for key in ['[', ']'] {
        assert!(handle_hotspot_key(KeyCode::Char(key), &mut view, Some(&capture)));
        assert_eq!(view.selected, 0);
        assert!(handle_hotspot_key(KeyCode::Down, &mut view, Some(&capture)));
    }
    let descending = view.descending;
    assert!(handle_hotspot_key(KeyCode::Char('r'), &mut view, Some(&capture)));
    assert_eq!((view.selected, view.descending), (0, !descending));
}

#[test]
fn snapshot_polling_reports_only_current_worker_changes() {
    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    let (sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    sender.send(CaptureMessage::Progress(CaptureStep::Decode)).unwrap();
    assert!(app.poll_snapshot_capture());
    assert_eq!(app.capture_step, Some(CaptureStep::Decode));

    let (sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    app.capture_generation = app.connection_generation + 1;
    sender.send(CaptureMessage::Progress(CaptureStep::Save)).unwrap();
    assert!(!app.poll_snapshot_capture());
    assert_eq!(app.capture_step, Some(CaptureStep::Decode));

    let (sender, receiver) = unbounded::<CaptureMessage>();
    drop(sender);
    app.capture_generation = app.connection_generation;
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.capture_receiver = Some(receiver);
    assert!(app.poll_snapshot_capture());
    assert_eq!(app.snapshot_error.as_deref(), Some("Snapshot capture worker stopped unexpectedly"));
}

#[test]
fn snapshot_polling_reports_recording_clear_and_completion_messages() {
    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.capture_generation = app.connection_generation;

    let (sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    sender
        .send(CaptureMessage::Recording(Ok(RecordingConfiguration::default())))
        .unwrap();
    assert!(app.poll_snapshot_capture());

    let (sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    sender.send(CaptureMessage::Cleared(Ok(()))).unwrap();
    assert!(app.poll_snapshot_capture());
    assert!(app.status.contains("Server buffers cleared"));

    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.capture_generation = app.connection_generation;
    let (sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    sender.send(CaptureMessage::Complete(Err("complete failed".into()))).unwrap();
    assert!(app.poll_snapshot_capture());
    assert_eq!(app.snapshot_error.as_deref(), Some("complete failed"));
}

#[test]
fn recorder_statistics_polling_reports_stale_and_current_results() {
    let mut app = connected_app(MonitorTab::Info);
    let (sender, receiver) = unbounded();
    sender.send(Ok(recorder_update_with_total(10))).unwrap();
    app.statistics_receiver = Some(receiver);
    app.screen = Screen::Browse;
    assert!(!app.poll_recorder_statistics());
    assert!(app.recorder_statistics.is_none());

    app = connected_app(MonitorTab::Info);
    let (sender, receiver) = unbounded();
    sender.send(Ok(recorder_update_with_total(10))).unwrap();
    app.statistics_receiver = Some(receiver);
    app.recording_unknown = true;
    assert!(app.poll_recorder_statistics());
    assert_eq!(app.recorder_statistics.map(|statistics| statistics.total_events), Some(10));
    assert!(!app.recording_unknown);

    let (sender, receiver) = unbounded();
    sender.send(Ok(recorder_update_with_total(20))).unwrap();
    app.statistics_receiver = Some(receiver);
    let (_recording_sender, recording_receiver) = unbounded();
    app.recording_receiver = Some(recording_receiver);
    assert!(!app.poll_recorder_statistics());
    assert_eq!(app.recorder_statistics.map(|statistics| statistics.total_events), Some(10));
}

#[test]
fn recording_configuration_polling_reports_idle_stale_and_current_results() {
    let mut app = connected_app(MonitorTab::Info);
    assert!(!app.poll_recording_configuration());

    let (sender, receiver) = unbounded();
    sender.send(Err("stale".into())).unwrap();
    app.recording_receiver = Some(receiver);
    app.recording_generation = app.connection_generation + 1;
    assert!(!app.poll_recording_configuration());
    assert_ne!(app.status, "stale");

    let (sender, receiver) = unbounded();
    sender.send(Err("current".into())).unwrap();
    app.recording_receiver = Some(receiver);
    app.recording_generation = app.connection_generation;
    assert!(app.poll_recording_configuration());
    assert_eq!(app.status, "current");
}

#[test]
fn worker_start_failures_are_reported_without_installing_receivers() {
    let mut app = App::new();
    let (_sender, discovery) = unbounded();
    assert!(app.finish_start_discovery(discovery, Err(std::io::Error::other("no threads"))));
    assert_eq!(app.status, "failed to start monitor discovery worker: no threads");
    assert!(app.discovery_receiver.is_none());

    let (_sender, statistics) = unbounded();
    assert!(app.finish_start_recorder_statistics(statistics, Err(std::io::Error::other("thread quota"))));
    assert_eq!(app.status, "failed to start recorder statistics worker: thread quota");
    assert!(app.statistics_receiver.is_none());
}

#[test]
fn refreshing_native_heaps_reconciles_invalid_navigation_before_restoring_it() {
    let mut view = HeapViewState::new();
    view.native.root = 5;
    view.native.selected_owner = Some(999);
    view.native.depth = super::super::native_ui::Depth::Detail;

    view.refresh_native(&empty_capture());

    assert_eq!(view.native.root, 0);
    assert_eq!(view.native.selected_owner, None);
    assert_eq!(view.native.depth, super::super::native_ui::Depth::Root);
}

#[test]
fn escape_closes_heap_dialogs_before_backing_up_or_leaving() {
    use super::super::native_ui::Depth;

    let mut app = App::offline("snapshot.seismograph".into());
    app.finish_offline_load(empty_capture());
    assert!(!app.handle_key(KeyCode::Char('2')));
    assert!(!app.handle_key(KeyCode::Enter));
    assert_eq!(app.heap_view.native.depth, Depth::Memory);

    assert!(!app.handle_key(KeyCode::Char('F')));
    assert!(app.filters.popup.is_some());
    assert!(!app.handle_key(KeyCode::Esc));
    assert!(app.filters.popup.is_none());
    assert_eq!(app.heap_view.native.depth, Depth::Memory);

    assert!(!app.handle_key(KeyCode::Esc));
    assert_eq!(app.heap_view.native.depth, Depth::Root);
    assert!(app.handle_key(KeyCode::Esc));

    let mut app = connected_app(MonitorTab::Heaps);
    assert!(!app.handle_key(KeyCode::Enter));
    assert!(!app.handle_key(KeyCode::Char('c')));
    assert!(app.recording_configuration_popup.is_some());
    assert!(!app.handle_key(KeyCode::Esc));
    assert!(app.recording_configuration_popup.is_none());
    assert_eq!(app.heap_view.native.depth, Depth::Memory);

    assert!(!app.handle_key(KeyCode::Char('1')));
    let (_sender, receiver) = unbounded();
    app.discovery_receiver = Some(receiver);
    assert!(!app.handle_key(KeyCode::Esc));
    assert!(matches!(app.screen, Screen::Browse));
}

#[test]
fn sampling_percentage_uses_precision_for_each_scale() {
    for (sampling, expected) in [
        (0, "100%"),
        (1, "100%"),
        (3, "33.3%"),
        (9, "11.1%"),
        (11, "9.09%"),
        (20, "5%"),
        (99, "1.01%"),
        (100, "1%"),
        (101, "0.99%"),
        (123, "0.813%"),
        (143, "0.699%"),
        (999, "0.1%"),
        (1_000, "0.1%"),
        (1001, "0.0999%"),
        (1234, "0.081%"),
        (9999, "0.01%"),
        (10_000, "0.01%"),
        (10001, "0.009999%"),
        (65_536, "0.001526%"),
        (1_000_000, "0.0001%"),
    ] {
        assert_eq!(format_sampling_percentage(sampling), expected, "{sampling}");
    }
}

#[test]
fn runtime_keys_switch_worker_category_and_section() {
    let mut view = RuntimeViewState::new();
    assert!(handle_runtime_key(KeyCode::Char('b'), &mut view, None));
    assert_eq!(view.focus, RuntimeWorkersFocus::Blocking);
    assert!(handle_runtime_key(KeyCode::Enter, &mut view, None));
    assert_eq!(view.section, RuntimeSectionFocus::TaskTypes);
    assert!(handle_runtime_key(KeyCode::Char('a'), &mut view, None));
    assert_eq!(view.focus, RuntimeWorkersFocus::Asynchronous);
    assert!(handle_runtime_key(KeyCode::Enter, &mut view, None));
    assert_eq!(view.section, RuntimeSectionFocus::GroupTasks);
    assert!(handle_runtime_key(KeyCode::Backspace, &mut view, None));
    assert_eq!(view.section, RuntimeSectionFocus::TaskTypes);
    assert!(!handle_runtime_key(KeyCode::Char('x'), &mut view, None));

    let original = RuntimeViewState::new();
    let mut unchanged = original;
    assert!(!handle_runtime_key(KeyCode::Tab, &mut unchanged, None));
    assert!(!handle_runtime_key(KeyCode::Backspace, &mut unchanged, None));
    assert_eq!(unchanged, original);
}

#[test]
fn runtime_group_task_home_and_end_select_tasks_explicitly_and_clear_poll_state() {
    let capture = runtime_task_capture();
    let mut view = RuntimeViewState {
        section: RuntimeSectionFocus::GroupTasks,
        group_selected_explicitly: true,
        task_selected_explicitly: false,
        detail_mode: RuntimeDetailMode::Group,
        selected_poll: Some((1, 7, 0)),
        ..RuntimeViewState::new()
    };
    view.events.event_selected = 3;

    assert!(handle_runtime_key(KeyCode::End, &mut view, Some(&capture)));
    assert_eq!(
        (
            view.task_selected_explicitly,
            view.detail_mode,
            view.selected_poll,
            view.events.event_selected,
        ),
        (true, RuntimeDetailMode::Task, None, 0)
    );

    view.selected_poll = Some((1, 7, 0));
    view.events.event_selected = 2;
    assert!(handle_runtime_key(KeyCode::Home, &mut view, Some(&capture)));
    assert_eq!(
        (
            view.task_selected_explicitly,
            view.detail_mode,
            view.selected_poll,
            view.events.event_selected,
        ),
        (true, RuntimeDetailMode::Task, None, 0)
    );

    let mut empty = RuntimeViewState {
        section: RuntimeSectionFocus::GroupTasks,
        task_selected_explicitly: false,
        detail_mode: RuntimeDetailMode::Group,
        ..RuntimeViewState::new()
    };
    assert!(handle_runtime_key(KeyCode::Up, &mut empty, None));
    assert!(!empty.task_selected_explicitly);
    assert_eq!(empty.detail_mode, RuntimeDetailMode::Group);
}

#[test]
fn completing_a_snapshot_capture_resets_primitive_navigation_and_task_click_state() {
    let mut app = connected_app(MonitorTab::Primitives);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.capture_generation = app.connection_generation;
    app.primitive_view.focus = PrimitiveFocus::Hotspots;
    app.primitive_view.primitive_selected = 2;
    app.primitive_view.operation_selected = 3;
    app.primitive_view.hotspot_selected = 4;
    app.primitive_view.stack_scroll = 5;
    app.last_runtime_task_click = Some((1, app.io.instant()));

    app.finish_snapshot_capture(Ok(CaptureOutcome {
        snapshot: empty_capture(),
        status: "Captured".into(),
    }));

    assert_eq!(
        (
            app.primitive_view.focus,
            app.primitive_view.primitive_selected,
            app.primitive_view.operation_selected,
            app.primitive_view.hotspot_selected,
            app.primitive_view.stack_scroll,
            app.last_runtime_task_click,
        ),
        (PrimitiveFocus::Types, 0, 0, 0, 0, None)
    );
}

#[test]
fn runtime_tab_renders_task_details_when_returning_from_poll_events_mode() {
    let mut app = App::offline("capture.seismograph".into());
    app.finish_offline_load(runtime_task_capture());
    if let Screen::Offline { tab, .. } = &mut app.screen {
        *tab = MonitorTab::Runtime;
    }
    app.runtime_view.section = RuntimeSectionFocus::GroupTasks;
    app.runtime_view.group_selected_explicitly = true;
    app.runtime_view.task_selected_explicitly = true;
    app.runtime_view.detail_mode = RuntimeDetailMode::Events;

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
    terminal.draw(|frame| app.draw_with_test_version(frame, "1.0.0")).unwrap();
    let rendered = super::super::test_ui::buffer_text(&terminal);
    assert!(rendered.contains("Task Details · #7"), "{rendered}");

    // Returning from Worker detail mode when a group was previously selected must still render Selection Details.
    app.runtime_view.detail_mode = RuntimeDetailMode::Worker;
    app.runtime_view.group_selected_explicitly = true;
    terminal.draw(|frame| app.draw_with_test_version(frame, "1.0.0")).unwrap();
    let rendered = super::super::test_ui::buffer_text(&terminal);
    assert!(rendered.contains("Selection Details"), "{rendered}");
}

#[test]
fn top_level_keys_respect_read_only_and_pending_capture() {
    let (io, control) = MonitorIo::new_mocked();
    let mut app = App::with_io(io);
    app.screen = Screen::Offline {
        path: "offline.seismograph".into(),
        tab: MonitorTab::Info,
        snapshot: None,
    };
    let mode = app.capture_mode;
    for code in ['s', 'c', 'd', 'C'] {
        assert!(!app.handle_key(KeyCode::Char(code)));
        assert_eq!(app.capture_mode, mode);
        assert!(app.capture_receiver.is_none());
        assert!(app.recording_configuration_popup.is_none());
    }
    app.screen = Screen::Browse;
    app.selected = 3;
    assert!(!app.handle_key(KeyCode::Up));
    assert_eq!(app.selected, 2);
    app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
    assert!(!app.handle_key(KeyCode::Up));
    app.recording_configuration_popup = None;
    let (_sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    assert!(!app.handle_key(KeyCode::Char('s')));
    assert!(app.capture_receiver.is_some());
    let owner = seismograph_protocol::monitor::MonitorOwner::WindowsSid("S-1-5-21-1-2-3-1001".into());
    let instance_id = seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]);
    app.screen = Screen::Connected {
        descriptor: MonitorDescriptor {
            name: "worker".into(),
            instance: None,
            process_id: 42,
            instance_id,
            endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                std::path::Path::new(r"C:\registry"),
                &owner,
                42,
                instance_id,
            ),
            owner,
        },
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Info,
        snapshot: None,
    };
    app.capture_receiver = None;
    let next = app.capture_mode.next();
    assert!(!app.handle_key(KeyCode::Char('d')));
    assert_eq!(app.capture_mode, next);
    assert!(app.status.starts_with(next.label()));
    assert_eq!(control.operations(), [seismograph_protocol::io::IoOperation::Instant]);
}

#[test]
fn nested_navigation_resets_only_dependent_selection() {
    let mut primitive = PrimitiveViewState {
        primitive_selected: 3,
        operation_selected: 4,
        hotspot_selected: 5,
        stack_scroll: 6,
        ..PrimitiveViewState::new()
    };
    handle_primitive_key(KeyCode::Up, &mut primitive, None);
    assert_eq!(
        (
            primitive.primitive_selected,
            primitive.operation_selected,
            primitive.hotspot_selected,
            primitive.stack_scroll
        ),
        (2, 0, 0, 0)
    );
    primitive.focus = PrimitiveFocus::Operations;
    primitive.operation_selected = 3;
    primitive.hotspot_selected = 4;
    primitive.stack_scroll = 6;
    handle_primitive_key(KeyCode::Up, &mut primitive, None);
    assert_eq!(
        (primitive.operation_selected, primitive.hotspot_selected, primitive.stack_scroll),
        (2, 0, 0)
    );
    primitive.focus = PrimitiveFocus::Hotspots;
    primitive.hotspot_selected = 3;
    primitive.stack_scroll = 6;
    handle_primitive_key(KeyCode::Up, &mut primitive, None);
    assert_eq!((primitive.hotspot_selected, primitive.stack_scroll), (2, 0));
    let mut thread = ThreadViewState {
        thread_selected: 3,
        operation_selected: 4,
        participant_selected: 5,
        object_selected: 6,
        stack_scroll: 7,
        ..ThreadViewState::new()
    };
    handle_thread_key(KeyCode::Up, &mut thread, None);
    assert_eq!(
        (
            thread.thread_selected,
            thread.operation_selected,
            thread.participant_selected,
            thread.object_selected,
            thread.stack_scroll
        ),
        (2, 0, 0, 0, 0)
    );
    thread.focus = ThreadFocus::Operations;
    thread.operation_selected = 3;
    thread.participant_selected = 4;
    thread.object_selected = 5;
    thread.stack_scroll = 6;
    handle_thread_key(KeyCode::Up, &mut thread, None);
    assert_eq!(
        (
            thread.operation_selected,
            thread.participant_selected,
            thread.object_selected,
            thread.stack_scroll
        ),
        (2, 0, 0, 0)
    );
    thread.focus = ThreadFocus::Participants;
    thread.participant_selected = 3;
    thread.object_selected = 4;
    thread.stack_scroll = 5;
    handle_thread_key(KeyCode::Up, &mut thread, None);
    assert_eq!(
        (thread.participant_selected, thread.object_selected, thread.stack_scroll),
        (2, 0, 0)
    );
    assert!(handle_thread_key(KeyCode::Enter, &mut thread, None));
    assert_eq!(thread.focus, ThreadFocus::Objects);
    thread.focus = ThreadFocus::Objects;
    thread.stack_scroll = 3;
    handle_thread_key(KeyCode::PageUp, &mut thread, None);
    assert_eq!(thread.stack_scroll, 2);
    let mut allocation = AllocationViewState {
        selected: 3,
        stack_scroll: 4,
        ..AllocationViewState::new()
    };
    handle_allocation_key(KeyCode::Up, &mut allocation, None);
    assert_eq!((allocation.selected, allocation.stack_scroll), (2, 0));
}

fn populated_navigation_fixture() -> Box<CapturedSnapshot> {
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    let decoded = {
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = (1..=4)
                .map(|id| {
                    Event::new(
                        ThreadId::new(id),
                        EventSequence::new(1),
                        EventKind::ArcDeref,
                        EventPayload::Object(ObjectId::new(42)),
                    )
                    .timestamp(EventTimestamp::from_ticks(id))
                    .call_stack(vec![Address::new(id)])
                })
                .collect();
            value
        };
        value
    };
    super::super::snapshot::prepare(decoded).unwrap()
}

fn recorded_navigation_capture(second_address: u64) -> Box<CapturedSnapshot> {
    super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = seismograph::recorder::event::Events::new();
            value.events = (1..=4_u64)
                .map(|id| {
                    use seismograph::recorder::{alloc, event as raw, thread};
                    raw::Event::new(
                        thread::ThreadId::new(1),
                        raw::EventSequence::new(id),
                        if id <= 2 {
                            raw::EventKind::Allocation
                        } else {
                            raw::EventKind::Deallocation
                        },
                        raw::EventPayload::Allocation(
                            alloc::Allocation::new(
                                alloc::AllocationId::new(id),
                                alloc::EventThreadId::new(1),
                                alloc::HeapId::new(1),
                                alloc::HeapKind::General,
                                raw::Address::new(if id == 2 { second_address } else { id }),
                            )
                            .size(if id == 2 { 64 } else { 16 })
                            .alignment(8),
                        ),
                    )
                    .timestamp(raw::EventTimestamp::from_ticks(id))
                    .call_stack(vec![raw::Address::new(id)])
                })
                .collect();
            value
        };
        value
    })
    .unwrap()
}

#[test]
fn populated_navigation_counts_rows_and_clears_dependent_state() {
    let capture = populated_navigation_fixture();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 60)).unwrap();
    terminal
        .draw(|frame| {
            super::super::primitive_ui::draw(
                frame,
                &super::super::mouse::MouseRows::default(),
                [
                    ratatui::layout::Rect::new(0, 0, 180, 9),
                    ratatui::layout::Rect::new(0, 9, 180, 10),
                    ratatui::layout::Rect::new(0, 19, 80, 41),
                    ratatui::layout::Rect::new(80, 19, 100, 41),
                ],
                Some(&capture),
                None,
                PrimitiveViewState::new(),
            );
        })
        .unwrap();
    let allocation_capture = recorded_navigation_capture(2);
    assert_eq!(
        (
            allocation_capture.model().allocations().records().len(),
            allocation_capture.model().allocations().hotspots().len()
        ),
        (4, 2)
    );
    for (events, expected) in [(false, 1), (true, 2)] {
        let mut view = AllocationViewState {
            events,
            ..AllocationViewState::new()
        };
        terminal
            .draw(|frame| {
                super::super::allocation_ui::draw(
                    frame,
                    &super::super::mouse::MouseRows::default(),
                    [frame.area(), ratatui::layout::Rect::default()],
                    Some(&allocation_capture),
                    None,
                    view,
                );
            })
            .unwrap();
        assert!(handle_allocation_key(KeyCode::Down, &mut view, Some(&allocation_capture)));
        assert!(handle_allocation_key(KeyCode::Down, &mut view, Some(&allocation_capture)));
        assert_eq!(view.selected, expected);
    }
    let mut primitive = PrimitiveViewState {
        focus: PrimitiveFocus::Hotspots,
        hotspot_selected: 1,
        stack_scroll: 4,
        ..PrimitiveViewState::new()
    };
    assert!(handle_primitive_key(KeyCode::Down, &mut primitive, Some(&capture)));
    assert_eq!((primitive.hotspot_selected, primitive.stack_scroll), (2, 0));
    for focus in [PrimitiveFocus::Types, PrimitiveFocus::Operations] {
        primitive.focus = focus;
        primitive.primitive_selected = 0;
        primitive.operation_selected = 0;
        primitive.hotspot_selected = 4;
        primitive.stack_scroll = 5;
        assert!(handle_primitive_key(KeyCode::Down, &mut primitive, Some(&capture)));
        assert_eq!((primitive.hotspot_selected, primitive.stack_scroll), (0, 0));
        match focus {
            PrimitiveFocus::Types => assert_eq!((primitive.primitive_selected, primitive.operation_selected), (0, 0)),
            PrimitiveFocus::Operations => assert_eq!(primitive.operation_selected, 0),
            PrimitiveFocus::Hotspots => unreachable!(),
        }
    }
}

#[test]
fn populated_thread_and_heap_navigation_counts_and_resets() {
    let capture = populated_navigation_fixture();
    let operation_index = capture.model().threads().threads()[0]
        .operations()
        .iter()
        .position(|operation| operation.summary().events() > 0)
        .unwrap();
    let mut thread = ThreadViewState {
        focus: ThreadFocus::Participants,
        operation_selected: operation_index,
        participant_selected: 1,
        object_selected: 4,
        stack_scroll: 5,
        ..ThreadViewState::new()
    };
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 60)).unwrap();
    terminal
        .draw(|frame| {
            super::super::thread_ui::draw(
                frame,
                &super::super::mouse::MouseRows::default(),
                [frame.area(); 5],
                Some(&capture),
                None,
                thread,
            );
        })
        .unwrap();
    assert!(handle_thread_key(KeyCode::Down, &mut thread, Some(&capture)));
    assert_eq!(
        (thread.participant_selected, thread.object_selected, thread.stack_scroll),
        (2, 0, 0)
    );
    for focus in [ThreadFocus::Threads, ThreadFocus::Operations] {
        thread.focus = focus;
        thread.thread_selected = 0;
        thread.operation_selected = 0;
        thread.participant_selected = 3;
        thread.object_selected = 4;
        thread.stack_scroll = 5;
        assert!(handle_thread_key(KeyCode::Down, &mut thread, Some(&capture)));
        assert_eq!(
            (thread.participant_selected, thread.object_selected, thread.stack_scroll),
            (0, 0, 0)
        );
        match focus {
            ThreadFocus::Threads => assert_eq!((thread.thread_selected, thread.operation_selected), (1, 0)),
            ThreadFocus::Operations => {
                assert_eq!(
                    thread.operation_selected,
                    capture.model().threads().threads()[0].operations().len().saturating_sub(1).min(1)
                );
            }
            _ => unreachable!(),
        }
    }
    let native = crate::mimalloc_view::fixture::source(&crate::native_view::fixture::snapshot().into());
    let capture = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.sources = vec![native];
        value
    })
    .unwrap();
    let mut heap = HeapViewState::new();
    assert!(handle_heap_key(KeyCode::Down, &mut heap, Some(&capture), usize::MAX));
    assert_eq!(heap.native.root, 1);
    assert!(handle_heap_key(KeyCode::Down, &mut heap, Some(&capture), usize::MAX));
    assert_eq!(heap.native.root, 2);
}

fn descriptor(id: u8) -> MonitorDescriptor {
    MonitorDescriptor {
        name: format!("test-{id}"),
        instance: None,
        process_id: u32::from(id),
        instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([id; 16]),

        owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

        endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
            &std::env::temp_dir(),
            &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
            u32::from(id),
            seismograph_protocol::monitor::InstanceId::from_bytes([id; 16]),
        ),
    }
}

fn empty_capture() -> Box<CapturedSnapshot> {
    let mut capture = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
    capture.captured_at = Some(SystemTime::UNIX_EPOCH);
    capture.captured_instant = Some(Instant::now());
    capture
}

fn connected_app(tab: MonitorTab) -> App {
    let mut app = App::new();
    app.screen = Screen::Connected {
        descriptor: descriptor(1),
        recording: RecordingConfiguration::default(),
        tab,
        snapshot: Some(empty_capture()),
    };
    app
}

fn connected_fields(screen: &Screen) -> Option<(seismograph_protocol::monitor::InstanceId, RecordingConfiguration, MonitorTab, bool)> {
    match screen {
        Screen::Browse | Screen::Offline { .. } => None,
        Screen::Connected {
            descriptor,
            recording,
            tab,
            snapshot,
        } => Some((descriptor.instance_id, *recording, *tab, snapshot.is_some())),
    }
}

#[test]
fn recording_fields_have_stable_labels_and_values() {
    let mut configuration = RecordingConfiguration::default();
    configuration.allocations.enabled = true;
    configuration.allocations.capture_backtraces = true;
    configuration.allocations.sampling_one_in = 8;
    configuration.general_events.enabled = true;
    configuration.general_events.capture_backtraces = true;
    configuration.general_events.sampling_one_in = 20;
    configuration.arc_dereferences.enabled = true;
    configuration.arc_dereferences.capture_backtraces = true;
    configuration.arc_dereferences.sampling_one_in = 100;
    configuration.runtime_tasks.enabled = true;
    configuration.runtime_tasks.capture_backtraces = false;
    configuration.io.enabled = true;
    configuration.io.capture_backtraces = true;
    configuration.io.sampling_one_in = 4;
    configuration.cache.enabled = true;
    configuration.cache.capture_backtraces = true;
    configuration.cache.sampling_one_in = 10;
    configuration.event_capacity_per_thread = 1_024;

    let popup = RecordingConfigurationPopup::new(configuration);
    assert_eq!(RecordingConfigurationField::RuntimeTaskBacktraces.value(popup), "off");
    assert_eq!(
        popup
            .fields()
            .into_iter()
            .map(|field| (field.label(), field.value(popup)))
            .collect::<Vec<_>>(),
        vec![
            ("Allocations", "custom".into()),
            ("  Backtraces", "on".into()),
            ("  Sampling", "1/8 (12.5%)".into()),
            ("Events", "custom".into()),
            ("  Backtraces", "on".into()),
            ("  Sampling", "1/20 (5%)".into()),
            ("Arc", "custom".into()),
            ("  Backtraces", "on".into()),
            ("  Sampling", "1/100 (1%)".into()),
            ("Runtime tasks", "custom".into()),
            ("  Backtraces", "off".into()),
            ("I/O", "custom".into()),
            ("  Backtraces", "on".into()),
            ("  Sampling", "1/4 (25%)".into()),
            ("Cache", "custom".into()),
            ("  Backtraces", "on".into()),
            ("  Sampling", "1/10 (10%)".into()),
            ("Event buffer capacity", "1024 events / thread".into()),
        ]
    );
}

#[test]
fn recording_modes_expand_custom_fields_and_normalize_on_apply() {
    let mut popup = RecordingConfigurationPopup::new(RecordingConfiguration::default());
    RecordingConfigurationField::AllocationRecording.adjust(&mut popup, 1);
    let on_fields = popup.fields();
    RecordingConfigurationField::AllocationRecording.adjust(&mut popup, 1);
    let custom_fields = popup.fields();
    RecordingConfigurationField::AllocationBacktraces.adjust(&mut popup, 1);
    RecordingConfigurationField::AllocationSampling.adjust(&mut popup, 1);
    let configuration = popup.configuration();
    assert_eq!(
        (on_fields, custom_fields, configuration.allocations,),
        (
            vec![
                RecordingConfigurationField::AllocationRecording,
                RecordingConfigurationField::GeneralRecording,
                RecordingConfigurationField::ArcDereferenceRecording,
                RecordingConfigurationField::RuntimeTaskRecording,
                RecordingConfigurationField::IoRecording,
                RecordingConfigurationField::CacheRecording,
                RecordingConfigurationField::EventBufferCapacity,
            ],
            vec![
                RecordingConfigurationField::AllocationRecording,
                RecordingConfigurationField::AllocationBacktraces,
                RecordingConfigurationField::AllocationSampling,
                RecordingConfigurationField::GeneralRecording,
                RecordingConfigurationField::ArcDereferenceRecording,
                RecordingConfigurationField::RuntimeTaskRecording,
                RecordingConfigurationField::IoRecording,
                RecordingConfigurationField::CacheRecording,
                RecordingConfigurationField::EventBufferCapacity,
            ],
            seismograph_protocol::message::RecordingPolicy {
                enabled: true,
                capture_backtraces: true,
                sampling_one_in: 2,
            },
        )
    );
}

#[test]
fn view_state_resets_restore_navigation_origins() {
    let mut allocation = AllocationViewState::new();
    allocation.selected = 3;
    allocation.stack_scroll = 4;
    allocation.reset_position();
    let mut primitive = PrimitiveViewState::new();
    primitive.operation_selected = 3;
    primitive.hotspot_selected = 4;
    primitive.stack_scroll = 5;
    primitive.reset_operations();
    let mut heap = HeapViewState::new();
    heap.native.depth = super::super::native_ui::Depth::MemoryDetail;
    heap.mimalloc.root = 2;
    heap.mimalloc.selected_owner = Some(11);
    heap.mimalloc.class = 73;
    heap.mimalloc.scroll = 9;
    heap.mimalloc.depth = super::super::mimalloc_ui::Depth::Detail;
    heap.reset();
    let mut thread = ThreadViewState::new();
    thread.focus = ThreadFocus::Objects;
    thread.thread_selected = 2;
    thread.operation_selected = 3;
    thread.participant_selected = 4;
    thread.object_selected = 5;
    thread.stack_scroll = 6;
    thread.reset();
    let mut runtime = RuntimeViewState::new();
    runtime.runtime_selected = 2;
    runtime.focus = RuntimeWorkersFocus::Blocking;
    runtime.section = RuntimeSectionFocus::GroupTasks;
    runtime.blocking_selected = 2;
    runtime.blocking_task_selected = 3;
    runtime.task_selected = 3;
    runtime.task_selected_explicitly = true;
    runtime.activity_scroll = 4;
    runtime.reset();
    let mut io = IoViewState {
        focus: IoFocus::Operations,
        resource_selected: 2,
        operation_selected: 3,
        ..IoViewState::new()
    };
    io.reset();
    let mut cache = CacheViewState {
        focus: CacheFocus::Operations,
        tier_selected: 2,
        operation_selected: 3,
        ..CacheViewState::new()
    };
    cache.reset();
    let mut hotspot = HotspotViewState {
        selected: 3,
        ..HotspotViewState::new()
    };
    hotspot.reset();

    assert_eq!(
        (allocation, primitive, heap, thread, runtime, io, cache, hotspot),
        (
            AllocationViewState::new(),
            PrimitiveViewState::new(),
            HeapViewState::new(),
            ThreadViewState::new(),
            RuntimeViewState::new(),
            IoViewState::new(),
            CacheViewState::new(),
            HotspotViewState::new(),
        )
    );
}

#[test]
fn event_buffer_capacity_is_not_associated_with_a_recorder() {
    assert_eq!(RecordingConfigurationField::EventBufferCapacity.recorder(), None);
}

macro_rules! recording_configuration_regressions {
    ($cycle:ident, $backtraces:ident, $policy:ident, $mode:ident, $trace_field:ident, $sampling:expr) => {
        #[test]
        fn $cycle() {
            let mut configuration = RecordingConfiguration::default();
            configuration.$policy.enabled = true;
            configuration.$policy.capture_backtraces = $sampling != 1;
            configuration.$policy.sampling_one_in = $sampling;
            let mut app = connected_app(MonitorTab::Info);
            let mut popup = RecordingConfigurationPopup::new(configuration);
            popup.selected = popup
                .fields()
                .iter()
                .position(|field| *field == RecordingConfigurationField::$mode)
                .unwrap();
            app.recording_configuration_popup = Some(popup);

            app.handle_key(KeyCode::Left);
            let on = app.recording_configuration_popup.unwrap();
            app.handle_key(KeyCode::Left);
            let off = app.recording_configuration_popup.unwrap();
            app.handle_key(KeyCode::Left);
            let lower_bound = app.recording_configuration_popup.unwrap();
            app.handle_key(KeyCode::Char(' '));
            app.handle_key(KeyCode::Right);
            let restored = app.recording_configuration_popup.unwrap();
            app.handle_key(KeyCode::Right);
            let upper_bound = app.recording_configuration_popup.unwrap();

            let mut enabled = configuration;
            enabled.$policy.capture_backtraces = true;
            enabled.$policy.sampling_one_in = 1;
            let mut disabled = configuration;
            disabled.$policy.enabled = false;
            assert_eq!(
                (
                    on.configuration(),
                    off.configuration(),
                    lower_bound,
                    restored,
                    upper_bound,
                    on.field(),
                    off.field(),
                ),
                (
                    enabled,
                    disabled,
                    off,
                    popup,
                    popup,
                    RecordingConfigurationField::$mode,
                    RecordingConfigurationField::$mode,
                )
            );
        }

        #[test]
        fn $backtraces() {
            let mut configuration = RecordingConfiguration::default();
            configuration.$policy.enabled = true;
            configuration.$policy.capture_backtraces = true;
            let mut app = connected_app(MonitorTab::Info);
            let mut popup = RecordingConfigurationPopup::new(configuration);
            RecordingConfigurationField::$mode.adjust(&mut popup, 1);
            popup.selected = popup
                .fields()
                .iter()
                .position(|field| *field == RecordingConfigurationField::$trace_field)
                .unwrap();
            app.recording_configuration_popup = Some(popup);

            app.handle_key(KeyCode::Right);
            let toggled = app.recording_configuration_popup.unwrap();
            app.handle_key(KeyCode::Left);
            let restored = app.recording_configuration_popup.unwrap();

            let mut expected = configuration;
            expected.$policy.capture_backtraces = false;
            assert_eq!(
                (toggled.configuration(), toggled.fields(), restored),
                (expected, popup.fields(), popup)
            );
        }
    };
}

recording_configuration_regressions!(
    allocation_modes_preserve_custom_draft,
    allocation_backtraces_toggle_without_collapsing_custom_fields,
    allocations,
    AllocationRecording,
    AllocationBacktraces,
    8
);
recording_configuration_regressions!(
    general_modes_preserve_custom_draft,
    general_backtraces_toggle_without_collapsing_custom_fields,
    general_events,
    GeneralRecording,
    GeneralBacktraces,
    8
);
recording_configuration_regressions!(
    arc_modes_preserve_custom_draft,
    arc_backtraces_toggle_without_collapsing_custom_fields,
    arc_dereferences,
    ArcDereferenceRecording,
    ArcDereferenceBacktraces,
    8
);
recording_configuration_regressions!(
    runtime_modes_preserve_custom_draft,
    runtime_backtraces_toggle_without_collapsing_custom_fields,
    runtime_tasks,
    RuntimeTaskRecording,
    RuntimeTaskBacktraces,
    1
);
recording_configuration_regressions!(
    io_modes_preserve_custom_draft,
    io_backtraces_toggle_without_collapsing_custom_fields,
    io,
    IoRecording,
    IoBacktraces,
    8
);
recording_configuration_regressions!(
    cache_modes_preserve_custom_draft,
    cache_backtraces_toggle_without_collapsing_custom_fields,
    cache,
    CacheRecording,
    CacheBacktraces,
    8
);

macro_rules! recording_sampling_regression {
    ($name:ident, $policy:ident, $field:ident) => {
        #[test]
        fn $name() {
            let mut configuration = RecordingConfiguration::default();
            configuration.$policy.enabled = true;
            configuration.$policy.sampling_one_in = 8;
            let mut app = connected_app(MonitorTab::Info);
            let mut popup = RecordingConfigurationPopup::new(configuration);
            popup.selected = popup
                .fields()
                .iter()
                .position(|field| *field == RecordingConfigurationField::$field)
                .unwrap();
            app.recording_configuration_popup = Some(popup);

            app.handle_key(KeyCode::Right);
            let increased = app.recording_configuration_popup.unwrap().configuration();
            app.handle_key(KeyCode::Left);
            let restored = app.recording_configuration_popup.unwrap();
            let mut expected = configuration;
            expected.$policy.sampling_one_in = 16;
            assert_eq!((increased, restored), (expected, popup));
        }
    };
}

recording_sampling_regression!(allocation_sampling_edits_only_allocations, allocations, AllocationSampling);
recording_sampling_regression!(general_sampling_edits_only_events, general_events, GeneralSampling);
recording_sampling_regression!(arc_sampling_edits_only_arc, arc_dereferences, ArcDereferenceSampling);
recording_sampling_regression!(io_sampling_edits_only_io, io, IoSampling);
recording_sampling_regression!(cache_sampling_edits_only_cache, cache, CacheSampling);

#[test]
fn configuration_keyboard_navigation_clamps_and_edits_capacity() {
    let mut app = connected_app(MonitorTab::Info);
    app.handle_key(KeyCode::Char('c'));
    let original = app.recording_configuration_popup.unwrap();
    app.handle_key(KeyCode::Up);
    let at_start = app.recording_configuration_popup.unwrap();
    for _ in 0..original.fields().len() {
        app.handle_key(KeyCode::Down);
    }
    app.handle_key(KeyCode::Right);
    let increased = app.recording_configuration_popup.unwrap();
    app.handle_key(KeyCode::Left);
    let restored = app.recording_configuration_popup.unwrap();
    app.handle_key(KeyCode::Up);
    let previous = app.recording_configuration_popup.unwrap().field();

    let mut expected = original.draft;
    expected.event_capacity_per_thread = 131_072;
    assert_eq!(
        (
            at_start,
            increased.configuration(),
            restored.configuration(),
            restored.field(),
            previous
        ),
        (
            original,
            expected,
            original.draft,
            RecordingConfigurationField::EventBufferCapacity,
            RecordingConfigurationField::CacheRecording,
        )
    );
}

#[test]
fn tabs_cover_every_variant() {
    assert_eq!(
        [
            MonitorTab::Info,
            MonitorTab::Hotspots,
            MonitorTab::Heaps,
            MonitorTab::Allocations,
            MonitorTab::Primitives,
            MonitorTab::Threads,
            MonitorTab::Runtime,
            MonitorTab::RuntimeTask,
            MonitorTab::Io,
            MonitorTab::Cache,
        ]
        .map(|tab| (tab.index(), tab.next(), tab.previous())),
        [
            (0, MonitorTab::Hotspots, MonitorTab::Cache),
            (1, MonitorTab::Heaps, MonitorTab::Info),
            (2, MonitorTab::Allocations, MonitorTab::Hotspots),
            (3, MonitorTab::Primitives, MonitorTab::Heaps),
            (4, MonitorTab::Threads, MonitorTab::Allocations),
            (5, MonitorTab::Runtime, MonitorTab::Primitives),
            (6, MonitorTab::RuntimeTask, MonitorTab::Threads),
            (7, MonitorTab::Io, MonitorTab::Runtime),
            (8, MonitorTab::Cache, MonitorTab::RuntimeTask),
            (9, MonitorTab::Info, MonitorTab::Io),
        ]
    );
}

#[test]
fn recording_mode_changes_preserve_custom_values_until_apply() {
    let mut configuration = RecordingConfiguration::default();
    configuration.allocations.enabled = true;
    configuration.allocations.capture_backtraces = true;
    configuration.allocations.sampling_one_in = 8;
    let mut popup = RecordingConfigurationPopup::new(configuration);
    RecordingConfigurationField::AllocationRecording.adjust(&mut popup, -1);

    assert_eq!(
        (
            popup.mode(RecorderKind::Allocations),
            RecordingConfigurationField::AllocationRecording.value(popup),
            popup.draft.allocations.capture_backtraces,
            popup.configuration().allocations,
        ),
        (
            RecordingMode::On,
            "on".to_owned(),
            true,
            seismograph_protocol::message::RecordingPolicy {
                enabled: true,
                capture_backtraces: true,
                sampling_one_in: 1,
            }
        )
    );
}

#[test]
fn backtrace_toggle_preserves_recording() {
    let mut popup = RecordingConfigurationPopup::new(RecordingConfiguration::default());
    RecordingConfigurationField::GeneralRecording.adjust(&mut popup, 1);
    RecordingConfigurationField::GeneralRecording.adjust(&mut popup, 1);
    RecordingConfigurationField::GeneralBacktraces.adjust(&mut popup, 1);

    assert_eq!(
        (
            popup.configuration().general_events.enabled,
            popup.configuration().general_events.capture_backtraces
        ),
        (true, true)
    );
}

#[test]
fn configuration_choices_cover_protocol_bounds() {
    assert_eq!(
        (
            EVENT_BUFFER_CAPACITIES.first().copied(),
            EVENT_BUFFER_CAPACITIES.last().copied(),
            adjusted_value(1, &EVENT_BUFFER_CAPACITIES, -1),
            adjusted_value(1_000, &EVENT_BUFFER_CAPACITIES, 0),
            adjusted_value(u32::MAX, &EVENT_BUFFER_CAPACITIES, 1),
            EVENT_SAMPLING_RATES.first().copied(),
            EVENT_SAMPLING_RATES.last().copied(),
            adjusted_value(20, &EVENT_SAMPLING_RATES, -1),
            adjusted_value(1_000, &EVENT_SAMPLING_RATES, 0),
            advance_selection(0, 0),
            advance_selection(0, 3),
            advance_selection(2, 3),
        ),
        (
            Some(64),
            Some(1_048_576),
            64,
            1_024,
            1_048_576,
            Some(1),
            Some(65_536),
            16,
            1_024,
            0,
            1,
            2,
        )
    );
}

#[test]
fn configuration_popup_uses_arrow_keys_and_escape() {
    let mut app = App::new();
    app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
    app.handle_key(KeyCode::Down);
    let moved = app.recording_configuration_popup;
    app.handle_key(KeyCode::Esc);

    assert_eq!(moved.map(|popup| popup.selected), Some(1));
    assert_eq!(app.recording_configuration_popup, None);
}

#[test]
fn idle_polling_and_popup_keys_are_noops() {
    let mut app = App::new();
    assert!(connected_fields(&app.screen).is_none());
    let refresh = app.next_refresh();
    app.handle_recording_configuration_key(KeyCode::Char('x'));
    app.poll_snapshot_capture();
    app.poll_discovery();
    app.poll_recorder_statistics();
    app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
    app.handle_recording_configuration_key(KeyCode::Char('x'));

    assert_eq!((app.next_refresh(), app.status), (refresh, String::new()));
}

#[test]
fn configuration_popup_handles_modes_custom_settings_and_disconnected_apply() {
    let mut app = App::new();
    app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
    app.handle_key(KeyCode::Right);
    let after_right = app.recording_configuration_popup.unwrap();
    app.handle_key(KeyCode::Right);
    let after_custom = app.recording_configuration_popup.unwrap();
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Right);
    let backtraces = app.recording_configuration_popup.unwrap().draft.allocations.capture_backtraces;
    app.handle_key(KeyCode::Enter);

    assert_eq!(
        (
            after_right.mode(RecorderKind::Allocations),
            after_custom.mode(RecorderKind::Allocations),
            backtraces,
            app.recording_configuration_popup,
        ),
        (RecordingMode::On, RecordingMode::Custom, true, None)
    );
}

#[test]
fn configuration_popup_opens_with_current_configuration() {
    let mut app = App::new();
    let mut recording = RecordingConfiguration::default();
    recording.allocations.enabled = true;
    app.screen = Screen::Connected {
        descriptor: MonitorDescriptor {
            name: "test".into(),
            instance: None,
            process_id: 1,
            instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),

            owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

            endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                &std::env::temp_dir(),
                &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                1,
                seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),
            ),
        },
        recording,
        tab: MonitorTab::Info,
        snapshot: None,
    };

    app.handle_key(KeyCode::Char('c'));

    assert_eq!(app.recording_configuration_popup, Some(RecordingConfigurationPopup::new(recording)));
}

#[test]
fn cancelling_configuration_popup_discards_draft_changes() {
    let mut app = App::new();
    app.screen = Screen::Connected {
        descriptor: MonitorDescriptor {
            name: "unreachable".into(),
            instance: None,
            process_id: 1,
            instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),

            owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

            endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                &std::env::temp_dir(),
                &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                1,
                seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),
            ),
        },
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Info,
        snapshot: None,
    };
    app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
    app.handle_key(KeyCode::Esc);

    assert_eq!(
        (connected_fields(&app.screen).unwrap().1, app.recording_configuration_popup),
        (RecordingConfiguration::default(), None)
    );
}

#[test]
fn capture_mode_has_two_actions_and_defaults_to_continue() {
    assert_eq!(
        (CaptureMode::default(), CaptureMode::Continue.next(), CaptureMode::Stop.next()),
        (CaptureMode::Continue, CaptureMode::Stop, CaptureMode::Continue)
    );
}

#[test]
fn runtime_details_scroll_beyond_histogram_bins_and_keep_group_selection() {
    let mut view = RuntimeViewState {
        group_selected_explicitly: true,
        focus: RuntimeWorkersFocus::Blocking,
        ..RuntimeViewState::new()
    };
    for _ in 0..3 {
        assert!(handle_runtime_task_key(KeyCode::PageDown, KeyModifiers::NONE, &mut view, None));
    }

    assert_eq!(view.activity_scroll, 15);
    assert!(handle_runtime_task_key(KeyCode::Char('t'), KeyModifiers::NONE, &mut view, None));
    assert_eq!(view.detail_mode, RuntimeDetailMode::Group);
    assert_eq!(view.group_histogram, GroupHistogram::Secondary);
    assert_eq!(view.activity_scroll, 15);
    assert!(!handle_runtime_task_key(KeyCode::Char('e'), KeyModifiers::NONE, &mut view, None));
    assert!(handle_runtime_task_key(KeyCode::PageUp, KeyModifiers::NONE, &mut view, None));
    assert_eq!(view.activity_scroll, 10);
    assert!(handle_runtime_key(KeyCode::PageDown, &mut view, None));
    assert_eq!(view.activity_scroll, 15);
    assert!(handle_runtime_key(KeyCode::PageUp, &mut view, None));
    assert_eq!(view.activity_scroll, 10);
    view.activity_scroll = usize::from(u16::MAX);
    assert!(handle_runtime_key(KeyCode::PageDown, &mut view, None));
    assert_eq!(view.activity_scroll, usize::from(u16::MAX));
    assert!(handle_runtime_key(KeyCode::Up, &mut view, None));
    assert_eq!(view.activity_scroll, 0);
    assert!(handle_runtime_key(KeyCode::Char('t'), &mut view, None));
    assert_eq!(view.group_histogram, GroupHistogram::Primary);
    view.focus = RuntimeWorkersFocus::Asynchronous;
    assert!(!handle_runtime_key(KeyCode::Char('t'), &mut view, None));
    view.detail_mode = RuntimeDetailMode::Task;
    view.focus = RuntimeWorkersFocus::Blocking;
    assert!(!handle_runtime_key(KeyCode::Char('t'), &mut view, None));
}

#[test]
fn io_keyboard_navigation_uses_the_visible_resource_order() {
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
    use seismograph::recorder::thread::ThreadId;

    let capture = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = [(1, 1, 1), (2, 2, 10), (3, 2, 10), (4, 2, 10)]
                .map(|(operation, resource, bytes)| {
                    Event::new(
                        ThreadId::new(1),
                        EventSequence::new(operation),
                        EventKind::IoReadFinished,
                        EventPayload::Io(
                            IoEvent::new(
                                IoOperationId::from_raw(operation).unwrap(),
                                IoResourceId::from_raw(resource).unwrap(),
                                IoResourceKind::File,
                                IoOutcome::Success,
                            )
                            .requested_bytes(bytes)
                            .completed_bytes(bytes)
                            .buffer_len(bytes)
                            .buffer_span_count(1),
                        ),
                    )
                    .timestamp(EventTimestamp::from_ticks(operation))
                })
                .into();
            value
        };
        value
    })
    .unwrap();
    let mut app = App::offline("io-fixture.seismograph".into());
    app.finish_offline_load(capture);
    app.handle_key(KeyCode::Char('8'));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let Screen::Offline {
        snapshot: Some(capture), ..
    } = &app.screen
    else {
        panic!("offline fixture");
    };
    let mut view = IoViewState {
        focus: IoFocus::Operations,
        resource_sort: IoResourceSort::Completed,
        resource_descending: true,
        ..IoViewState::new()
    };

    assert!(handle_io_key(KeyCode::Down, &mut view, Some(capture)));
    assert!(handle_io_key(KeyCode::Down, &mut view, Some(capture)));

    assert_eq!(view.operation_selected, 2);
}

#[test]
fn browser_and_connected_keys_update_screen_state() {
    let mut app = App::new();
    app.instances = vec![
        Instance {
            descriptor: descriptor(1),
            recording: RecordingConfiguration::default(),
            server_version: None,
        },
        Instance {
            descriptor: descriptor(2),
            recording: RecordingConfiguration::default(),
            server_version: None,
        },
    ];
    assert!(app.handle_key(KeyCode::Char('q')));
    assert!(app.handle_key(KeyCode::Char('Q')));
    assert!(!app.handle_key(KeyCode::Char('x')));
    app.handle_key(KeyCode::Down);
    assert_eq!(app.selected, 1);
    app.handle_key(KeyCode::Down);
    assert_eq!(app.selected, 1);
    app.handle_key(KeyCode::Up);
    assert_eq!(app.selected, 0);
    app.handle_key(KeyCode::Enter);
    assert_eq!(connected_fields(&app.screen).unwrap().0, descriptor(1).instance_id);

    for (key, expected) in [
        (KeyCode::Char('2'), MonitorTab::Heaps),
        (KeyCode::Char('3'), MonitorTab::Allocations),
        (KeyCode::Char('4'), MonitorTab::Primitives),
        (KeyCode::Char('5'), MonitorTab::Threads),
        (KeyCode::Char('6'), MonitorTab::Runtime),
        (KeyCode::Char('7'), MonitorTab::RuntimeTask),
        (KeyCode::Char('8'), MonitorTab::Io),
        (KeyCode::Char('9'), MonitorTab::Cache),
        (KeyCode::Char('0'), MonitorTab::Hotspots),
        (KeyCode::Char('1'), MonitorTab::Info),
        (KeyCode::Left, MonitorTab::Cache),
        (KeyCode::Right, MonitorTab::Info),
        (KeyCode::Char('h'), MonitorTab::Cache),
        (KeyCode::Char('l'), MonitorTab::Info),
        (KeyCode::BackTab, MonitorTab::Cache),
        (KeyCode::Tab, MonitorTab::Info),
    ] {
        app.handle_key(key);
        assert_eq!(connected_fields(&app.screen).unwrap().2, expected);
    }
    app.handle_key(KeyCode::Char('d'));
    assert_eq!(app.capture_mode, CaptureMode::Stop);
    app.handle_key(KeyCode::Char('x'));
    app.handle_key(KeyCode::Esc);
    assert!(matches!(app.screen, Screen::Browse));

    let mut browser = App::new();
    browser.handle_key(KeyCode::Char('r'));
    assert!(browser.discovery_receiver.is_some());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one regression proves that every tab changes only its own navigation state"
)]
fn connected_tab_dispatch_updates_only_the_active_view() {
    let cases = [
        (MonitorTab::Heaps, KeyCode::Char(']')),
        (MonitorTab::Allocations, KeyCode::Char(']')),
        (MonitorTab::Primitives, KeyCode::Char(']')),
        (MonitorTab::Threads, KeyCode::Char('f')),
        (MonitorTab::Runtime, KeyCode::Char('b')),
        (MonitorTab::Io, KeyCode::Enter),
        (MonitorTab::Cache, KeyCode::Enter),
        (MonitorTab::Hotspots, KeyCode::Char(']')),
    ];

    let actual = cases.map(|(tab, key)| {
        let mut app = connected_app(tab);
        app.handle_key(key);
        (
            app.heap_view.backend,
            app.allocation_view.sort,
            app.primitive_view.type_sort,
            app.thread_view.stack_filter,
            app.runtime_view.focus,
            app.io_view.focus,
            app.cache_view.focus,
            app.hotspot_view.sort,
            connected_fields(&app.screen).unwrap().2,
        )
    });

    assert_eq!(
        actual,
        [
            (
                AllocatorBackend::Snmalloc,
                AllocationSort::Allocations,
                PrimitiveTypeSort::Contentions,
                AllocationStackFilter::Application,
                RuntimeWorkersFocus::Asynchronous,
                IoFocus::Resources,
                CacheFocus::Tiers,
                HotspotSort::Severity,
                MonitorTab::Heaps,
            ),
            (
                AllocatorBackend::Snmalloc,
                AllocationSort::AllocatedBytes,
                PrimitiveTypeSort::Contentions,
                AllocationStackFilter::Application,
                RuntimeWorkersFocus::Asynchronous,
                IoFocus::Resources,
                CacheFocus::Tiers,
                HotspotSort::Severity,
                MonitorTab::Allocations,
            ),
            (
                AllocatorBackend::Snmalloc,
                AllocationSort::Allocations,
                PrimitiveTypeSort::Type,
                AllocationStackFilter::Application,
                RuntimeWorkersFocus::Asynchronous,
                IoFocus::Resources,
                CacheFocus::Tiers,
                HotspotSort::Severity,
                MonitorTab::Primitives,
            ),
            (
                AllocatorBackend::Snmalloc,
                AllocationSort::Allocations,
                PrimitiveTypeSort::Contentions,
                AllocationStackFilter::All,
                RuntimeWorkersFocus::Asynchronous,
                IoFocus::Resources,
                CacheFocus::Tiers,
                HotspotSort::Severity,
                MonitorTab::Threads,
            ),
            (
                AllocatorBackend::Snmalloc,
                AllocationSort::Allocations,
                PrimitiveTypeSort::Contentions,
                AllocationStackFilter::Application,
                RuntimeWorkersFocus::Blocking,
                IoFocus::Resources,
                CacheFocus::Tiers,
                HotspotSort::Severity,
                MonitorTab::Runtime,
            ),
            (
                AllocatorBackend::Snmalloc,
                AllocationSort::Allocations,
                PrimitiveTypeSort::Contentions,
                AllocationStackFilter::Application,
                RuntimeWorkersFocus::Asynchronous,
                IoFocus::Operations,
                CacheFocus::Tiers,
                HotspotSort::Severity,
                MonitorTab::Io,
            ),
            (
                AllocatorBackend::Snmalloc,
                AllocationSort::Allocations,
                PrimitiveTypeSort::Contentions,
                AllocationStackFilter::Application,
                RuntimeWorkersFocus::Asynchronous,
                IoFocus::Resources,
                CacheFocus::Operations,
                HotspotSort::Severity,
                MonitorTab::Cache,
            ),
            (
                AllocatorBackend::Snmalloc,
                AllocationSort::Allocations,
                PrimitiveTypeSort::Contentions,
                AllocationStackFilter::Application,
                RuntimeWorkersFocus::Asynchronous,
                IoFocus::Resources,
                CacheFocus::Tiers,
                HotspotSort::Category,
                MonitorTab::Hotspots,
            ),
        ]
    );
}

#[test]
fn recording_popup_is_blocked_during_capture_and_recording_updates() {
    let mut app = connected_app(MonitorTab::Info);
    let (_capture_sender, capture_receiver) = unbounded();
    app.capture_receiver = Some(capture_receiver);
    app.handle_key(KeyCode::Char('c'));
    let while_capturing = app.recording_configuration_popup;
    app.recording_configuration_popup = None;
    app.capture_receiver = None;
    let (_recording_sender, recording_receiver) = unbounded();
    app.recording_receiver = Some(recording_receiver);
    app.handle_key(KeyCode::Char('c'));
    let while_recording = app.recording_configuration_popup;
    app.recording_receiver = None;
    app.handle_key(KeyCode::Char('c'));

    assert_eq!(
        (
            while_capturing.is_some(),
            while_recording,
            app.recording_configuration_popup.is_some()
        ),
        (false, None, true)
    );
}

#[test]
fn refresh_schedules_the_next_worker_for_each_screen() {
    let mut browse = App::new();
    let before = browse.next_refresh();
    assert!(!browse.refresh_with(|| Ok(Discovery::default()), |_descriptor| Ok(RecorderUpdate::default())));
    let browse_state = (browse.next_refresh() > before, browse.discovery_receiver.is_some());

    let mut connected = connected_app(MonitorTab::Info);
    assert!(!connected.refresh_with(|| Ok(Discovery::default()), |_descriptor| Ok(RecorderUpdate::default())));
    let connected_state = (connected.statistics_receiver.is_some(), connected.discovery_receiver.is_none());

    assert_eq!((browse_state, connected_state), ((true, true), (true, true)));
}

#[test]
fn connected_refresh_waits_for_in_flight_statistics_recording_or_capture() {
    let mut app = connected_app(MonitorTab::Info);
    let (statistics_sender, statistics) = unbounded();
    app.statistics_receiver = Some(statistics);
    assert!(!app.refresh_with(|| panic!("connected discovery"), |_| panic!("duplicate statistics")));
    statistics_sender.send(Ok(recorder_update_with_total(1))).unwrap();
    assert!(app.poll_recorder_statistics());

    let (_recording_sender, recording) = unbounded();
    app.recording_receiver = Some(recording);
    assert!(!app.refresh_with(|| panic!("connected discovery"), |_| panic!("statistics during recording update")));
    assert!(app.statistics_receiver.is_none());

    app.recording_receiver = None;
    let (_capture_sender, capture) = unbounded();
    app.capture_receiver = Some(capture);
    assert!(!app.refresh_with(|| panic!("connected discovery"), |_| panic!("statistics during capture")));
    assert!(app.statistics_receiver.is_none());
}

#[test]
fn capture_key_is_ignored_while_capture_is_running_or_browsing() {
    let mut app = App::new();
    app.handle_key(KeyCode::Char('s'));
    let (_sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    app.screen = Screen::Connected {
        descriptor: descriptor(1),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Info,
        snapshot: None,
    };
    app.handle_key(KeyCode::Char('s'));

    assert!(app.capture_receiver.is_some());
}

#[test]
fn capture_replaces_pending_activity_and_only_stop_marks_recording_unknown() {
    use seismograph_protocol::io::IoOperation;

    for stop in [false, true] {
        let (io, control) = MonitorIo::new_mocked();
        let mut app = connected_app(MonitorTab::Info);
        app.io = io;
        app.connection_generation = 2;
        app.snapshot_error = Some("previous capture failed".into());
        let (statistics_sender, statistics_receiver) = unbounded();
        app.statistics_receiver = Some(statistics_receiver);
        control.fail_next(IoOperation::Connect, std::io::ErrorKind::PermissionDenied.into());
        if stop {
            control.fail_next(IoOperation::Connect, std::io::ErrorKind::PermissionDenied.into());
            app.handle_key(KeyCode::Char('d'));
        }

        app.status = "previous capture status".into();
        app.handle_key(KeyCode::Char('s'));

        assert!(app.status.is_empty());
        assert!(app.snapshot_error.is_none());
        assert!(app.capture_is_current());
        assert!(matches!(app.capture_step, Some(CaptureStep::Capture)));
        assert!(app.has_animated_status());
        assert_eq!(app.recording_unknown, stop);
        assert!(statistics_sender.send(Ok(recorder_update_with_total(1))).is_err());
        let receiver = app.capture_receiver.as_ref().unwrap();
        let receive = || receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(receive(), CaptureMessage::Progress(CaptureStep::Capture)));
        if stop {
            assert!(matches!(receive(), CaptureMessage::Recording(Err(_))));
        }
        assert!(matches!(receive(), CaptureMessage::Complete(Err(_))));
    }
}

#[test]
fn allocation_keys_cover_navigation_sorting_and_scroll() {
    let mut view = AllocationViewState::new();
    assert!(handle_allocation_key(KeyCode::Char(']'), &mut view, None));
    assert_eq!(
        view,
        AllocationViewState {
            events: false,
            sort: AllocationSort::AllocatedBytes,
            descending: true,
            selected: 0,
            stack_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    );
    assert!(handle_allocation_key(KeyCode::Char('f'), &mut view, None));
    assert_eq!(view.stack_filter, AllocationStackFilter::All);

    let capture = recorded_navigation_capture(2);
    let total = super::super::allocation_ui::total(&capture, view.events);
    assert!(total > 0);
    view.selected = 2;
    view.stack_scroll = 2;
    for key in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::End,
        KeyCode::Home,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Char('['),
        KeyCode::Char('r'),
    ] {
        assert!(handle_allocation_key(key, &mut view, Some(&capture)));
    }
    assert_eq!(view.selected, 0);
    assert!(!handle_allocation_key(KeyCode::Char('x'), &mut view, None));
    assert!(!view.descending);
}

#[test]
fn allocation_keys_reset_the_selected_record_or_stack_as_needed() {
    let mut view = AllocationViewState::new();
    assert!(handle_allocation_key(KeyCode::PageDown, &mut view, None));
    assert_eq!(view.stack_scroll, 1);
    for key in [KeyCode::Char('['), KeyCode::Char(']'), KeyCode::Char('r')] {
        view.selected = 2;
        view.stack_scroll = 3;
        assert!(handle_allocation_key(key, &mut view, None));
        assert_eq!((view.selected, view.stack_scroll), (0, 0));
    }
    assert_eq!(view.sort, AllocationViewState::new().sort);
    assert!(!view.descending);

    view.selected = 2;
    view.stack_scroll = 3;
    assert!(handle_allocation_key(KeyCode::Char('f'), &mut view, None));
    assert_eq!(view.stack_filter, AllocationStackFilter::All);
    assert_eq!((view.selected, view.stack_scroll), (2, 0));
}

#[test]
fn activity_rate_handles_zero_time_counter_reset_and_overflow() {
    assert_eq!(
        (
            activity_rate(1_000, 2_500, Duration::from_millis(500)),
            activity_rate(10, 20, Duration::from_nanos(1)),
            activity_rate(20, 10, Duration::from_secs(1)),
            activity_rate(0, u64::MAX, Duration::from_millis(1)),
        ),
        (3_000, 0, 0, u64::MAX)
    );
}

#[test]
fn zero_activity_after_the_baseline_is_retained() {
    let mut app = App::new();
    app.record_activity(recorder_statistics_with_total(10));
    assert_eq!(app.activity_samples, VecDeque::new());

    app.record_activity(recorder_statistics_with_total(10));

    assert_eq!(
        app.activity_samples
            .iter()
            .map(|sample| sample.events_per_second)
            .collect::<Vec<_>>(),
        vec![0]
    );
}

#[test]
fn activity_history_is_bounded() {
    let mut app = App::new();
    for total in 0..=MAX_ACTIVITY_SAMPLES as u64 + 1 {
        app.record_activity(recorder_statistics_with_total(total));
    }

    assert_eq!(
        (
            app.activity_samples.len(),
            app.activity_samples.front().map(|sample| sample.total_events),
            app.activity_samples.back().map(|sample| sample.total_events),
        ),
        (MAX_ACTIVITY_SAMPLES, Some(2), Some(MAX_ACTIVITY_SAMPLES as u64 + 1))
    );
}

#[test]
fn capture_steps_advance_phase_progress() {
    assert_eq!(
        CaptureStep::ALL.map(|step| (step.index(), step.label(), step.progress())),
        [
            (0, "Capture process snapshot", 1.0 / 6.0),
            (1, "Decode telemetry", 1.0 / 2.0),
            (2, "Save snapshot file", 5.0 / 6.0),
        ]
    );
}

#[test]
fn failed_snapshot_capture_is_available_to_content_panels() {
    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);

    app.finish_snapshot_capture(Err("snapshot decode failed".into()));

    assert_eq!(app.snapshot_error.as_deref(), Some("snapshot decode failed"));
}

#[test]
fn clear_preserves_the_captured_view_and_resets_activity_baselines() {
    let (io, control) = MonitorIo::new_mocked();
    let mut app = connected_app(MonitorTab::Info);
    app.io = io;
    assert!(connected_snapshot_ptr(&Screen::Browse).is_none());
    let snapshot_before = connected_snapshot_ptr(&app.screen).unwrap();
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.clear_in_progress = true;
    app.record_recorder_update(recorder_update_with_total(100));
    control.advance_time(Duration::from_secs(1));
    app.record_recorder_update(recorder_update_with_total(110));
    app.info_thread_selected = 3;
    app.recording_unknown = true;
    let (statistics_sender, statistics_receiver) = unbounded();
    app.statistics_receiver = Some(statistics_receiver);
    let mut recording = RecordingConfiguration::default();
    recording.io.enabled = true;
    let (sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    sender.send(CaptureMessage::Recording(Ok(recording))).unwrap();
    sender.send(CaptureMessage::Cleared(Ok(()))).unwrap();
    app.poll_snapshot_capture();
    let snapshot_after = connected_snapshot_ptr(&app.screen).unwrap();
    assert_eq!(snapshot_before, snapshot_after);
    assert!(app.status.contains("Server buffers cleared"));
    assert!(app.activity_samples.is_empty());
    assert!(app.live_activity.samples.is_empty());
    assert!(app.recorder_statistics.is_none());
    assert!(app.activity_observed_at.is_none());
    assert_eq!(app.info_thread_selected, 0);
    assert!(!app.recording_unknown);
    assert_eq!(connected_fields(&app.screen).unwrap().1, recording);
    assert!(statistics_sender.send(Ok(recorder_update_with_total(1))).is_err());
    assert!(app.capture_receiver.is_none());
    assert!(app.capture_started_at.is_none());
    assert!(app.capture_instance_id.is_none());
    assert!(!app.clear_in_progress);
}

#[test]
fn stale_capture_and_clear_completions_cannot_mutate_a_new_connection() {
    for (instance_id, generation) in [(1, 1), (2, 0)] {
        let mut app = connected_app(MonitorTab::Info);
        app.capture_instance_id = Some(descriptor(instance_id).instance_id);
        app.connection_generation = generation;
        app.status = "new connection".into();
        let (sender, receiver) = unbounded();
        app.capture_receiver = Some(receiver);
        sender.send(CaptureMessage::Recording(Err("old connection failed".into()))).unwrap();
        sender.send(CaptureMessage::Cleared(Err("old clear failed".into()))).unwrap();
        app.poll_snapshot_capture();
        app.finish_snapshot_capture(Err("old capture failed".into()));
        assert_eq!(
            (app.status.as_str(), app.recording_unknown, app.snapshot_error),
            ("new connection", false, None)
        );
    }
}

#[test]
fn failed_reconciliation_marks_state_unknown_without_claiming_deallocation() {
    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.reconcile_recording(Err("connection lost".into()));
    assert_eq!(app.status, "Recording state unknown; refresh required: connection lost");
    app.finish_snapshot_capture(Err("stop response lost".into()));
    app.handle_key(KeyCode::Char('c'));
    assert!(app.recording_unknown);
    assert_eq!(app.status, "stop response lost");
    assert!(app.recording_configuration_popup.is_none());
}

#[test]
fn lifecycle_keys_are_blocked_by_configuration_and_modal_drafts() {
    let mut app = connected_app(MonitorTab::Info);
    let (_sender, receiver) = unbounded();
    app.recording_receiver = Some(receiver);
    for key in ['s', 'C'] {
        app.handle_key(KeyCode::Char(key));
    }
    assert!(app.capture_receiver.is_none());
    app.recording_receiver = None;
    app.handle_key(KeyCode::Char('c'));
    let draft = app.recording_configuration_popup;
    for key in ['s', 'C', 'd'] {
        app.handle_key(KeyCode::Char(key));
    }
    assert_eq!(app.recording_configuration_popup, draft);
    assert_eq!(app.capture_mode, CaptureMode::Continue);
    assert!(app.capture_receiver.is_none());
    app.recording_configuration_popup = None;
    app.handle_key(KeyCode::F(1));
    for key in ['s', 'C', 'd'] {
        app.handle_key(KeyCode::Char(key));
    }
    assert!(app.capture_receiver.is_none());
    assert_eq!(app.capture_mode, CaptureMode::Continue);
}

#[test]
fn stop_worker_reconciles_server_policy_after_a_capture_error() {
    stop_worker_after_a_capture_error(false);
}

#[test]
fn stop_worker_reports_cancellation_during_policy_reconciliation() {
    stop_worker_after_a_capture_error(true);
}

fn stop_worker_after_a_capture_error(cancel_before_reconciliation: bool) {
    use seismograph_protocol::message::{Request, Response};
    use seismograph_protocol::monitor::MonitorEndpoint;
    use seismograph_protocol::transport::Listener;
    use seismograph_protocol::{read_request, write_response};

    let (io, _) = MonitorIo::new_mocked();
    let directory = seismograph_protocol::discovery::Directory::current(&io).unwrap();
    let owner = io.current_owner().unwrap();
    let process_id = io.process_id();
    let instance_id = io.instance_id().unwrap();
    let descriptor = MonitorDescriptor {
        name: "worker".into(),
        instance: None,
        process_id,
        instance_id,
        endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
        owner,
    };
    let listener = Listener::bind(&io, &descriptor).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (sender, receiver) = unbounded();
    let mut receiver = Some(receiver);

    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            capture_connected_snapshot(&io, &descriptor, CaptureMode::Stop, |message| {
                send_capture_progress(&sender, message)
            })
        });
        for stop in [true, false] {
            let mut stream = loop {
                match listener.accept() {
                    Ok(stream) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(!worker.is_finished(), "capture returned before completing policy reconciliation");
                        thread::yield_now();
                    }
                    Err(error) => panic!("scripted accept failed: {error}"),
                }
            };
            assert_eq!(read_request(&mut stream).unwrap(), (1, Request::Hello));
            if !stop && cancel_before_reconciliation {
                drop(receiver.take());
            }
            write_response(
                &mut stream,
                1,
                &Response::Hello {
                    instance_id,
                    recording: RecordingConfiguration::default(),
                },
            )
            .unwrap();
            if stop {
                let request = read_request(&mut stream).unwrap();
                assert_eq!(request, (2, Request::CaptureSnapshotAndStop));
                write_response(&mut stream, 2, &Response::Error("source failed after recorder cleanup".into())).unwrap();
            }
        }
        let error = worker.join().unwrap().err().unwrap();

        if let Some(receiver) = receiver {
            assert_eq!(error, "monitor rejected the request: source failed after recorder cleanup");
            assert!(matches!(
                receiver.try_recv().unwrap(),
                CaptureMessage::Progress(CaptureStep::Capture)
            ));
            assert!(matches!(receiver.try_recv().unwrap(), CaptureMessage::Recording(Ok(configuration))
                    if configuration == RecordingConfiguration::default()));
            assert!(receiver.try_recv().err().unwrap().is_empty());
        } else {
            assert_eq!(error, "snapshot progress receiver closed");
        }
    });
}

#[test]
fn live_capture_prepares_a_queryable_model_and_preserves_capture_time_and_saved_bytes() {
    let payload = crate::mimalloc_view::fixture::snapshot();
    let source = crate::mimalloc_view::fixture::source(&payload);
    let bytes = crate::mimalloc_view::fixture::container(std::slice::from_ref(&source));
    let (io, control) = MonitorIo::new_mocked();
    control.advance_time(Duration::from_secs(3));
    let captured_at = io.system_time();
    let captured_instant = io.instant();

    let outcome = script_live_capture(&io, CaptureMode::Continue, &bytes).unwrap();

    assert_eq!(
        (outcome.snapshot.captured_at, outcome.snapshot.captured_instant),
        (Some(captured_at), Some(captured_instant)),
    );
    assert_eq!(
        outcome.snapshot.mimalloc_heaps().unwrap().summary().source().session_id(),
        payload.header.session_id
    );
    assert!(outcome.snapshot.heap_error.is_none());
    assert_eq!(outcome.status, "Captured; server buffers and recording policy preserved");
    assert_eq!(outcome.snapshot.model().capture().sources()[0].data, source.data);
    assert_eq!(
        control.file_bytes(&std::path::Path::new(".").join(format!("model-{}-3000000000.seismograph", io.process_id()))),
        Some(bytes),
    );
}

#[test]
fn live_capture_surfaces_persistence_failure_without_losing_the_stopped_capture() {
    use seismograph_protocol::io::IoOperation;

    let payload = crate::mimalloc_view::fixture::snapshot();
    let source = crate::mimalloc_view::fixture::source(&payload);
    let bytes = crate::mimalloc_view::fixture::container(&[source]);
    let (io, _) = MonitorIo::new_mocked();
    let outcome = script_live_capture(&io, CaptureMode::Stop, &bytes).unwrap();
    assert_eq!(outcome.status, "Captured; recording stopped and server ring buffers deallocated");

    let (io, control) = MonitorIo::new_mocked();
    control.fail_next(
        IoOperation::WriteSnapshot,
        std::io::Error::other("snapshot destination unavailable"),
    );
    let result = script_live_capture(&io, CaptureMode::Stop, &bytes).unwrap();
    assert_eq!(
        result.snapshot.mimalloc_heaps().unwrap().summary().source().session_id(),
        payload.header.session_id
    );
    assert_eq!(result.status, "snapshot destination unavailable");
}

#[test]
fn live_capture_reports_invalid_container_and_invalid_source() {
    let (io, _) = MonitorIo::new_mocked();
    let malformed = script_live_capture(&io, CaptureMode::Continue, b"not a snapshot").err().unwrap();
    assert_eq!(
        malformed,
        "invalid Seismograph snapshot: the seismograph snapshot is malformed or unsupported"
    );

    let (io, _) = MonitorIo::new_mocked();
    let mut source = crate::mimalloc_view::fixture::source(&crate::mimalloc_view::fixture::snapshot());
    source.data.clear();
    let bytes = crate::mimalloc_view::fixture::container(&[source]);
    let invalid = script_live_capture(&io, CaptureMode::Continue, &bytes).err().unwrap();
    // The model error appends a backtrace when backtrace capture is enabled.
    assert_eq!(
        invalid.lines().next().unwrap(),
        "invalid allocator source payload: native allocator payload: the payload ended before all fields were available"
    );
}

fn script_live_capture(io: &MonitorIo, mode: CaptureMode, bytes: &[u8]) -> Result<CaptureOutcome, String> {
    let (sender, _receiver) = unbounded();
    script_live_capture_with_progress(io, mode, bytes, |message| send_capture_progress(&sender, message))
}

#[test]
fn live_capture_does_not_save_after_cancellation() {
    use seismograph_protocol::io::IoOperation;

    let payload = crate::mimalloc_view::fixture::snapshot();
    let bytes = crate::mimalloc_view::fixture::container(&[crate::mimalloc_view::fixture::source(&payload)]);
    for canceled in [CaptureStep::Decode, CaptureStep::Save] {
        let (io, control) = MonitorIo::new_mocked();
        let (sender, receiver) = unbounded();
        let mut receiver = Some(receiver);
        let result = script_live_capture_with_progress(&io, CaptureMode::Continue, &bytes, |message| {
            if matches!(message, CaptureMessage::Progress(step) if step == canceled) {
                drop(receiver.take());
            }
            send_capture_progress(&sender, message)
        });

        assert!(matches!(result, Err(error) if error == "snapshot progress receiver closed"));
        assert!(!control.operations().contains(&IoOperation::WriteSnapshot));
    }
}

fn script_live_capture_with_progress(
    io: &MonitorIo,
    mode: CaptureMode,
    bytes: &[u8],
    report: impl FnMut(CaptureMessage) -> Result<(), String> + Send,
) -> Result<CaptureOutcome, String> {
    use seismograph_protocol::message::{Request, Response};
    use seismograph_protocol::monitor::MonitorEndpoint;
    use seismograph_protocol::transport::Listener;
    use seismograph_protocol::{read_request, write_response};

    let directory = seismograph_protocol::discovery::Directory::current(io).unwrap();
    let owner = io.current_owner().unwrap();
    let process_id = io.process_id();
    let instance_id = io.instance_id().unwrap();
    let descriptor = MonitorDescriptor {
        name: "model".into(),
        instance: None,
        process_id,
        instance_id,
        endpoint: MonitorEndpoint::for_instance(directory.path(), &owner, process_id, instance_id),
        owner,
    };
    thread::scope(|scope| {
        let listener = Listener::bind(io, &descriptor).unwrap();
        listener.set_nonblocking(true).unwrap();
        let worker = scope.spawn(|| capture_connected_snapshot(io, &descriptor, mode, report));
        for request in [
            Some(if mode == CaptureMode::Continue {
                Request::CaptureSnapshot(SnapshotOptions::default())
            } else {
                Request::CaptureSnapshotAndStop
            }),
            None,
        ]
        .into_iter()
        .take(if mode == CaptureMode::Continue { 1 } else { 2 })
        {
            let mut stream = loop {
                match listener.accept() {
                    Ok(stream) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            !worker.is_finished(),
                            "capture returned before requesting the snapshot or reconciling recording"
                        );
                        thread::yield_now();
                    }
                    Err(error) => panic!("scripted accept failed: {error}"),
                }
            };
            assert_eq!(read_request(&mut stream).unwrap(), (1, Request::Hello));
            write_response(
                &mut stream,
                1,
                &Response::Hello {
                    instance_id,
                    recording: RecordingConfiguration::default(),
                },
            )
            .unwrap();
            if let Some(request) = request {
                assert_eq!(read_request(&mut stream).unwrap(), (2, request));
                write_response(&mut stream, 2, &Response::Snapshot(bytes.to_vec())).unwrap();
            }
        }
        worker.join().unwrap()
    })
}

#[test]
fn capture_does_not_contact_the_monitor_after_its_progress_receiver_closes() {
    use seismograph_protocol::io::IoOperation;

    let (io, control) = MonitorIo::new_mocked();
    let descriptor = descriptor(1);
    let (sender, receiver) = unbounded();
    drop(receiver);

    let result = capture_connected_snapshot(&io, &descriptor, CaptureMode::Continue, |message| {
        send_capture_progress(&sender, message)
    });

    assert!(matches!(result, Err(error) if error == "snapshot progress receiver closed"));
    assert!(!control.operations().contains(&IoOperation::Connect));
}

#[test]
fn successful_snapshot_capture_resets_views_and_installs_snapshot() {
    let mut app = connected_app(MonitorTab::Info);
    app.snapshot_error = Some("previous capture failed".into());
    let (_sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.heap_view.backend = AllocatorBackend::Mimalloc;
    app.heap_view.native.selected_owner = Some(99);
    app.heap_view.native.depth = super::super::native_ui::Depth::Memory;
    app.heap_view.mimalloc.depth = super::super::mimalloc_ui::Depth::Detail;
    app.allocation_view.selected = 3;
    app.thread_view.focus = ThreadFocus::Objects;
    app.runtime_view.focus = RuntimeWorkersFocus::Blocking;
    app.runtime_view.section = RuntimeSectionFocus::GroupTasks;
    app.io_view.focus = IoFocus::Operations;
    app.cache_view.focus = CacheFocus::Operations;
    app.hotspot_view.selected = 3;
    app.finish_snapshot_capture(Ok(CaptureOutcome {
        snapshot: empty_capture(),
        status: "saved".into(),
    }));

    assert!(app.capture_receiver.is_none());
    assert!(app.snapshot_error.is_none());
    assert_eq!(
        (
            connected_fields(&app.screen).unwrap().3,
            app.heap_view,
            app.allocation_view,
            app.thread_view,
            app.runtime_view,
            app.io_view,
            app.cache_view,
            app.hotspot_view,
            app.status.as_str(),
        ),
        (
            true,
            HeapViewState::new(),
            AllocationViewState::new(),
            ThreadViewState::new(),
            RuntimeViewState::new(),
            IoViewState::new(),
            CacheViewState::new(),
            HotspotViewState::new(),
            "saved",
        )
    );
}

#[test]
fn live_capture_reports_when_retained_filters_cannot_be_applied() {
    use super::super::filter::{FilterSpec, RuntimeStackMode};

    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.filters.applied = FilterSpec::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap();
    let mut snapshot = empty_capture();
    snapshot.filter_index = None;

    app.finish_snapshot_capture(Ok(CaptureOutcome {
        snapshot,
        status: "saved".into(),
    }));

    assert_eq!(
        app.status,
        "This snapshot has no filter index; capture a new snapshot or reopen the native file."
    );
    assert!(app.filters.applied.is_active());
    assert!(connected_fields(&app.screen).unwrap().3);
}

#[test]
fn refreshing_without_mimalloc_discards_its_previous_drilldown() {
    let mut view = HeapViewState::new();
    view.backend = AllocatorBackend::Mimalloc;
    view.mimalloc.root = 2;
    view.mimalloc.selected_owner = Some(11);
    view.mimalloc.class = 73;
    view.mimalloc.scroll = 9;
    view.mimalloc.depth = super::super::mimalloc_ui::Depth::Detail;

    view.refresh_native(&empty_capture());

    assert_eq!(view.backend, AllocatorBackend::Snmalloc);
    assert_eq!(view.mimalloc, super::super::mimalloc_ui::Navigation::default());
}

#[test]
fn backend_keys_switch_only_when_both_allocator_sources_are_available() {
    let native = crate::mimalloc_view::fixture::source(&crate::native_view::fixture::snapshot().into());
    let mimalloc = crate::mimalloc_view::fixture::source(&crate::mimalloc_view::fixture::snapshot());
    let capture_with = |sources| {
        super::super::snapshot::prepare({
            let mut value = seismograph::snapshot::DecodedSnapshot::new();
            value.sources = sources;
            value
        })
        .unwrap()
    };
    let capture = capture_with(vec![native.clone(), mimalloc.clone()]);
    let mut view = HeapViewState::new();

    assert!(!handle_heap_key(KeyCode::Null, &mut view, Some(&capture), 100));
    assert_eq!(view.backend, AllocatorBackend::Snmalloc);
    assert!(handle_heap_key(KeyCode::Char('b'), &mut view, Some(&capture), 100));
    assert_eq!(view.backend, AllocatorBackend::Mimalloc);
    assert!(handle_heap_key(KeyCode::Down, &mut view, Some(&capture), 100));
    assert_eq!(view.mimalloc.root, 1);
    let owner = view.mimalloc.selected_owner.unwrap();
    assert!(handle_heap_key(KeyCode::Enter, &mut view, Some(&capture), 100));
    let mut next = crate::mimalloc_view::fixture::snapshot();
    let seismograph_rallocator::snapshot::BackendState::Mimalloc(state) = &mut next.backend else {
        unreachable!();
    };
    state.owners.retain(|candidate| candidate.id != owner);
    let changed = capture_with(vec![native.clone(), crate::mimalloc_view::fixture::source(&next)]);
    view.refresh_native(&changed);
    assert_eq!(view.backend, AllocatorBackend::Mimalloc);
    assert_eq!(view.mimalloc, super::super::mimalloc_ui::Navigation::default());

    assert!(handle_heap_key(KeyCode::Char('b'), &mut view, Some(&capture), 100));
    assert_eq!(view.backend, AllocatorBackend::Snmalloc);

    let capture = capture_with(vec![mimalloc]);
    assert!(!handle_heap_key(KeyCode::Null, &mut view, Some(&capture), 100));
    assert_eq!(view.backend, AllocatorBackend::Mimalloc);
    assert!(!handle_heap_key(KeyCode::Char('b'), &mut view, Some(&capture), 100));
    assert_eq!(view.backend, AllocatorBackend::Mimalloc);

    let capture = capture_with(vec![native]);
    assert!(!handle_heap_key(KeyCode::Char('b'), &mut view, Some(&capture), 100));
    assert_eq!(view.backend, AllocatorBackend::Snmalloc);
}

#[test]
fn snapshot_capture_messages_cover_progress_completion_and_closed_worker() {
    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    let (sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    sender.send(CaptureMessage::Progress(CaptureStep::Decode)).unwrap();
    sender.send(CaptureMessage::Complete(Err("decode failed".into()))).unwrap();
    app.poll_snapshot_capture();
    assert_eq!((app.capture_step, app.snapshot_error.as_deref()), (None, Some("decode failed")));

    let (sender, receiver) = unbounded::<CaptureMessage>();
    drop(sender);
    app.capture_receiver = Some(receiver);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.poll_snapshot_capture();
    assert_eq!(app.snapshot_error.as_deref(), Some("Snapshot capture worker stopped unexpectedly"));
}

#[test]
fn worker_receivers_distinguish_empty_closed_and_available_channels() {
    let (capture_sender, capture_receiver) = unbounded();
    assert!(matches!(receive_capture_message(Some(&capture_receiver)), Ok(None)));
    capture_sender.send(CaptureMessage::Progress(CaptureStep::Save)).unwrap();
    assert!(matches!(
        receive_capture_message(Some(&capture_receiver)),
        Ok(Some(CaptureMessage::Progress(CaptureStep::Save)))
    ));
    drop(capture_sender);
    assert!(matches!(
        receive_capture_message(Some(&capture_receiver)),
        Err(error) if error == "Snapshot capture worker stopped unexpectedly"
    ));
    assert!(matches!(receive_capture_message(None), Ok(None)));

    let (worker_sender, worker_receiver) = unbounded();
    assert!(receive_worker_result::<u64>(Some(&worker_receiver), "test").is_none());
    worker_sender.send(Ok(42)).unwrap();
    assert_eq!(receive_worker_result(Some(&worker_receiver), "test"), Some(Ok(42)));
    drop(worker_sender);
    assert_eq!(
        receive_worker_result::<u64>(Some(&worker_receiver), "test"),
        Some(Err("test worker stopped unexpectedly".into()))
    );
    assert_eq!(receive_worker_result::<u64>(None, "test"), None);
}

#[test]
fn discovery_messages_preserve_selection_and_handle_errors() {
    let mut app = App::new();
    app.instances = vec![Instance {
        descriptor: descriptor(2),
        recording: RecordingConfiguration::default(),
        server_version: None,
    }];
    let (sender, receiver) = unbounded();
    sender
        .send(Ok(vec![
            Instance {
                descriptor: descriptor(1),
                recording: RecordingConfiguration::default(),
                server_version: None,
            },
            Instance {
                descriptor: descriptor(2),
                recording: RecordingConfiguration::default(),
                server_version: None,
            },
        ]
        .into()))
        .unwrap();
    app.discovery_receiver = Some(receiver);
    assert!(app.poll_discovery());
    assert_eq!((app.selected, app.status.as_str()), (1, "2 application(s) available"));
    assert!(sender.send(Ok(Discovery::default())).is_err());

    let (sender, receiver) = unbounded();
    sender.send(Ok(Discovery::default())).unwrap();
    app.discovery_receiver = Some(receiver);
    assert!(app.poll_discovery());
    assert_eq!(app.selected, 0);
    assert_eq!(app.status, "No reachable Seismograph monitors found");

    let (sender, receiver) = unbounded();
    sender.send(Err("discovery failed".into())).unwrap();
    app.discovery_receiver = Some(receiver);
    assert!(app.poll_discovery());
    assert_eq!(app.status, "discovery failed");

    let (sender, receiver) = unbounded::<Result<Discovery, String>>();
    drop(sender);
    app.discovery_receiver = Some(receiver);
    assert!(app.poll_discovery());
    assert_eq!(app.status, "Monitor discovery worker stopped unexpectedly");
}

#[test]
fn discovery_results_are_ignored_after_connecting() {
    let mut app = connected_app(MonitorTab::Info);
    let (sender, receiver) = unbounded();
    sender.send(Ok(Discovery::default())).unwrap();
    app.discovery_receiver = Some(receiver);
    assert!(!app.poll_discovery());

    assert!(matches!(app.screen, Screen::Connected { .. }));
}

#[test]
fn discovery_warnings_do_not_hide_reachable_monitors() {
    let mut app = App::new();
    let (sender, receiver) = unbounded();
    sender
        .send(Ok(Discovery {
            instances: vec![Instance {
                descriptor: descriptor(1),
                recording: RecordingConfiguration::default(),
                server_version: None,
            }],
            warnings: vec!["invalid descriptor".into()],
        }))
        .unwrap();
    app.discovery_receiver = Some(receiver);
    app.poll_discovery();
    assert_eq!(app.instances.len(), 1);
    assert_eq!(app.status, "1 application(s) available; 1 discovery warning(s): invalid descriptor");
}

#[test]
fn detailed_statistics_refresh_without_capture_and_info_navigation_keeps_thread_identity() {
    use seismograph_protocol::message::{EventClassCounts, RecorderActivity, ThreadRecorderStatistics};
    let mut app = connected_app(MonitorTab::Info);
    if let Screen::Connected { snapshot, .. } = &mut app.screen {
        *snapshot = None;
    }
    let activity = |session_id, ids: &[u64]| RecorderActivity {
        session_id,
        statistics: recorder_statistics_with_total(100),
        class_events: EventClassCounts {
            general_events: 100,
            ..EventClassCounts::default()
        },
        threads: ids
            .iter()
            .map(|&thread_id| ThreadRecorderStatistics {
                thread_id,
                name: format!("worker-{thread_id}"),
                total_events: 100,
                retained_events: 64,
                lost_events: 36,
                event_capacity: 64,
                ..ThreadRecorderStatistics::default()
            })
            .collect(),
    };
    let (sender, receiver) = unbounded();
    sender.send(Ok(activity(1, &[2, 4, 8]))).unwrap();
    app.statistics_receiver = Some(receiver);
    app.poll_recorder_statistics();
    assert!(matches!(app.screen, Screen::Connected { snapshot: None, .. }));
    assert_eq!(app.live_activity.availability, super::super::live_activity::Availability::Supported);
    app.handle_key(KeyCode::Down);
    assert_eq!(app.info_thread_selected, 1);
    app.record_recorder_update(activity(1, &[1, 2, 4, 8]));
    assert_eq!(app.live_activity.threads[app.info_thread_selected].statistics.thread_id, 4);
    app.handle_key(KeyCode::End);
    assert_eq!(app.info_thread_selected, 3);
    app.handle_key(KeyCode::Home);
    app.handle_key(KeyCode::PageDown);
    assert_eq!(app.info_thread_selected, 3);
    app.handle_key(KeyCode::PageUp);
    assert_eq!(app.info_thread_selected, 0);
    app.handle_key(KeyCode::End);
    app.record_recorder_update(activity(1, &[1, 2]));
    assert_eq!(app.info_thread_selected, 1);
    app.handle_key(KeyCode::Tab);
    assert!(matches!(
        app.screen,
        Screen::Connected {
            tab: MonitorTab::Hotspots,
            ..
        }
    ));
    app.record_recorder_update(activity(2, &[4]));
    assert!(app.live_activity.samples.is_empty() && app.activity_samples.is_empty());
}

#[test]
fn info_navigation_moves_a_row_or_page_and_clamps_to_available_threads() {
    let mut selected = 12;
    for (key, expected) in [
        (KeyCode::Up, 11),
        (KeyCode::PageUp, 3),
        (KeyCode::PageDown, 11),
        (KeyCode::PageDown, 19),
        (KeyCode::PageDown, 19),
        (KeyCode::Home, 0),
        (KeyCode::Up, 0),
    ] {
        assert!(handle_info_key(key, &mut selected, 20));
        assert_eq!(selected, expected);
    }
}

#[test]
fn statistics_messages_record_activity_and_handle_errors() {
    let mut app = connected_app(MonitorTab::Info);
    let (sender, receiver) = unbounded();
    sender.send(Ok(recorder_update_with_total(10))).unwrap();
    app.statistics_receiver = Some(receiver);
    app.poll_recorder_statistics();
    assert_eq!(app.recorder_statistics.as_ref().map(|value| value.total_events), Some(10));

    let (sender, receiver) = unbounded();
    sender.send(Err("statistics failed".into())).unwrap();
    app.statistics_receiver = Some(receiver);
    app.poll_recorder_statistics();
    assert_eq!(app.status, "statistics failed");
    assert!(app.live_activity.stale);

    let (sender, receiver) = unbounded::<Result<RecorderUpdate, String>>();
    drop(sender);
    app.statistics_receiver = Some(receiver);
    app.poll_recorder_statistics();
    assert_eq!(app.status, "Recorder statistics worker stopped unexpectedly");
}

#[test]
fn queued_statistics_are_discarded_during_capture() {
    let mut app = connected_app(MonitorTab::Info);
    app.recorder_statistics = Some(recorder_statistics_with_total(1));
    app.recording_unknown = true;
    let original_recording = connected_fields(&app.screen).unwrap().1;
    let (_capture_sender, capture_receiver) = unbounded::<CaptureMessage>();
    app.capture_receiver = Some(capture_receiver);
    let (sender, receiver) = unbounded();
    let mut stale = recorder_statistics_with_total(10);
    stale.recording.io.enabled = !original_recording.io.enabled;
    sender
        .send(Ok(RecorderUpdate {
            statistics: stale,
            ..RecorderUpdate::default()
        }))
        .unwrap();
    app.statistics_receiver = Some(receiver);

    app.poll_recorder_statistics();

    assert_eq!(
        (
            app.statistics_receiver.is_none(),
            app.recorder_statistics.map(|statistics| statistics.total_events),
            app.recording_unknown,
            connected_fields(&app.screen).unwrap().1,
            app.activity_samples.len(),
        ),
        (true, Some(1), true, original_recording, 0)
    );
}

#[test]
fn recording_configuration_messages_update_the_connected_instance() {
    let mut app = connected_app(MonitorTab::Info);
    app.poll_recording_configuration();
    app.recorder_statistics = Some(recorder_statistics_with_total(1));
    let mut configuration = RecordingConfiguration::default();
    configuration.io.enabled = true;
    configuration.event_capacity_per_thread = 128;
    let (sender, receiver) = unbounded();
    sender
        .send(Ok(RecordingUpdate {
            descriptor: descriptor(1),
            configuration,
        }))
        .unwrap();
    app.recording_receiver = Some(receiver);

    app.poll_recording_configuration();

    assert_eq!(
        (
            connected_fields(&app.screen).map(|(_, recording, _, _)| recording),
            app.recorder_statistics.map(|statistics| statistics.recording),
            app.recorder_statistics.map(|statistics| statistics.event_capacity_per_thread),
            app.status.as_str(),
        ),
        (
            Some(configuration),
            Some(configuration),
            Some(128),
            "Recording configuration applied"
        )
    );

    let (sender, receiver) = unbounded();
    sender
        .send(Ok(RecordingUpdate {
            descriptor: descriptor(2),
            configuration: RecordingConfiguration::default(),
        }))
        .unwrap();
    app.recording_receiver = Some(receiver);
    app.poll_recording_configuration();
    assert!(connected_fields(&app.screen).unwrap().1.io.enabled);

    let (sender, receiver) = unbounded();
    sender.send(Err("configuration failed".into())).unwrap();
    app.recording_receiver = Some(receiver);
    app.poll_recording_configuration();
    assert_eq!(app.status, "configuration failed");

    let (sender, receiver) = unbounded();
    drop(sender);
    app.recording_receiver = Some(receiver);
    assert!(app.poll_recording_configuration());
    assert_eq!(app.status, "Recording configuration worker stopped unexpectedly");
}

#[test]
fn recording_configuration_apply_starts_a_worker() {
    let mut app = connected_app(MonitorTab::Info);
    let mut configuration = RecordingConfiguration::default();
    configuration.io.enabled = true;
    app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));

    app.apply_recording_configuration_with(configuration, |_descriptor, configuration| Ok(configuration));
    let result = app.recording_receiver.take().unwrap().recv_timeout(Duration::from_secs(1)).unwrap();

    assert_eq!(
        (app.recording_configuration_popup, result.is_ok(), app.status.as_str(),),
        (None, true, "Applying recording configuration...")
    );
}

#[test]
fn recording_configuration_apply_is_ignored_while_another_operation_is_active() {
    let mut app = connected_app(MonitorTab::Info);
    let (_sender, receiver) = unbounded::<CaptureMessage>();
    app.capture_receiver = Some(receiver);

    app.apply_recording_configuration_with(RecordingConfiguration::default(), |_, _| panic!("overlapping recording write"));

    assert!(app.recording_receiver.is_none());

    app.capture_receiver = None;
    let (sender, receiver) = unbounded();
    app.recording_receiver = Some(receiver);
    app.apply_recording_configuration_with(RecordingConfiguration::default(), |_, _| panic!("duplicate recording write"));
    sender.send(Err("original recording update".into())).unwrap();
    assert!(app.poll_recording_configuration());
    assert_eq!(app.status, "original recording update");

    app.recording_receiver = None;
    app.recording_unknown = true;
    app.apply_recording_configuration_with(RecordingConfiguration::default(), |_, _| panic!("recording policy is unknown"));
    assert!(app.recording_receiver.is_none());
}

#[test]
fn live_recording_refresh_preserves_popup_edits() {
    let mut app = connected_app(MonitorTab::Info);
    let mut draft = RecordingConfigurationPopup::new(RecordingConfiguration::default());
    RecordingConfigurationField::AllocationRecording.adjust(&mut draft, 1);
    app.recording_configuration_popup = Some(draft);
    let mut statistics = recorder_statistics_with_total(10);
    statistics.recording.cache.enabled = true;
    statistics.recording.io.capture_backtraces = true;
    let (sender, receiver) = unbounded();
    sender
        .send(Ok(RecorderUpdate {
            statistics,
            ..RecorderUpdate::default()
        }))
        .unwrap();
    app.statistics_receiver = Some(receiver);

    app.poll_recorder_statistics();

    assert_eq!(
        (
            connected_fields(&app.screen).unwrap().1,
            app.recorder_statistics,
            app.recording_configuration_popup,
        ),
        (statistics.recording, Some(statistics), Some(draft))
    );
}

#[test]
fn recording_write_invalidates_older_reads_and_pauses_refresh() {
    let mut app = connected_app(MonitorTab::Info);
    let (statistics_sender, statistics) = unbounded();
    let (discovery_sender, discovery) = unbounded();
    app.statistics_receiver = Some(statistics);
    app.discovery_receiver = Some(discovery);
    app.connection_generation = 2;
    let (sender, receiver) = unbounded();
    app.finish_start_recording_configuration(receiver, Ok(()));

    assert!(!app.refresh_with(|| panic!("connected discovery"), |_| panic!("read during write")));
    assert!(statistics_sender.send(Ok(recorder_update_with_total(10))).is_err());
    assert!(discovery_sender.send(Ok(Discovery::default())).is_err());
    sender.send(Err("current recording update".into())).unwrap();
    assert!(app.poll_recording_configuration());
    assert_eq!(app.status, "current recording update");
}

#[test]
fn reconnect_discards_previous_statistics_and_write_completion() {
    let mut app = connected_app(MonitorTab::Info);
    app.instances.push(Instance {
        descriptor: descriptor(1),
        recording: RecordingConfiguration::default(),
        server_version: None,
    });
    let (statistics_sender, statistics_receiver) = unbounded();
    statistics_sender.send(Ok(recorder_update_with_total(10))).unwrap();
    app.statistics_receiver = Some(statistics_receiver);
    let (sender, receiver) = unbounded();
    let mut configuration = RecordingConfiguration::default();
    configuration.io.enabled = true;
    sender
        .send(Ok(RecordingUpdate {
            descriptor: descriptor(1),
            configuration,
        }))
        .unwrap();
    app.finish_start_recording_configuration(receiver, Ok(()));
    // Keep Escape's automatic discovery deterministic and local.
    let (_discovery_sender, discovery_receiver) = unbounded();
    app.discovery_receiver = Some(discovery_receiver);

    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Enter);
    app.poll_recorder_statistics();
    app.poll_recording_configuration();

    assert_eq!(
        (
            connected_fields(&app.screen).unwrap().1,
            app.recorder_statistics,
            app.status.as_str()
        ),
        (RecordingConfiguration::default(), None, "")
    );
}

#[test]
fn failed_recording_write_schedules_authoritative_refresh() {
    let mut app = connected_app(MonitorTab::Info);
    app.next_refresh = Instant::now() + Duration::from_mins(1);
    let (sender, receiver) = unbounded();
    sender.send(Err("recording update failed".into())).unwrap();
    app.finish_start_recording_configuration(receiver, Ok(()));

    app.poll_recording_configuration();

    assert_eq!(
        (
            app.next_refresh <= Instant::now(),
            app.recording_receiver.is_none(),
            app.status.as_str()
        ),
        (true, true, "recording update failed")
    );
}

#[test]
fn escape_returns_from_heap_details_before_disconnecting() {
    let (io, _) = MonitorIo::new_mocked();
    let mut app = connected_app(MonitorTab::Heaps);
    app.io = io;
    app.server_version = Some("previous server".into());
    let (send, receiver) = unbounded();
    app.statistics_receiver = Some(receiver);
    let (_discovery_send, discovery_receiver) = unbounded();
    app.discovery_receiver = Some(discovery_receiver);

    assert!(!app.handle_key(KeyCode::Enter));
    assert!(!app.handle_key(KeyCode::Esc));
    assert!(matches!(
        app.screen,
        Screen::Connected {
            tab: MonitorTab::Heaps,
            ..
        }
    ));
    assert!(app.statistics_receiver.is_some());

    assert!(!app.handle_key(KeyCode::Esc));
    assert!(matches!(app.screen, Screen::Browse));
    assert!(app.server_version.is_none());
    assert!(send.send(Ok(recorder_update_with_total(1))).is_err());
}

#[test]
fn capture_and_clear_keys_do_not_replace_an_in_flight_capture() {
    let (io, _) = MonitorIo::new_mocked();
    let mut app = connected_app(MonitorTab::Info);
    app.io = io;
    let (send, receive) = unbounded();
    app.capture_receiver = Some(receive);

    for key in ['s', 'C'] {
        assert!(!app.handle_key(KeyCode::Char(key)));
        send.send(CaptureMessage::Progress(CaptureStep::Decode)).unwrap();
        assert!(matches!(
            app.capture_receiver.as_ref().unwrap().try_recv(),
            Ok(CaptureMessage::Progress(CaptureStep::Decode))
        ));
    }
}

#[test]
fn changing_instances_discards_queued_statistics() {
    let mut app = connected_app(MonitorTab::Info);
    app.instances.push(Instance {
        descriptor: descriptor(2),
        recording: RecordingConfiguration::default(),
        server_version: None,
    });
    let (sender, receiver) = unbounded();
    sender.send(Ok(recorder_update_with_total(10))).unwrap();
    app.statistics_receiver = Some(receiver);
    let (_discovery_sender, discovery_receiver) = unbounded();
    app.discovery_receiver = Some(discovery_receiver);

    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Enter);
    app.poll_recorder_statistics();

    assert_eq!(
        (connected_fields(&app.screen).unwrap().0, app.recorder_statistics),
        (descriptor(2).instance_id, None)
    );
}

#[test]
fn connecting_starts_a_fresh_activity_view_and_refreshes_immediately() {
    let (io, control) = MonitorIo::new_mocked();
    let mut app = App::with_io(io);
    app.instances.push(Instance {
        descriptor: descriptor(2),
        recording: RecordingConfiguration::default(),
        server_version: Some("new server".into()),
    });
    app.record_recorder_update(recorder_update_with_total(10));
    control.advance_time(Duration::from_secs(1));
    app.record_recorder_update(recorder_update_with_total(20));
    assert_eq!(app.activity_samples.back().unwrap().events_per_second, 10);
    app.info_thread_selected = 3;
    app.recording_unknown = true;
    app.snapshot_error = Some("previous connection capture failed".into());
    let (statistics_sender, statistics_receiver) = unbounded();
    app.statistics_receiver = Some(statistics_receiver);
    let (discovery_sender, discovery_receiver) = unbounded();
    app.discovery_receiver = Some(discovery_receiver);
    assert!(!app.refresh_with(|| panic!("discovery was already running"), |_| panic!("not connected")));
    discovery_sender.send(Ok(Discovery::default())).unwrap();

    app.handle_key(KeyCode::Enter);

    assert_eq!(connected_fields(&app.screen).unwrap().0, descriptor(2).instance_id);
    assert_eq!(app.server_version.as_deref(), Some("new server"));
    assert!(discovery_sender.send(Ok(Discovery::default())).is_err());
    assert!(statistics_sender.send(Ok(recorder_update_with_total(1))).is_err());
    assert_eq!(app.next_refresh(), app.io.instant());
    assert!(app.recorder_statistics.is_none());
    assert!(app.activity_samples.is_empty());
    assert!(app.live_activity.samples.is_empty());
    assert!(app.activity_observed_at.is_none());
    assert_eq!(app.info_thread_selected, 0);
    assert!(!app.recording_unknown);
    assert!(app.snapshot_error.is_none());

    app.record_recorder_update(recorder_update_with_total(1));
    assert!(app.activity_samples.is_empty());
}

#[test]
fn recording_worker_uses_readback_instead_of_requested_configuration() {
    let mut app = connected_app(MonitorTab::Info);
    let authoritative = RecordingConfiguration {
        event_capacity_per_thread: 128,
        ..RecordingConfiguration::default()
    };
    app.apply_recording_configuration_with(RecordingConfiguration::default(), move |_, _| Ok(authoritative));
    let receiver = app.recording_receiver.take().unwrap();
    let result = receiver.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(result.unwrap().configuration, authoritative);
}

#[test]
fn every_on_preset_records_all_events_with_backtraces_and_reads_back_as_on() {
    let actual = [
        (RecordingConfigurationField::AllocationRecording, RecorderKind::Allocations),
        (RecordingConfigurationField::GeneralRecording, RecorderKind::General),
        (RecordingConfigurationField::ArcDereferenceRecording, RecorderKind::ArcDereferences),
        (RecordingConfigurationField::RuntimeTaskRecording, RecorderKind::RuntimeTasks),
        (RecordingConfigurationField::IoRecording, RecorderKind::Io),
        (RecordingConfigurationField::CacheRecording, RecorderKind::Cache),
    ]
    .map(|(field, recorder)| {
        let mut popup = RecordingConfigurationPopup::new(RecordingConfiguration::default());
        field.adjust(&mut popup, 1);
        let configuration = popup.configuration();
        let readback = RecordingConfigurationPopup::new(configuration);
        (
            recorder_policy(configuration, recorder),
            field.value(readback),
            readback.configuration() == configuration,
        )
    });
    assert_eq!(
        actual,
        std::array::from_fn(|_| (
            seismograph_protocol::message::RecordingPolicy {
                enabled: true,
                capture_backtraces: true,
                sampling_one_in: 1,
            },
            "on".to_owned(),
            true,
        ))
    );
}

#[test]
fn sampled_or_stackless_recording_is_custom() {
    let policies = [
        seismograph_protocol::message::RecordingPolicy {
            enabled: true,
            capture_backtraces: false,
            sampling_one_in: 1,
        },
        seismograph_protocol::message::RecordingPolicy {
            enabled: true,
            capture_backtraces: true,
            sampling_one_in: 8,
        },
    ];
    assert_eq!(policies.map(recording_policy_label), ["custom", "custom"]);
}

#[test]
fn recording_configuration_worker_start_failure_is_reported() {
    let mut app = connected_app(MonitorTab::Info);
    let (_sender, receiver) = unbounded();

    app.finish_start_recording_configuration(receiver, Err(std::io::Error::other("worker unavailable")));

    assert_eq!(app.status, "failed to start recording configuration worker: worker unavailable");
    assert!(app.recording_receiver.is_none());
}

#[test]
fn snapshot_capture_does_not_block_tab_navigation() {
    let mut app = App::new();
    let (_sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    app.screen = Screen::Connected {
        descriptor: MonitorDescriptor {
            name: "test".into(),
            instance: None,
            process_id: 1,
            instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),

            owner: seismograph_protocol::monitor::MonitorOwner::current().unwrap(),

            endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
                &std::env::temp_dir(),
                &seismograph_protocol::monitor::MonitorOwner::current().unwrap(),
                1,
                seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),
            ),
        },
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Heaps,
        snapshot: None,
    };

    app.handle_key(KeyCode::Right);

    assert_eq!(connected_fields(&app.screen).unwrap().2, MonitorTab::Allocations);
}

#[test]
fn primitive_keys_cover_navigation_sorting_filtering_and_scroll() {
    let mut view = PrimitiveViewState::new();
    view.primitive_selected = 2;
    view.operation_selected = 2;
    view.hotspot_selected = 2;
    view.stack_scroll = 2;
    for key in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Char('['),
        KeyCode::Char(']'),
        KeyCode::Char('r'),
        KeyCode::Backspace,
    ] {
        assert!(handle_primitive_key(key, &mut view, None));
    }
    assert_eq!(view.focus, PrimitiveFocus::Operations);
    assert!(handle_primitive_key(KeyCode::Backspace, &mut view, None));
    assert!(!handle_primitive_key(KeyCode::Backspace, &mut view, None));
    assert!(!handle_primitive_key(KeyCode::Char('x'), &mut view, None));
    assert!(!view.hotspot_descending);
}

#[test]
fn filtering_a_primitive_stack_returns_to_the_first_frame() {
    let mut view = PrimitiveViewState::new();
    view.focus = PrimitiveFocus::Hotspots;
    view.stack_scroll = 8;

    assert!(handle_primitive_key(KeyCode::Char('f'), &mut view, None));

    assert_eq!((view.stack_filter, view.stack_scroll), (AllocationStackFilter::All, 0));
}

#[test]
fn runtime_and_runtime_task_tabs_preserve_runtime_selection() {
    let mut app = App::offline("capture.seismograph".into());
    if let Screen::Offline { tab, .. } = &mut app.screen {
        *tab = MonitorTab::Runtime;
    }
    app.runtime_view.focus = RuntimeWorkersFocus::Blocking;
    app.runtime_view.runtime_selected = 2;
    app.handle_key(KeyCode::Tab);
    assert!(matches!(
        app.screen,
        Screen::Offline {
            tab: MonitorTab::RuntimeTask,
            ..
        }
    ));
    app.handle_key(KeyCode::BackTab);
    assert!(matches!(
        app.screen,
        Screen::Offline {
            tab: MonitorTab::Runtime,
            ..
        }
    ));
    assert_eq!(
        (app.runtime_view.focus, app.runtime_view.runtime_selected),
        (RuntimeWorkersFocus::Blocking, 2)
    );
}

#[test]
fn stale_and_failed_background_messages_are_discarded_or_reported() {
    let mut app = connected_app(MonitorTab::Info);
    let (sender, receiver) = unbounded();
    sender.send(Ok(recorder_update_with_total(1))).unwrap();
    app.statistics_receiver = Some(receiver);
    app.screen = Screen::Browse;
    app.poll_recorder_statistics();
    assert!(app.recorder_statistics.is_none());

    app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.capture_generation = app.connection_generation;
    app.clear_in_progress = true;
    let (sender, receiver) = unbounded::<CaptureMessage>();
    drop(sender);
    app.capture_receiver = Some(receiver);
    app.poll_snapshot_capture();
    assert!(app.status.contains("Clear failed"));

    app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.capture_generation = app.connection_generation.wrapping_add(1);
    app.finish_snapshot_capture(Ok(CaptureOutcome {
        snapshot: empty_capture(),
        status: "stale".into(),
    }));
    assert_ne!(app.status, "stale");
}

#[test]
fn clear_key_starts_the_connected_clear_worker() {
    use seismograph_protocol::io::IoOperation;

    let (io, control) = MonitorIo::new_mocked();
    let mut app = connected_app(MonitorTab::Info);
    app.io = io;
    app.connection_generation = 2;
    let (statistics_sender, statistics_receiver) = unbounded();
    app.statistics_receiver = Some(statistics_receiver);
    control.fail_next(IoOperation::Connect, std::io::ErrorKind::PermissionDenied.into());
    control.fail_next(IoOperation::Connect, std::io::ErrorKind::PermissionDenied.into());

    app.handle_key(KeyCode::Char('C'));

    assert!(app.clear_in_progress);
    assert!(app.capture_is_current());
    assert_eq!(app.status, "Clearing server buffers (no snapshot)...");
    assert!(statistics_sender.send(Ok(recorder_update_with_total(1))).is_err());
    let receiver = app.capture_receiver.as_ref().unwrap();
    let receive = || receiver.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(receive(), CaptureMessage::Recording(Err(_))));
    assert!(matches!(receive(), CaptureMessage::Cleared(Err(_))));
}

#[test]
fn io_and_cache_keys_move_between_summary_and_operation_views() {
    let mut io = IoViewState::new();
    let mut cache = CacheViewState::new();
    io.resource_selected = 2;
    cache.tier_selected = 2;
    assert!(handle_io_key(KeyCode::Up, &mut io, None));
    assert!(handle_cache_key(KeyCode::Up, &mut cache, None));
    assert_eq!((io.resource_selected, cache.tier_selected), (1, 1));
    io = IoViewState::new();
    cache = CacheViewState::new();
    for key in [KeyCode::Down, KeyCode::Enter, KeyCode::Down, KeyCode::Up, KeyCode::Backspace] {
        assert!(handle_io_key(key, &mut io, None));
        assert!(handle_cache_key(key, &mut cache, None));
    }
    assert_eq!((io, cache), (IoViewState::new(), CacheViewState::new()));
    assert!(!handle_io_key(KeyCode::Backspace, &mut io, None));
    assert!(!handle_cache_key(KeyCode::Backspace, &mut cache, None));
}

fn recorder_update_with_total(total_events: u64) -> RecorderUpdate {
    RecorderUpdate {
        statistics: recorder_statistics_with_total(total_events),
        class_events: seismograph_protocol::message::EventClassCounts {
            general_events: total_events,
            ..Default::default()
        },
        ..RecorderUpdate::default()
    }
}

fn recorder_statistics_with_total(total_events: u64) -> RecorderStatistics {
    RecorderStatistics {
        thread_count: 1,
        total_events,
        retained_events: total_events,
        lost_events: 0,
        event_capacity_per_thread: 65_536,
        allocated_bytes: 18 * 1024 * 1024,
        recording: RecordingConfiguration::default(),
    }
}

#[test]
fn thread_keys_cover_navigation_filtering_and_scroll() {
    let mut view = ThreadViewState::new();
    view.thread_selected = 2;
    view.operation_selected = 2;
    view.participant_selected = 2;
    view.object_selected = 2;
    view.stack_scroll = 2;
    for key in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Char('f'),
        KeyCode::Backspace,
    ] {
        assert!(handle_thread_key(key, &mut view, None));
    }
    assert_eq!(view.focus, ThreadFocus::Participants);
    assert!(handle_thread_key(KeyCode::Backspace, &mut view, None));
    assert!(handle_thread_key(KeyCode::Backspace, &mut view, None));
    assert!(!handle_thread_key(KeyCode::Backspace, &mut view, None));
    assert!(!handle_thread_key(KeyCode::Char('x'), &mut view, None));
}

#[test]
fn progress_reporting_succeeds_and_reports_closed_receiver() {
    let (sender, receiver) = unbounded();
    send_capture_progress(&sender, CaptureMessage::Progress(CaptureStep::Save)).unwrap();
    assert!(matches!(receiver.try_recv().unwrap(), CaptureMessage::Progress(CaptureStep::Save)));
    drop(receiver);
    assert_eq!(
        send_capture_progress(&sender, CaptureMessage::Progress(CaptureStep::Save)),
        Err("snapshot progress receiver closed".into())
    );
}

#[test]
fn snapshot_sources_are_selected_by_exact_identifier() {
    for (id, expected) in [
        (seismograph_rallocator::source::ID, Some("invalid allocator source payload")),
        (
            seismograph_rallocator::source::MIMALLOC_ID,
            Some("invalid allocator source payload"),
        ),
        (seismograph_runtime::snapshot::source::ID, Some("invalid runtime source payload")),
        (seismograph::snapshot::SourceId::new(999), None),
    ] {
        let decoded = {
            let mut value = seismograph::snapshot::DecodedSnapshot::new();
            value.sources = vec![seismograph::snapshot::SourceSnapshot::new(
                id,
                "not-used-for-identification",
                if id == seismograph_runtime::snapshot::source::ID {
                    seismograph_runtime::snapshot::source::SCHEMA_VERSION
                } else {
                    seismograph_rallocator::snapshot::SCHEMA_VERSION
                },
            )];
            value
        };
        let result = super::super::snapshot::prepare(decoded);
        assert_eq!(
            result.err().map(|error| error.split(':').next().unwrap().to_owned()),
            expected.map(str::to_owned),
        );
    }
}

#[test]
fn offline_status_replaces_loading_with_the_snapshot_warning() {
    let mut app = App::offline(PathBuf::from("capture.seismograph"));

    assert_eq!(app.status, "Loading snapshot…");

    let mut loaded = empty_capture();
    loaded.heap_error = Some("Allocator data is unavailable.".into());
    app.finish_offline_load(loaded);
    assert_eq!(app.status, "Allocator data is unavailable.");
}

#[test]
fn offline_navigation_never_starts_remote_actions() {
    let mut app = App::offline(PathBuf::from("capture.seismograph"));
    app.finish_offline_load(empty_capture());
    for tab in ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'] {
        app.handle_key(KeyCode::Char(tab));
        for key in ['s', 'r', 'c', 'd', 'C'] {
            assert!(!app.handle_key(KeyCode::Char(key)));
        }
        assert!(!app.refresh_with(|| panic!("offline discovery"), |_| panic!("offline statistics")));
        app.apply_recording_configuration_with(RecordingConfiguration::default(), |_, _| panic!("offline recording"));
    }
    assert!(matches!(
        app.screen,
        Screen::Offline {
            tab: MonitorTab::Hotspots,
            ..
        }
    ));
    assert_eq!(
        (
            app.capture_receiver.is_none(),
            app.discovery_receiver.is_none(),
            app.statistics_receiver.is_none(),
            app.recording_receiver.is_none(),
            app.recording_configuration_popup.is_none(),
            app.capture_mode,
        ),
        (true, true, true, true, true, CaptureMode::Continue),
    );
    assert!(app.handle_key(KeyCode::Esc));
    assert!(app.handle_key(KeyCode::Char('q')));
}

#[test]
fn offline_navigation_sorting_and_stack_filters_match_monitor() {
    for tab in [
        MonitorTab::Info,
        MonitorTab::Heaps,
        MonitorTab::Allocations,
        MonitorTab::Primitives,
        MonitorTab::Threads,
        MonitorTab::Runtime,
        MonitorTab::RuntimeTask,
        MonitorTab::Io,
        MonitorTab::Cache,
        MonitorTab::Hotspots,
    ] {
        let mut live = connected_app(tab);
        let mut offline = App::offline(PathBuf::from("capture.seismograph"));
        offline.screen = Screen::Offline {
            path: PathBuf::from("capture.seismograph"),
            tab,
            snapshot: Some(empty_capture()),
        };
        for key in [
            KeyCode::Char(']'),
            KeyCode::Char('r'),
            KeyCode::Char('f'),
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::PageDown,
            KeyCode::Backspace,
            KeyCode::Tab,
            KeyCode::BackTab,
        ] {
            assert_eq!(live.handle_key(key), offline.handle_key(key));
            let state = |app: &App| {
                (
                    app.heap_view,
                    app.allocation_view,
                    app.primitive_view,
                    app.thread_view,
                    app.runtime_view,
                    app.io_view,
                    app.cache_view,
                )
            };
            assert_eq!(state(&live), state(&offline), "{tab:?} {key:?}");
        }
    }
}

#[test]
fn keyboard_sorting_routes_to_each_focused_typed_grid() {
    let mut primitive = PrimitiveViewState::new();
    assert!(handle_primitive_key(KeyCode::Char(']'), &mut primitive, None));
    assert_eq!(primitive.type_sort, PrimitiveTypeSort::Type);
    primitive.focus = PrimitiveFocus::Operations;
    assert!(handle_primitive_key(KeyCode::Char(']'), &mut primitive, None));
    assert_eq!(primitive.sort, PrimitiveSort::Objects);
    primitive.focus = PrimitiveFocus::Hotspots;
    assert!(handle_primitive_key(KeyCode::Char('r'), &mut primitive, None));
    assert!(!primitive.hotspot_descending);

    let mut threads = ThreadViewState::new();
    for focus in [
        ThreadFocus::Threads,
        ThreadFocus::Operations,
        ThreadFocus::Participants,
        ThreadFocus::Objects,
    ] {
        threads.focus = focus;
        assert!(handle_thread_key(KeyCode::Char(']'), &mut threads, None));
        assert!(handle_thread_key(KeyCode::Char('r'), &mut threads, None));
    }

    let mut runtime = RuntimeViewState::new();
    for section in [
        RuntimeSectionFocus::Workers,
        RuntimeSectionFocus::TaskTypes,
        RuntimeSectionFocus::GroupTasks,
    ] {
        runtime.section = section;
        assert!(handle_runtime_key(KeyCode::Char('}'), &mut runtime, None));
        assert!(handle_runtime_key(KeyCode::Char('r'), &mut runtime, None));
    }

    let mut io = IoViewState::new();
    assert!(handle_io_key(KeyCode::Char(']'), &mut io, None));
    assert!(handle_io_key(KeyCode::Char('r'), &mut io, None));
    io.focus = IoFocus::Operations;
    assert!(handle_io_key(KeyCode::Char(']'), &mut io, None));
    assert!(handle_io_key(KeyCode::Char('r'), &mut io, None));

    let mut cache = CacheViewState::new();
    assert!(handle_cache_key(KeyCode::Char(']'), &mut cache, None));
    assert!(handle_cache_key(KeyCode::Char('r'), &mut cache, None));
    cache.focus = CacheFocus::Operations;
    assert!(handle_cache_key(KeyCode::Char(']'), &mut cache, None));
    assert!(handle_cache_key(KeyCode::Char('r'), &mut cache, None));

    let mut hotspots = HotspotViewState::new();
    assert!(handle_hotspot_key(KeyCode::Char(']'), &mut hotspots, None));
    assert!(handle_hotspot_key(KeyCode::Char('r'), &mut hotspots, None));

    let capture = empty_capture();
    let mut events = TaskEventsViewState::new();
    assert!(!super::super::task_events_model_ui::handle_key(
        KeyCode::Char(']'),
        KeyModifiers::NONE,
        &mut events,
        &capture
    ));
    assert!(!super::super::task_events_model_ui::handle_key(
        KeyCode::Char('r'),
        KeyModifiers::NONE,
        &mut events,
        &capture
    ));
}

fn worker_detail_capture() -> Box<CapturedSnapshot> {
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};

    let event = |thread, sequence, ticks, kind, v0, v1| {
        Event::new(
            ThreadId::new(thread),
            EventSequence::new(sequence),
            kind,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).value_0(v0).value_1(v1)),
        )
        .timestamp(EventTimestamp::from_ticks(ticks))
    };
    let events = vec![
        // Worker 1: period 0 (100ns, 2 cycles, avg 30ns, new 4, woken 1), period 1 (300ns, 1 cycle, avg 100ns, new 1, woken 5), period 2 (open, 0 cycles).
        event(1, 1, 100, EventKind::WorkerStarted, 0, 0),
        event(1, 2, 110, EventKind::WorkerCycleStarted, 0, 0),
        event(1, 3, 130, EventKind::WorkerCycleFinished, 4, 0),
        event(1, 4, 140, EventKind::WorkerCycleStarted, 0, 0),
        event(1, 5, 180, EventKind::WorkerCycleFinished, 0, 1),
        event(1, 6, 200, EventKind::WorkerParked, 0, 0),
        event(1, 7, 300, EventKind::WorkerUnparked, 0, 0),
        event(1, 8, 350, EventKind::WorkerCycleStarted, 0, 0),
        event(1, 9, 450, EventKind::WorkerCycleFinished, 1, 5),
        event(1, 10, 600, EventKind::WorkerParked, 0, 0),
        event(1, 11, 700, EventKind::WorkerUnparked, 0, 0),
        // Worker 2: async worker with no busy periods (only incomplete cycle).
        event(2, 1, 100, EventKind::WorkerCycleStarted, 0, 0),
        event(2, 2, 110, EventKind::WorkerStopped, 0, 0),
    ];
    super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = u64::try_from(events.len()).unwrap();
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = events;
            value
        };
        value
    })
    .unwrap()
}

fn blocking_only_capture() -> Box<CapturedSnapshot> {
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};

    let events = vec![
        Event::new(
            ThreadId::new(1),
            EventSequence::new(1),
            EventKind::BlockingTaskStarted,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(1)),
        )
        .timestamp(EventTimestamp::from_ticks(10)),
        Event::new(
            ThreadId::new(1),
            EventSequence::new(2),
            EventKind::BlockingTaskCompleted,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(1).value_0(5)),
        )
        .timestamp(EventTimestamp::from_ticks(15)),
    ];
    super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = 2;
            value.recording = Policies::new().runtime_tasks(Policy::enabled());
            value.events = events;
            value
        };
        value
    })
    .unwrap()
}

#[test]
fn busy_period_sorting_orders_all_columns_and_places_missing_durations_last() {
    let capture = worker_detail_capture();
    let periods = capture.model().runtime().runtimes()[0].workers()[0].busy_periods();
    assert_eq!(periods.len(), 3);

    let cases = [
        (BusyPeriodSort::Order, false, [0, 1, 2]),
        (BusyPeriodSort::Order, true, [2, 1, 0]),
        (BusyPeriodSort::Duration, false, [0, 1, 2]),
        (BusyPeriodSort::Duration, true, [1, 0, 2]),
        (BusyPeriodSort::Cycles, false, [2, 1, 0]),
        (BusyPeriodSort::Cycles, true, [0, 1, 2]),
        (BusyPeriodSort::AverageCycle, false, [0, 1, 2]),
        (BusyPeriodSort::AverageCycle, true, [1, 0, 2]),
        (BusyPeriodSort::NewTasks, false, [2, 1, 0]),
        (BusyPeriodSort::NewTasks, true, [0, 1, 2]),
        (BusyPeriodSort::WokenTasks, false, [2, 0, 1]),
        (BusyPeriodSort::WokenTasks, true, [1, 0, 2]),
    ];
    for (sort, descending, expected) in cases {
        let mut view = RuntimeViewState::new();
        view.busy_period_sort = sort;
        view.busy_period_descending = descending;
        assert_eq!(sorted_busy_period_indices(periods, view), expected, "{sort:?} desc={descending}");
    }
    assert_eq!(
        compare_optional_duration(None, Some(Duration::from_nanos(1)), false),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        compare_optional_duration(Some(Duration::from_nanos(1)), None, true),
        std::cmp::Ordering::Less
    );
    assert_eq!(compare_optional_duration(None, None, false), std::cmp::Ordering::Equal);
    assert_eq!(selected_period_index(&[], 0), None);
    assert_eq!(selected_period_index(&[2, 0], 0), Some(2));
    assert_eq!(selected_period_index(&[2, 0], 1), Some(0));
    assert_eq!(selected_period_index(&[2, 0], 99), Some(0));
}

#[test]
fn worker_detail_keyboard_navigation_and_selection_resets_cover_all_paths() {
    let capture = worker_detail_capture();
    assert!(super::super::runtime_model_ui::selected_async_worker(&empty_capture(), RuntimeViewState::new()).is_none());
    assert!(super::super::runtime_model_ui::selected_async_worker(&blocking_only_capture(), RuntimeViewState::new()).is_none());

    let mut second_worker_view = RuntimeViewState::new();
    second_worker_view.focus = RuntimeWorkersFocus::Blocking;
    second_worker_view.asynchronous_selected = 1;
    let (_, second_worker, _) = super::super::runtime_model_ui::selected_async_worker(&capture, second_worker_view).unwrap();
    assert_eq!(second_worker.thread_id().map(seismograph::recorder::thread::ThreadId::get), Some(2));

    let mut view = RuntimeViewState::new();
    view.detail_mode = RuntimeDetailMode::Worker;
    assert!(!handle_runtime_task_key(KeyCode::Down, KeyModifiers::NONE, &mut view, None));
    assert!(!handle_runtime_task_key(
        KeyCode::Left,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));

    view.cycle_selected = 1;
    assert!(handle_runtime_task_key(
        KeyCode::Down,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!((view.busy_period_selected, view.cycle_selected), (1, 0));

    view.cycle_selected = 1;
    assert!(handle_runtime_task_key(
        KeyCode::Char(']'),
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(
        (
            view.busy_period_sort,
            view.busy_period_descending,
            view.busy_period_selected,
            view.cycle_selected
        ),
        (BusyPeriodSort::Duration, true, 0, 0)
    );

    view.busy_period_selected = 1;
    view.cycle_selected = 1;
    assert!(handle_runtime_task_key(
        KeyCode::Char('r'),
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(
        (view.busy_period_descending, view.busy_period_selected, view.cycle_selected),
        (false, 0, 0)
    );

    // Period 0 has 2 cycles: Enter enters WorkerCycles and resets cycle_selected.
    view.cycle_selected = 1;
    assert!(handle_runtime_task_key(
        KeyCode::Enter,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!((view.detail_mode, view.cycle_selected), (RuntimeDetailMode::WorkerCycles, 0));
    assert!(handle_runtime_task_key(
        KeyCode::Down,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.cycle_selected, 1);
    assert!(!handle_runtime_task_key(
        KeyCode::Left,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert!(handle_runtime_task_key(
        KeyCode::Backspace,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    assert_eq!(view.detail_mode, RuntimeDetailMode::Worker);

    // Period 2 has 0 cycles: End lands on index 2 and Enter is ignored.
    assert!(handle_runtime_task_key(KeyCode::End, KeyModifiers::NONE, &mut view, Some(&capture)));
    assert_eq!(view.busy_period_selected, 2);
    assert!(!handle_runtime_task_key(
        KeyCode::Enter,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
    // Worker 2 has no busy periods: WorkerCycles returns false on Down.
    view.asynchronous_selected = 1;
    view.detail_mode = RuntimeDetailMode::WorkerCycles;
    assert!(!handle_runtime_task_key(
        KeyCode::Down,
        KeyModifiers::NONE,
        &mut view,
        Some(&capture)
    ));
}

#[test]
fn runtime_worker_detail_shortcut_and_task_search_status_enforce_preconditions() {
    let mut app = App::new();
    app.open_task_search();
    assert_eq!(app.status, "Task ID search is available in Detail after a snapshot is loaded.");

    let mut blocking_app = connected_app(MonitorTab::Runtime);
    blocking_app.screen = Screen::Connected {
        descriptor: descriptor(1),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Runtime,
        snapshot: Some(blocking_only_capture()),
    };
    blocking_app.handle_key(KeyCode::Char('w'));
    assert!(matches!(
        blocking_app.screen,
        Screen::Connected {
            tab: MonitorTab::Runtime,
            ..
        }
    ));
    blocking_app.runtime_view.focus = RuntimeWorkersFocus::Blocking;
    blocking_app.handle_key(KeyCode::Char('w'));
    assert!(matches!(
        blocking_app.screen,
        Screen::Connected {
            tab: MonitorTab::Runtime,
            ..
        }
    ));

    let mut info_app = connected_app(MonitorTab::Info);
    info_app.screen = Screen::Connected {
        descriptor: descriptor(1),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Info,
        snapshot: Some(worker_detail_capture()),
    };
    info_app.handle_key(KeyCode::Char('w'));
    assert!(matches!(info_app.screen, Screen::Connected { tab: MonitorTab::Info, .. }));

    let mut app = connected_app(MonitorTab::Runtime);
    app.screen = Screen::Connected {
        descriptor: descriptor(1),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Runtime,
        snapshot: Some(worker_detail_capture()),
    };
    app.runtime_view.focus = RuntimeWorkersFocus::Asynchronous;
    app.runtime_view.section = RuntimeSectionFocus::TaskTypes;
    app.runtime_view.busy_period_selected = 2;
    app.runtime_view.cycle_selected = 3;
    assert!(!app.handle_key(KeyCode::Char('w')));
    assert!(matches!(
        app.screen,
        Screen::Connected {
            tab: MonitorTab::RuntimeTask,
            ..
        }
    ));
    assert_eq!(
        (
            app.runtime_view.section,
            app.runtime_view.detail_mode,
            app.runtime_view.busy_period_selected,
            app.runtime_view.cycle_selected,
        ),
        (RuntimeSectionFocus::Workers, RuntimeDetailMode::Worker, 0, 0)
    );

    let mut view = RuntimeViewState::new();
    view.busy_period_selected = 2;
    view.cycle_selected = 3;
    view.reset();
    assert_eq!((view.busy_period_selected, view.cycle_selected), (0, 0));

    view.busy_period_selected = 2;
    view.cycle_selected = 3;
    reset_runtime_selections(&mut view);
    assert_eq!((view.busy_period_selected, view.cycle_selected), (0, 0));

    view.busy_period_selected = 2;
    view.cycle_selected = 3;
    reset_runtime_group_selection(&mut view);
    assert_eq!((view.busy_period_selected, view.cycle_selected), (0, 0));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one transition suite verifies key handler scroll, runtime drill-down, sort cycling, poll navigation, and reset invariants"
)]
fn key_handlers_cover_scroll_steps_runtime_drilldown_polls_and_hotspot_sorting() {
    // 1. Allocation / Primitive / Thread stack scrolling and object scroll reset.
    let mut alloc = AllocationViewState::new();
    assert!(handle_allocation_key(KeyCode::PageDown, &mut alloc, None));
    assert_eq!(alloc.stack_scroll, 1);
    alloc.stack_scroll = 2;
    assert!(handle_allocation_key(KeyCode::PageUp, &mut alloc, None));
    assert_eq!(alloc.stack_scroll, 1);

    let mut prim = PrimitiveViewState::new();
    assert!(handle_primitive_key(KeyCode::PageDown, &mut prim, None));
    assert_eq!(prim.stack_scroll, 1);
    prim.stack_scroll = 2;
    assert!(handle_primitive_key(KeyCode::PageUp, &mut prim, None));
    assert_eq!(prim.stack_scroll, 1);

    let mut thread = ThreadViewState {
        focus: ThreadFocus::Objects,
        stack_scroll: 4,
        ..ThreadViewState::new()
    };
    assert!(handle_thread_key(KeyCode::PageDown, &mut thread, None));
    assert_eq!(thread.stack_scroll, 5);
    assert!(handle_thread_key(KeyCode::PageUp, &mut thread, None));
    assert_eq!(thread.stack_scroll, 4);
    assert!(handle_thread_key(KeyCode::Char('f'), &mut thread, None));
    assert_eq!(thread.stack_scroll, 0);
    thread.stack_scroll = 4;
    assert!(handle_thread_key(KeyCode::Up, &mut thread, None));
    assert_eq!(thread.stack_scroll, 0);

    // 2. Runtime switching (`[`/`]`), focus (`a`/`b`), and full `reset_runtime_*` / `RuntimeViewState::reset` coverage.
    let three_runtimes = runtime_capture(&[1, 2, 3]);
    let mut view = RuntimeViewState {
        runtime_selected: 2,
        section: RuntimeSectionFocus::GroupTasks,
        asynchronous_selected: 2,
        blocking_selected: 3,
        asynchronous_task_selected: 4,
        blocking_task_selected: 5,
        group_selected_explicitly: true,
        task_selected: 6,
        task_selected_explicitly: true,
        selected_poll: Some((1, 2, 0)),
        activity_scroll: 7,
        ..RuntimeViewState::new()
    };
    view.events.event_selected = 9;
    assert!(handle_runtime_key(KeyCode::Char('['), &mut view, Some(&three_runtimes)));
    assert_eq!(
        (
            view.runtime_selected,
            view.section,
            view.asynchronous_selected,
            view.blocking_selected,
            view.asynchronous_task_selected,
            view.blocking_task_selected,
            view.group_selected_explicitly,
            view.task_selected,
            view.task_selected_explicitly,
            view.selected_poll,
            view.activity_scroll,
            view.events.event_selected,
        ),
        (1, RuntimeSectionFocus::Workers, 0, 0, 0, 0, false, 0, false, None, 0, 0)
    );

    // Reset via `a`, `b`, and `RuntimeViewState::reset`.
    for key in [KeyCode::Char('b'), KeyCode::Char('a')] {
        view.asynchronous_task_selected = 2;
        view.blocking_task_selected = 3;
        view.group_selected_explicitly = true;
        view.task_selected = 4;
        view.task_selected_explicitly = true;
        view.selected_poll = Some((1, 2, 0));
        view.detail_mode = RuntimeDetailMode::Task;
        view.events.event_selected = 5;
        assert!(handle_runtime_key(key, &mut view, None));
        assert_eq!(
            (
                view.asynchronous_task_selected,
                view.blocking_task_selected,
                view.group_selected_explicitly,
                view.task_selected,
                view.task_selected_explicitly,
                view.selected_poll,
                view.detail_mode,
                view.events.event_selected,
            ),
            (0, 0, false, 0, false, None, RuntimeDetailMode::Group, 0)
        );
    }
    view.asynchronous_selected = 2;
    view.asynchronous_task_selected = 3;
    view.group_selected_explicitly = true;
    view.selected_poll = Some((1, 7, 0));
    assert_eq!(view.selected_poll(1, 7), Some(0));
    assert_eq!(view.selected_poll(2, 7), None);
    assert_eq!(view.selected_poll(1, 8), None);
    view.reset();
    assert_eq!(
        (
            view.asynchronous_selected,
            view.asynchronous_task_selected,
            view.group_selected_explicitly,
            view.selected_poll,
        ),
        (0, 0, false, None)
    );

    // 3. Runtime Enter/Backspace/Up/Down/Home/End/PageUp/PageDown/`t` across Workers, TaskTypes, GroupTasks.
    let task_cap = runtime_task_capture();
    let mut view = RuntimeViewState {
        section: RuntimeSectionFocus::Workers,
        activity_scroll: 9,
        ..RuntimeViewState::new()
    };
    assert!(!handle_runtime_key(KeyCode::Backspace, &mut view, Some(&task_cap)));
    assert!(handle_runtime_key(KeyCode::Enter, &mut view, Some(&task_cap)));
    assert_eq!((view.section, view.activity_scroll), (RuntimeSectionFocus::TaskTypes, 0));

    view.task_selected = 3;
    view.selected_poll = Some((1, 7, 0));
    view.task_selected_explicitly = true;
    view.detail_mode = RuntimeDetailMode::Task;
    assert!(handle_runtime_key(KeyCode::Enter, &mut view, Some(&task_cap)));
    assert_eq!(
        (
            view.section,
            view.task_selected,
            view.selected_poll,
            view.group_selected_explicitly,
            view.task_selected_explicitly,
            view.detail_mode,
        ),
        (RuntimeSectionFocus::GroupTasks, 0, None, true, false, RuntimeDetailMode::Group)
    );

    // Enter on GroupTasks with empty snapshot returns true without selecting a task.
    let mut empty_group = RuntimeViewState {
        section: RuntimeSectionFocus::GroupTasks,
        detail_mode: RuntimeDetailMode::Group,
        ..RuntimeViewState::new()
    };
    assert!(handle_runtime_key(KeyCode::Enter, &mut empty_group, None));
    assert!(!empty_group.task_selected_explicitly);
    assert_eq!(empty_group.detail_mode, RuntimeDetailMode::Group);

    // Enter on populated GroupTasks selects task explicitly.
    view.selected_poll = Some((1, 7, 0));
    assert!(handle_runtime_key(KeyCode::Enter, &mut view, Some(&task_cap)));
    assert_eq!(
        (view.task_selected_explicitly, view.selected_poll, view.detail_mode),
        (true, None, RuntimeDetailMode::Task)
    );

    // Up/Down/Home/End across Workers, TaskTypes, GroupTasks.
    view.section = RuntimeSectionFocus::Workers;
    view.asynchronous_task_selected = 2;
    view.group_selected_explicitly = true;
    view.activity_scroll = 3;
    assert!(handle_runtime_key(KeyCode::Down, &mut view, Some(&task_cap)));
    assert_eq!(
        (
            view.activity_scroll,
            view.asynchronous_task_selected,
            view.group_selected_explicitly
        ),
        (0, 0, false)
    );

    view.section = RuntimeSectionFocus::TaskTypes;
    view.task_selected_explicitly = true;
    view.detail_mode = RuntimeDetailMode::Task;
    assert!(handle_runtime_key(KeyCode::Up, &mut view, Some(&task_cap)));
    assert_eq!(
        (view.group_selected_explicitly, view.task_selected_explicitly, view.detail_mode),
        (true, false, RuntimeDetailMode::Group)
    );
    assert!(handle_runtime_key(KeyCode::Home, &mut view, None));
    assert!(!view.group_selected_explicitly);

    view.section = RuntimeSectionFocus::GroupTasks;
    view.task_selected = 2;
    view.selected_poll = Some((1, 7, 0));
    view.events.event_selected = 4;
    view.detail_mode = RuntimeDetailMode::Group;
    assert!(handle_runtime_key(KeyCode::Up, &mut view, Some(&task_cap)));
    assert_eq!(
        (
            view.task_selected,
            view.task_selected_explicitly,
            view.selected_poll,
            view.detail_mode,
            view.events.event_selected,
        ),
        (1, true, None, RuntimeDetailMode::Task, 0)
    );
    view.task_selected = 0;
    assert!(handle_runtime_key(KeyCode::Down, &mut view, Some(&task_cap)));
    assert_eq!((view.task_selected, view.task_selected_explicitly), (0, true));

    // PageUp / PageDown clamping and Blocking histogram toggle `t`.
    view.activity_scroll = 7;
    assert!(handle_runtime_key(KeyCode::PageUp, &mut view, Some(&task_cap)));
    assert_eq!(view.activity_scroll, 2);
    view.activity_scroll = usize::from(u16::MAX) - 2;
    assert!(handle_runtime_key(KeyCode::PageDown, &mut view, Some(&task_cap)));
    assert_eq!(view.activity_scroll, usize::from(u16::MAX));

    view.focus = RuntimeWorkersFocus::Asynchronous;
    view.detail_mode = RuntimeDetailMode::Group;
    assert!(!handle_runtime_key(KeyCode::Char('t'), &mut view, Some(&task_cap)));
    view.focus = RuntimeWorkersFocus::Blocking;
    view.detail_mode = RuntimeDetailMode::Task;
    assert!(!handle_runtime_key(KeyCode::Char('t'), &mut view, Some(&task_cap)));
    view.detail_mode = RuntimeDetailMode::Group;
    let before = view.group_histogram;
    assert!(handle_runtime_key(KeyCode::Char('t'), &mut view, Some(&task_cap)));
    assert_ne!(view.group_histogram, before);

    // 4. `cycle_from_visible` when current sort is inside or outside active focus columns, `End` on 3 workers, and `reset_after_runtime_sort`.
    let three_workers_cap = super::super::snapshot::prepare({
        use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
        use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
        use seismograph::recorder::thread::ThreadId;
        let mut snap = seismograph::snapshot::DecodedSnapshot::new();
        snap.events = Events::new();
        snap.events.events = [1_u64, 2, 3]
            .into_iter()
            .map(|tid| {
                Event::new(
                    ThreadId::new(tid),
                    EventSequence::new(1),
                    EventKind::TaskPollStarted,
                    EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(tid).value_1(1)),
                )
                .timestamp(EventTimestamp::from_ticks(tid * 10))
            })
            .collect();
        snap
    })
    .unwrap();
    let mut workers_end = RuntimeViewState::new();
    assert!(handle_runtime_key(KeyCode::End, &mut workers_end, Some(&three_workers_cap)));
    assert_eq!(workers_end.asynchronous_selected, 2);

    view.focus = RuntimeWorkersFocus::Asynchronous;
    view.section = RuntimeSectionFocus::Workers;
    view.asynchronous_worker_sort = RuntimeWorkerSort::ThreadId;
    assert!(handle_runtime_key(KeyCode::Char('}'), &mut view, None));
    assert_eq!(view.asynchronous_worker_sort, RuntimeWorkerSort::State);
    view.asynchronous_worker_sort = RuntimeWorkerSort::Runs;
    assert!(handle_runtime_key(KeyCode::Char('}'), &mut view, None));
    assert_eq!(view.asynchronous_worker_sort, RuntimeWorkerSort::ThreadId);
    view.asynchronous_worker_sort = RuntimeWorkerSort::Runs;
    assert!(handle_runtime_key(KeyCode::Char('{'), &mut view, None));
    assert_eq!(view.asynchronous_worker_sort, RuntimeWorkerSort::MaximumPollDelay);

    view.section = RuntimeSectionFocus::TaskTypes;
    view.task_selected = 4;
    view.task_selected_explicitly = true;
    view.events.event_selected = 3;
    assert!(handle_runtime_key(KeyCode::Char('}'), &mut view, None));
    assert_eq!(
        (view.task_selected, view.task_selected_explicitly, view.events.event_selected),
        (0, false, 0)
    );

    view.section = RuntimeSectionFocus::GroupTasks;
    view.task_selected_explicitly = true;
    view.events.event_selected = 3;
    assert!(handle_runtime_key(KeyCode::Char('r'), &mut view, None));
    assert_eq!((view.task_selected_explicitly, view.events.event_selected), (false, 0));

    // 5. `handle_runtime_task_key` (`g`, `t`, `Polls`, `Left`/`Right`/`PageDown`, missing task) and `handle_task_polls_key`.
    let mut task_view = RuntimeViewState {
        group_selected_explicitly: false,
        detail_mode: RuntimeDetailMode::Task,
        ..RuntimeViewState::new()
    };
    assert!(!handle_runtime_task_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));
    assert!(!handle_runtime_task_key(KeyCode::Left, KeyModifiers::NONE, &mut task_view, None));

    // `g` on Asynchronous focus switches to Group without toggling `group_histogram`.
    task_view.group_selected_explicitly = true;
    task_view.focus = RuntimeWorkersFocus::Asynchronous;
    let hist_async = task_view.group_histogram;
    assert!(handle_runtime_task_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));
    assert_eq!(
        (task_view.detail_mode, task_view.group_histogram),
        (RuntimeDetailMode::Group, hist_async)
    );

    // `t` in Task + Blocking mode WITH a real selected blocking task is ignored (`detail_mode == Group` guard).
    let blocking_task_cap = super::super::snapshot::prepare({
        use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
        use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
        use seismograph::recorder::thread::ThreadId;
        let mut snap = seismograph::snapshot::DecodedSnapshot::new();
        snap.events = Events::new();
        snap.events.events = vec![
            Event::new(
                ThreadId::new(1),
                EventSequence::new(1),
                EventKind::BlockingTaskStarted,
                EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(9)),
            )
            .timestamp(EventTimestamp::from_ticks(10)),
            Event::new(
                ThreadId::new(1),
                EventSequence::new(2),
                EventKind::BlockingTaskCompleted,
                EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(9).value_0(5)),
            )
            .timestamp(EventTimestamp::from_ticks(20)),
        ];
        snap
    })
    .unwrap();
    let mut blocking_task_view = RuntimeViewState {
        focus: RuntimeWorkersFocus::Blocking,
        section: RuntimeSectionFocus::GroupTasks,
        group_selected_explicitly: true,
        task_selected_explicitly: true,
        detail_mode: RuntimeDetailMode::Task,
        ..RuntimeViewState::new()
    };
    assert!(super::super::runtime_model_ui::detail_task(&blocking_task_cap, blocking_task_view).is_some());
    let blocking_hist_before = blocking_task_view.group_histogram;
    assert!(!handle_runtime_task_key(
        KeyCode::Char('t'),
        KeyModifiers::NONE,
        &mut blocking_task_view,
        Some(&blocking_task_cap)
    ));
    assert_eq!(blocking_task_view.group_histogram, blocking_hist_before);

    task_view.focus = RuntimeWorkersFocus::Blocking;
    task_view.activity_scroll = 5;
    let hist_before = task_view.group_histogram;
    assert!(handle_runtime_task_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));
    assert_eq!((task_view.detail_mode, task_view.activity_scroll), (RuntimeDetailMode::Group, 0));
    assert_ne!(task_view.group_histogram, hist_before);
    let hist_after_g = task_view.group_histogram;
    assert!(handle_runtime_task_key(
        KeyCode::Char('t'),
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));
    assert_ne!(task_view.group_histogram, hist_after_g);
    task_view.focus = RuntimeWorkersFocus::Asynchronous;
    assert!(!handle_runtime_task_key(
        KeyCode::Char('t'),
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));

    // `Polls` mode delegates handled keys to `handle_task_polls_key` and returns true.
    task_view.section = RuntimeSectionFocus::GroupTasks;
    task_view.task_selected_explicitly = true;
    task_view.detail_mode = RuntimeDetailMode::Polls;
    task_view.selected_poll = None;
    assert!(handle_runtime_task_key(
        KeyCode::Down,
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));
    assert_eq!(task_view.selected_poll, Some((1, 7, 0)));

    task_view.detail_mode = RuntimeDetailMode::Group;
    task_view.activity_scroll = 3;
    assert!(handle_runtime_task_key(
        KeyCode::Left,
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));
    assert_eq!(task_view.activity_scroll, 2);
    task_view.activity_scroll = usize::from(u16::MAX);
    assert!(handle_runtime_task_key(
        KeyCode::Right,
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));
    assert_eq!(task_view.activity_scroll, usize::from(u16::MAX));
    task_view.activity_scroll = usize::from(u16::MAX) - 2;
    assert!(handle_runtime_task_key(
        KeyCode::PageDown,
        KeyModifiers::NONE,
        &mut task_view,
        Some(&task_cap)
    ));
    assert_eq!(task_view.activity_scroll, usize::from(u16::MAX));

    // Poll list navigation with 0 polls and 3 polls.
    let empty_task = super::super::runtime::RuntimeTaskSummary {
        runtime_id: 1,
        task_id: 7,
        ..super::super::runtime::RuntimeTaskSummary::default()
    };
    assert!(!handle_task_polls_key(KeyCode::Down, &mut task_view, &empty_task));

    let three_poll_task = super::super::runtime::RuntimeTaskSummary {
        runtime_id: 1,
        task_id: 7,
        metrics: super::super::runtime_timeline::ExecutionMetrics {
            poll_executions: [10_u64, 30, 20]
                .into_iter()
                .map(|dur| super::super::runtime_timeline::PollExecution {
                    interval: super::super::runtime_timeline::Interval { start: 0, end: dur },
                    poll_delay: None,
                    identity: None,
                })
                .collect(),
            ..Default::default()
        },
        ..super::super::runtime::RuntimeTaskSummary::default()
    };
    task_view.poll_sort = TaskPollSort::Order;
    task_view.poll_descending = false;
    task_view.selected_poll = None;
    task_view.events.event_selected = 4;
    assert!(handle_task_polls_key(KeyCode::End, &mut task_view, &three_poll_task));
    assert_eq!((task_view.selected_poll, task_view.events.event_selected), (Some((1, 7, 2)), 0));
    assert!(handle_task_polls_key(KeyCode::Up, &mut task_view, &three_poll_task));
    assert_eq!(task_view.selected_poll, Some((1, 7, 1)));
    assert!(handle_task_polls_key(KeyCode::Down, &mut task_view, &three_poll_task));
    assert_eq!(task_view.selected_poll, Some((1, 7, 2)));
    assert!(handle_task_polls_key(KeyCode::Down, &mut task_view, &three_poll_task));
    assert_eq!(task_view.selected_poll, Some((1, 7, 2)));
    task_view.selected_poll = None;
    assert!(handle_task_polls_key(KeyCode::Down, &mut task_view, &three_poll_task));
    assert_eq!(task_view.selected_poll, Some((1, 7, 0)));

    // 6. Hotspot sort cycling and reverse reset.
    let mut hotspot = HotspotViewState {
        selected: 5,
        descending: true,
        ..HotspotViewState::new()
    };
    assert!(handle_hotspot_key(KeyCode::Char(']'), &mut hotspot, None));
    assert_eq!((hotspot.sort, hotspot.selected), (HotspotSort::Category, 0));
    hotspot.selected = 3;
    assert!(handle_hotspot_key(KeyCode::Char('r'), &mut hotspot, None));
    assert_eq!((hotspot.descending, hotspot.selected), (false, 0));

    // 7. App `w` shortcut, `connect_selected_instance`, and `reset_analysis_views` clear click/selection state.
    let mut app = connected_app(MonitorTab::Runtime);
    app.screen = Screen::Connected {
        descriptor: descriptor(1),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Runtime,
        snapshot: Some(worker_detail_capture()),
    };
    app.runtime_view.group_selected_explicitly = true;
    app.runtime_view.task_selected_explicitly = true;
    app.runtime_view.activity_scroll = 4;
    app.last_runtime_worker_click = Some((0, app.io.instant()));
    app.last_runtime_task_click = Some((1, app.io.instant()));
    app.handle_key(KeyCode::Char('w'));
    assert_eq!(
        (
            app.runtime_view.group_selected_explicitly,
            app.runtime_view.task_selected_explicitly,
            app.runtime_view.activity_scroll,
            app.last_runtime_worker_click,
            app.last_runtime_task_click,
        ),
        (false, false, 0, None, None)
    );

    app.instances = vec![Instance {
        descriptor: descriptor(1),
        recording: RecordingConfiguration::default(),
        server_version: None,
    }];
    app.screen = Screen::Browse;
    app.last_runtime_worker_click = Some((0, app.io.instant()));
    app.last_runtime_task_click = Some((1, app.io.instant()));
    app.connect_selected_instance();
    assert_eq!((app.last_runtime_worker_click, app.last_runtime_task_click), (None, None));

    app.last_runtime_worker_click = Some((0, app.io.instant()));
    app.reset_analysis_views();
    assert_eq!(app.last_runtime_worker_click, None);

    // 8. `HeapViewState::refresh_native` reconciles mimalloc navigation.
    let mimalloc_snap = crate::mimalloc_view::fixture::snapshot();
    let mimalloc_bytes = crate::mimalloc_view::fixture::container(&[crate::mimalloc_view::fixture::source(&mimalloc_snap)]);
    let mimalloc_capture = super::super::snapshot::prepare(seismograph::snapshot::decode(&mimalloc_bytes).unwrap()).unwrap();
    let mut heap = HeapViewState::new();
    heap.mimalloc.root = 99;
    heap.refresh_native(&mimalloc_capture);
    assert!(heap.mimalloc.root < 99);
}
