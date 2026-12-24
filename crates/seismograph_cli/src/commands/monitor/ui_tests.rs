// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::{Duration, Instant, SystemTime};

use jiff::Timestamp;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use seismograph::recorder::Policies;
use seismograph::recorder::event::{
    Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::snapshot::Symbol;
use seismograph_protocol::message::RecordingPolicy;

use super::super::app::{
    CacheFocus, CaptureMode, CaptureStep, IoFocus, PrimitiveFocus, RecordingConfigurationPopup, RuntimeWorkersFocus, ThreadFocus,
};
use super::super::data::AllocationStackFilter;
use super::super::formatting::{format_bytes, format_count, format_runtime_duration};
use super::super::table_ui::centered_rect;
use super::super::test_ui::buffer_text;
use super::*;

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn capture_popup_spinner_uses_supplied_duration_and_clears_background() {
    for (millis, marker) in [(149, "|"), (150, "/"), (300, "-"), (450, "\\")] {
        let mut terminal = Terminal::new(TestBackend::new(80, 15)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(Paragraph::new("X".repeat(1200)), frame.area());
                App::draw_capture_popup(frame, Duration::from_millis(millis), CaptureStep::ALL[0]);
            })
            .unwrap();
        let row = (0..80).map(|x| terminal.backend().buffer()[(x, 4)].symbol()).collect::<String>();
        assert_eq!(terminal.backend().buffer()[(13, 4)].symbol(), marker, "{row}");
        assert_ne!(terminal.backend().buffer()[(11, 9)].symbol(), "X");
    }
    let mut terminal = Terminal::new(TestBackend::new(80, 15)).unwrap();
    terminal
        .draw(|frame| {
            frame.render_widget(Paragraph::new("X".repeat(1200)), frame.area());
            App::draw_capture_popup(frame, Duration::from_millis(450), CaptureStep::Decode);
        })
        .unwrap();
    insta::assert_snapshot!("ui_capture_popup_decode", buffer_text(&terminal));
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(13, 4)].fg, Color::Green);
    assert_eq!(buffer[(13, 5)].fg, Color::Cyan);
    assert!(buffer[(13, 5)].modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[(13, 6)].fg, Color::DarkGray);

    terminal
        .draw(|frame| App::draw_capture_popup(frame, Duration::MAX, CaptureStep::ALL[0]))
        .unwrap();
    assert_eq!(terminal.backend().buffer()[(13, 4)].symbol(), "\\");
    for height in [5, 6] {
        let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
        terminal
            .draw(|frame| App::draw_capture_popup(frame, Duration::ZERO, CaptureStep::ALL[0]))
            .unwrap();
        insta::assert_snapshot!(format!("ui_capture_popup_height_{height}"), buffer_text(&terminal));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn info_unknown_configuration_keeps_identity_but_not_stale_statistics() {
    let (io, _) = seismograph_protocol::io::MonitorIo::new_mocked();
    let mut app = App::with_io(io);
    let owner = seismograph_protocol::monitor::MonitorOwner::WindowsSid("S-1-5-21-1-2-3-1001".into());
    let instance_id = seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]);
    let descriptor = seismograph_protocol::monitor::MonitorDescriptor {
        name: "oracle-monitor".into(),
        instance: Some("oracle-instance".into()),
        process_id: 42,
        instance_id,
        endpoint: seismograph_protocol::monitor::MonitorEndpoint::for_instance(
            std::path::Path::new(r"C:\registry"),
            &owner,
            42,
            instance_id,
        ),
        owner,
    };
    app.screen = Screen::Connected {
        descriptor,
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Info,
        snapshot: None,
    };
    app.recorder_statistics = Some(RecorderStatistics {
        thread_count: 17,
        allocated_bytes: 987,
        total_events: 21,
        retained_events: 13,
        lost_events: 8,
        ..RecorderStatistics::default()
    });
    for (unknown, name) in [
        (false, "ui_info_connected_known_statistics"),
        (true, "ui_info_connected_unknown_configuration"),
    ] {
        app.recording_unknown = unknown;
        insta::assert_snapshot!(name, render_sized(&app, 180, 50));
    }
    app.screen = Screen::Offline {
        path: "pending.seismograph".into(),
        tab: MonitorTab::Io,
        snapshot: None,
    };
    insta::assert_snapshot!("ui_offline_io_loading", render_sized(&app, 180, 50));
    for (height, row) in [(3, 2), (4, 3)] {
        let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert_eq!(terminal.backend().buffer()[(2, row)].symbol(), "O");
    }
}

#[test]
fn connected_footer_unknown_has_no_disabled_indicators() {
    let unknown = connected_footer(None, CaptureMode::Continue, Some("captured"), "pending");
    assert_eq!(
        &unknown.spans[..3].iter().map(|span| span.content.as_ref()).collect::<Vec<_>>(),
        &[" F1", " help │", " Recording UNKNOWN: "]
    );
    assert!(!unknown.spans.iter().any(|span| span.style.fg == Some(Color::Red)));
    assert_eq!(unknown.spans[unknown.spans.len() - 2].content, " captured");
    assert_eq!(unknown.spans.last().unwrap().content, " │ pending");
    let mut configuration = RecordingConfiguration::default();
    configuration.allocations.enabled = true;
    configuration.runtime_tasks.enabled = true;
    let known = connected_footer(Some(configuration), CaptureMode::Continue, None, "done");
    assert_eq!(known.spans[2].content, " A/E/X/R/I/C: ");
    assert_eq!(
        known.spans[3..9].iter().map(|span| span.content.as_ref()).collect::<String>(),
        "A--R--"
    );
    assert_eq!(known.spans[3].style.fg, Some(Color::Green));
    assert_eq!(known.spans[4].style.fg, Some(Color::Red));
    assert_eq!(known.spans.last().unwrap().content, " │ done");
}

#[test]
fn duration_units_change_at_exact_thresholds() {
    for (nanos, expected) in [
        (0, "0ns"),
        (999, "999ns"),
        (1000, "1.00µs"),
        (1001, "1.00µs"),
        (1019, "1.02µs"),
        (999_999, "1.00ms"),
        (1_000_000, "1.00ms"),
        (1_000_001, "1.00ms"),
        (1_009_999, "1.01ms"),
        (999_999_999, "1.00s"),
        (1_000_000_000, "1.00s"),
        (1_009_999_999, "1.01s"),
    ] {
        assert_eq!(format_runtime_duration(nanos), expected, "{nanos}");
    }
}

fn descriptor() -> MonitorDescriptor {
    MonitorDescriptor {
        name: "worker".into(),
        instance: Some("west".into()),
        process_id: 42,
        instance_id: seismograph_protocol::monitor::InstanceId::from_bytes([1; 16]),

        owner: seismograph_protocol::monitor::MonitorOwner::UnixUser(1001),

        endpoint: seismograph_protocol::monitor::MonitorEndpoint::UnixSocket(std::path::PathBuf::from(
            "/run/seismograph/1001/42-01010101010101010101010101010101.sock",
        )),
    }
}

fn runtime_event(thread: u64, sequence: u64, kind: EventKind, payload: EventPayload, stack: &[u64]) -> Event {
    Event::new(ThreadId::new(thread), EventSequence::new(sequence), kind, payload)
        .timestamp(EventTimestamp::from_ticks(sequence * 100))
        .call_stack(stack.iter().copied().map(Address::new).collect())
}

fn representative_capture() -> Box<CapturedSnapshot> {
    representative_capture_with_native(Some(crate::native_view::fixture::snapshot()))
}

fn representative_symbols() -> Vec<Symbol> {
    [
        (0x1000, "app::allocate", "app.rs", 10),
        (0x2000, "app::allocate_medium", "medium.rs", 20),
        (0x3000, "app::free", "free.rs", 30),
        (0x9000, "rallocator::allocate", "rallocator/src/lib.rs", 1),
    ]
    .into_iter()
    .map(|(address, name, filename, line)| {
        let mut symbol = Symbol::new(Address::new(address));
        symbol.name = Some(name.into());
        symbol.filename = Some(filename.into());
        symbol.line = Some(line);
        symbol
    })
    .collect()
}

fn representative_events() -> Events {
    let allocation_payload = |id| {
        use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind};
        EventPayload::Allocation(
            Allocation::new(
                AllocationId::new(id),
                EventThreadId::new(1),
                HeapId::new(1),
                HeapKind::General,
                Address::new(id),
            )
            .alignment(8),
        )
    };
    let mut events = {
        let mut value = Events::new();
        value.clock = EventClock::ProcessMonotonic;
        value.total_events = 10;
        value.lost_events = 1;
        value.recording = Policies::default();
        value.threads = vec![
            ThreadLog::new(ThreadId::new(1)).total_events(7).lost_events(1).name("producer"),
            ThreadLog::new(ThreadId::new(2)).total_events(3).name("consumer"),
        ];
        value.events = vec![
            runtime_event(1, 1, EventKind::ArcClone, EventPayload::Object(ObjectId::new(7)), &[0x1000]),
            runtime_event(2, 2, EventKind::ArcDeref, EventPayload::Object(ObjectId::new(7)), &[0x3000]),
            runtime_event(1, 11, EventKind::ArcDrop, EventPayload::Object(ObjectId::new(7)), &[]),
            runtime_event(1, 3, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(8)), &[0x1000]),
            runtime_event(2, 4, EventKind::MutexContention, EventPayload::Object(ObjectId::new(8)), &[0x3000]),
            runtime_event(1, 5, EventKind::Allocation, allocation_payload(9), &[0x1000]),
            runtime_event(2, 6, EventKind::Deallocation, allocation_payload(9), &[0x3000]),
            runtime_event(1, 12, EventKind::Allocation, allocation_payload(10), &[]),
            runtime_event(2, 13, EventKind::Deallocation, allocation_payload(10), &[]),
        ];
        value
    };
    events.events.extend(io_and_cache_events());
    events.events.extend(async_task_events());
    events.events.extend(blocking_task_events());
    events
}

fn io_and_cache_events() -> [Event; 4] {
    [
        runtime_event(
            1,
            14,
            EventKind::IoReadStarted,
            EventPayload::Io(
                IoEvent::new(
                    IoOperationId::from_raw(1).unwrap(),
                    IoResourceId::from_raw(2).unwrap(),
                    IoResourceKind::File,
                    IoOutcome::Pending,
                )
                .buffer_id(BufferId::from_raw(3).unwrap())
                .requested_bytes(4_096)
                .completed_bytes(0)
                .buffer_len(8_192)
                .buffer_span_count(2),
            ),
            &[],
        ),
        runtime_event(
            1,
            15,
            EventKind::IoReadFinished,
            EventPayload::Io(
                IoEvent::new(
                    IoOperationId::from_raw(1).unwrap(),
                    IoResourceId::from_raw(2).unwrap(),
                    IoResourceKind::File,
                    IoOutcome::Success,
                )
                .buffer_id(BufferId::from_raw(3).unwrap())
                .requested_bytes(4_096)
                .completed_bytes(2_048)
                .buffer_len(10_240)
                .buffer_span_count(3),
            ),
            &[],
        ),
        runtime_event(
            2,
            16,
            EventKind::CacheHit,
            EventPayload::Numeric(NumericEvent::new(ObjectId::new(0x1234))),
            &[],
        ),
        runtime_event(
            2,
            17,
            EventKind::CacheMiss,
            EventPayload::Numeric(NumericEvent::new(ObjectId::new(0x1234))),
            &[],
        ),
    ]
}

fn async_task_events() -> [Event; 3] {
    [
        runtime_event(
            1,
            7,
            EventKind::TaskSpawned,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(10).value_0(11)),
            &[0x1000],
        ),
        runtime_event(
            1,
            8,
            EventKind::TaskPollStarted,
            EventPayload::Runtime(
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                    .subject_id(10)
                    .value_0(25)
                    .value_1(1),
            ),
            &[],
        ),
        runtime_event(
            1,
            9,
            EventKind::TaskPollFinished,
            EventPayload::Runtime(
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                    .subject_id(10)
                    .value_0(200)
                    .value_1(1),
            ),
            &[],
        ),
    ]
}

fn blocking_task_events() -> [Event; 4] {
    [
        runtime_event(
            3,
            10,
            EventKind::WorkerStarted,
            EventPayload::Runtime(
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                    .subject_id(3)
                    .value_0(2)
                    .value_1(u64::from(u32::MAX)),
            ),
            &[],
        ),
        runtime_event(
            1,
            11,
            EventKind::BlockingTaskSpawned,
            EventPayload::Runtime(
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                    .subject_id(20)
                    .related_id(10)
                    .value_0(16),
            ),
            &[0x1000],
        ),
        runtime_event(
            3,
            12,
            EventKind::BlockingTaskStarted,
            EventPayload::Runtime(
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                    .subject_id(20)
                    .value_0(0)
                    .value_1(16),
            ),
            &[],
        ),
        runtime_event(
            3,
            13,
            EventKind::BlockingTaskCompleted,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(20).value_0(1)),
            &[],
        ),
    ]
}

fn representative_capture_with_native(native: Option<seismograph_rallocator::native::Snapshot>) -> Box<CapturedSnapshot> {
    let decoded = {
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = representative_events();
        value.sources = native
            .map(|native| crate::mimalloc_view::fixture::source(&native.into()))
            .into_iter()
            .collect();
        value.symbols = representative_symbols();
        value.capture_duration = std::time::Duration::from_nanos(1);
        value
    };
    let mut capture = super::super::snapshot::prepare(decoded).unwrap();
    capture.captured_at = Some(SystemTime::UNIX_EPOCH);
    capture.captured_instant = Some(Instant::now());
    capture
}

fn render_sized(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw_with_test_version(frame, "98.76.54")).unwrap();
    buffer_text(&terminal)
}

fn render(app: &App) -> String {
    render_sized(app, 180, 60)
}

fn offline_events(tab: MonitorTab, events: Events) -> App {
    let capture = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = events;
        value
    })
    .unwrap();
    let mut app = App::with_io(seismograph_protocol::io::MonitorIo::new_mocked().0);
    app.screen = Screen::Offline {
        tab,
        path: "capture.seismograph".into(),
        snapshot: Some(capture),
    };
    app
}

fn primitive_navigation_app() -> App {
    let primitive = |sequence, kind, address| runtime_event(1, sequence, kind, EventPayload::Object(ObjectId::new(1)), &[address]);
    offline_events(MonitorTab::Primitives, {
        let mut value = Events::new();
        value.events = vec![
            primitive(1, EventKind::ArcDeref, 0x11),
            primitive(2, EventKind::MutexAccess, 0x22),
            primitive(3, EventKind::MutexRelease, 0x33),
            primitive(4, EventKind::MutexRelease, 0x44),
        ];
        value
    })
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn primitive_navigation_drills_through_operations_and_hotspots() {
    use crossterm::event::KeyCode;

    let mut app = primitive_navigation_app();
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::End);
    insta::assert_snapshot!("ui_primitive_last_hotspot", render(&app));

    app.handle_key(KeyCode::Backspace);
    app.handle_key(KeyCode::End);
    insta::assert_snapshot!("ui_primitive_last_operation", render(&app));

    app.handle_key(KeyCode::Char('r'));
    app.handle_key(KeyCode::End);
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::End);
    insta::assert_snapshot!("ui_primitive_last_hotspot_reversed", render(&app));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn empty_worker_category_does_not_show_the_previous_worker_activity() {
    use crossterm::event::KeyCode;

    let mut app = offline_events(MonitorTab::Runtime, Events::new().events(async_task_events().into()));
    insta::assert_snapshot!("ui_runtime_async_worker", render(&app));
    app.handle_key(KeyCode::Char('b'));
    insta::assert_snapshot!("ui_runtime_empty_blocking_worker", render(&app));
    app.handle_key(KeyCode::Char('a'));
    insta::assert_snapshot!("ui_runtime_async_worker", render(&app));
}

fn task_operations_app(acquisition_stack: &[u64]) -> App {
    use crossterm::event::{KeyCode, KeyModifiers};
    use seismograph::recorder::Policy;

    let boundary = |kind, sequence, ticks, value| {
        let mut event = runtime_event(
            1,
            sequence,
            kind,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(1).value_0(value)),
            &[],
        );
        event.timestamp = EventTimestamp::from_ticks(ticks);
        event
    };
    let op = |kind, sequence, ticks, object, stack: &[u64]| {
        let mut event = runtime_event(1, sequence, kind, EventPayload::Object(ObjectId::new(object)), stack);
        event.timestamp = EventTimestamp::from_ticks(ticks);
        event
    };
    let mut events = vec![
        boundary(EventKind::WorkerStarted, 1, 0, 1),
        boundary(EventKind::TaskPollStarted, 2, 100, 0),
        op(EventKind::MutexAccess, 3, 107, 0x11, acquisition_stack),
        op(EventKind::MutexRelease, 4, 125, 0x11, &[0x11]),
        op(EventKind::ArcClone, 5, 125, 0x22, &[0x22]),
    ];
    events.extend((6..29).map(|seq| op(EventKind::ArcDeref, seq, 120 + seq, 0x44, &[0x44])));
    events.extend([
        boundary(EventKind::TaskPollFinished, 29, 160, 60),
        boundary(EventKind::TaskPollStarted, 30, 300, 0),
        op(EventKind::ArcDrop, 31, 303, 0x33, &[0x33]),
        boundary(EventKind::TaskPollFinished, 32, 310, 10),
    ]);
    let mut app = offline_events(MonitorTab::RuntimeTask, {
        let mut value = Events::new();
        value.clock = EventClock::ProcessMonotonic;
        value.recording = Policies::new().runtime_tasks(Policy::enabled());
        value.events = events;
        value
    });
    app.handle_key_with_modifiers(KeyCode::Char('f'), KeyModifiers::CONTROL);
    app.handle_key(KeyCode::Char('1'));
    app.handle_key(KeyCode::Enter);
    app
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn task_event_stack_scrolls_to_deep_frames_without_moving_the_operation() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut app = task_operations_app(&(0x1000..0x1040).collect::<Vec<_>>());
    render(&app);
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::Char('e'));
    insta::assert_snapshot!("ui_task_event_stack_top", render(&app));
    for _ in 0..64 {
        super::super::should_exit(&mut app, KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
    }
    insta::assert_snapshot!("ui_task_event_stack_bottom", render(&app));
    super::super::should_exit(&mut app, KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    insta::assert_snapshot!("ui_task_event_stack_up_one", render(&app));
    app.handle_key(KeyCode::Down);
    insta::assert_snapshot!("ui_task_event_next_operation", render(&app));
    app.handle_key(KeyCode::Up);
    insta::assert_snapshot!("ui_task_event_stack_top", render(&app));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn task_operations_follow_the_selected_poll_and_measure_gaps_across_operation_kinds() {
    use crossterm::event::KeyCode;

    let mut app = task_operations_app(&[0x11]);
    insta::assert_snapshot!("ui_task_operations_no_selected_poll", render(&app));
    app.handle_key(KeyCode::Enter);
    insta::assert_snapshot!("ui_task_operations_first_poll", render(&app));
    app.handle_key(KeyCode::Char('e'));
    app.handle_key(KeyCode::Down);
    insta::assert_snapshot!("ui_task_operations_second_event", render(&app));
    app.handle_key(KeyCode::End);
    insta::assert_snapshot!("ui_task_operations_last_event", render(&app));
    app.handle_key(KeyCode::Backspace);
    app.handle_key(KeyCode::Down);
    insta::assert_snapshot!("ui_task_operations_second_poll", render(&app));
    app.handle_key(KeyCode::Backspace);
    insta::assert_snapshot!("ui_task_operations_no_selected_poll", render(&app));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn versions_identify_monitor_and_server_before_capture_and_after_reconnect() {
    use crossterm::event::KeyCode;

    let mut app = App::new();
    app.instances.push(super::super::app::Instance {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        server_version: Some("12.34.56-rc.7".into()),
    });
    insta::assert_snapshot!("ui_browser_one_instance", render(&app));
    app.handle_key(KeyCode::Enter);
    insta::assert_snapshot!("ui_connected_versions_80x24", render_sized(&app, 80, 24));
    assert!(matches!(app.screen, Screen::Connected { snapshot: None, .. }));

    // Selecting another instance must not retain the previous server version.
    app.screen = Screen::Browse;
    app.instances[0].server_version = None;
    app.handle_key(KeyCode::Enter);
    insta::assert_snapshot!("ui_connected_unknown_server_version", render_sized(&app, 80, 24));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "full-screen offline version rendering exceeds the 10-second Miri test budget; native and cargo careful retain loaded and unloaded output coverage"
)]
fn offline_version_is_local_and_does_not_claim_to_identify_the_snapshot_producer() {
    let mut app = App::offline("capture.seismograph".into());
    for loaded in [false, true] {
        if loaded {
            app.finish_offline_load(representative_capture());
        }
        let output = render_frame(|frame| app.draw_with_snapshot_time(frame, |_| "00:00:00 (0s ago)".into()));
        assert!(output.contains(&format!("{:<18}: {}", "Monitor version", env!("CARGO_PKG_VERSION"))));
        assert!(output.contains(&format!("{:<18}: unknown (not recorded in snapshot)", "Server version")));
    }
}

fn mouse_event(kind: crossterm::event::MouseEventKind, column: u16, row: u16) -> crossterm::event::MouseEvent {
    crossterm::event::MouseEvent {
        kind,
        column,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "full-buffer Ratatui rendering exceeds the 10-second Miri test budget; native and cargo careful retain visible-row mouse coverage"
)]
fn mouse_heap_table_tracks_actual_visible_rows() {
    let mut native = crate::native_view::fixture::snapshot();
    native.owners = (1..81)
        .map(|index| seismograph_rallocator::native::Owner {
            id: index,
            leased: true,
            ..Default::default()
        })
        .collect();
    native.owner_count = 80;
    let capture = representative_capture_with_native(Some(native));
    let mut app = App::offline("click-test.seismograph".into());
    app.screen = Screen::Offline {
        path: "click-test.seismograph".into(),
        tab: MonitorTab::Heaps,
        snapshot: Some(capture),
    };
    app.heap_view.native.root = 65;
    let area = Rect::new(0, 0, 180, 40);
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let mut found = 0;
    for row in 0..area.height {
        let Some((ListTarget::HeapBuckets, index)) = app.panels.rows.at(area, 1, row) else {
            continue;
        };
        let text = (0..58)
            .map(|column| terminal.backend().buffer()[(column, row)].symbol())
            .collect::<String>();
        assert!(text.contains(&format!("Owner {}", index - 1)), "{index}: {text}");
        found += 1;
    }
    assert!(found > 5);
}

fn rendered_target(app: &App, target: ListTarget) -> (u16, u16, usize) {
    let area = Rect::new(0, 0, 180, 60);
    (0..area.height)
        .rev()
        .find_map(|row| {
            (0..area.width).find_map(|column| {
                app.panels
                    .rows
                    .at(area, column, row)
                    .and_then(|(found, index)| (found == target).then_some((column, row, index)))
            })
        })
        .unwrap_or_else(|| panic!("no rendered row for {target:?}"))
}

#[test]
#[cfg_attr(
    miri,
    ignore = "repeated panel rendering and mouse-target reconstruction exceed the 10-second Miri test budget; native and cargo careful retain the full selection matrix"
)]
fn mouse_lists_activate_with_the_same_selection_and_enter_semantics() {
    use crossterm::event::{KeyCode, MouseButton, MouseEventKind};

    for (tab, target) in [
        (MonitorTab::Heaps, ListTarget::HeapBuckets),
        (MonitorTab::Allocations, ListTarget::Allocations),
        (MonitorTab::Primitives, ListTarget::PrimitiveTypes),
        (MonitorTab::Primitives, ListTarget::PrimitiveOperations),
        (MonitorTab::Primitives, ListTarget::PrimitiveHotspots),
        (MonitorTab::Threads, ListTarget::Threads),
        (MonitorTab::Threads, ListTarget::ThreadOperations),
        (MonitorTab::Threads, ListTarget::ThreadParticipants),
        (MonitorTab::Threads, ListTarget::ThreadObjects),
        (MonitorTab::Io, ListTarget::IoResources),
        (MonitorTab::Io, ListTarget::IoOperations),
        (MonitorTab::Cache, ListTarget::CacheTiers),
        (MonitorTab::Cache, ListTarget::CacheOperations),
    ] {
        let make_app = || {
            let mut app = App::offline("click-test.seismograph".into());
            app.screen = Screen::Offline {
                path: "click-test.seismograph".into(),
                tab,
                snapshot: Some(representative_capture()),
            };
            app
        };
        let mut mouse = make_app();
        let mut keyboard = make_app();
        match target {
            ListTarget::PrimitiveOperations => keyboard.primitive_view.focus = PrimitiveFocus::Operations,
            ListTarget::PrimitiveHotspots => keyboard.primitive_view.focus = PrimitiveFocus::Hotspots,
            ListTarget::ThreadOperations => keyboard.thread_view.focus = ThreadFocus::Operations,
            ListTarget::ThreadParticipants => keyboard.thread_view.focus = ThreadFocus::Participants,
            ListTarget::ThreadObjects => keyboard.thread_view.focus = ThreadFocus::Objects,
            ListTarget::IoOperations => keyboard.io_view.focus = IoFocus::Operations,
            ListTarget::CacheOperations => keyboard.cache_view.focus = CacheFocus::Operations,
            _ => {}
        }
        render(&mouse);
        render(&keyboard);
        let (column, row, index) = rendered_target(&mouse, target);
        keyboard.handle_key(KeyCode::Up);
        for _ in 0..index {
            keyboard.handle_key(KeyCode::Down);
        }
        if target != ListTarget::HeapBuckets {
            keyboard.handle_key(KeyCode::Enter);
        }
        mouse.handle_mouse(
            mouse_event(MouseEventKind::Down(MouseButton::Left), column, row),
            Rect::new(0, 0, 180, 60),
        );
        assert_eq!(
            (
                mouse.heap_view,
                mouse.allocation_view,
                mouse.primitive_view,
                mouse.thread_view,
                mouse.runtime_view,
                mouse.io_view,
                mouse.cache_view,
            ),
            (
                keyboard.heap_view,
                keyboard.allocation_view,
                keyboard.primitive_view,
                keyboard.thread_view,
                keyboard.runtime_view,
                keyboard.io_view,
                keyboard.cache_view,
            ),
            "{target:?}",
        );
        assert!(matches!(mouse.screen, Screen::Offline { .. }), "{target:?}");
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn mouse_browser_uses_the_rendered_scroll_offset_and_connects_once() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let mut app = App::new();
    app.instances = (0..80)
        .map(|process_id| {
            let mut descriptor = descriptor();
            descriptor.process_id = process_id;
            super::super::app::Instance {
                descriptor,
                recording: RecordingConfiguration::default(),
                server_version: None,
            }
        })
        .collect();
    app.selected = 70;
    render(&app);
    let area = Rect::new(0, 0, 180, 60);
    let (_, index) = app.panels.rows.at(area, 1, 1).unwrap();
    assert!(index > 0);
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1), area);
    assert_eq!(app.selected, index);
    assert!(matches!(&app.screen, Screen::Connected { descriptor, .. } if descriptor.process_id == u32::try_from(index).unwrap()));
    insta::assert_snapshot!("ui_mouse_browser_connected", render_sized(&app, 80, 24));
    app.handle_mouse(mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 1), area);
    assert_eq!(app.selected, index);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn native_keyboard_drilldown_and_scrolling_follow_wrapped_bounds() {
    use crossterm::event::KeyCode;

    use super::super::native_ui::Depth;
    let mut app = App::offline("click-test.seismograph".into());
    app.screen = Screen::Offline {
        path: "click-test.seismograph".into(),
        tab: MonitorTab::Heaps,
        snapshot: Some(representative_capture()),
    };

    render_sized(&app, 80, 24);
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.heap_view.native.depth, Depth::Memory);
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.heap_view.native.depth, Depth::MemoryDetail);
    render_sized(&app, 80, 24);
    app.handle_key(KeyCode::End);
    insta::assert_snapshot!("ui_native_memory_detail_bottom", render_sized(&app, 80, 24));
    let limit = app.panels.rows.native_scroll_limit.get();
    assert!(limit > 0);
    app.handle_key(KeyCode::Up);
    assert_eq!((app.heap_view.native.scroll, app.heap_view.native.memory), (limit - 1, 0));
    insta::assert_snapshot!("ui_native_memory_detail_up", render_sized(&app, 80, 24));
    assert!(!app.handle_key(KeyCode::Esc));
    assert_eq!(app.heap_view.native.depth, Depth::Memory);
    assert!(!app.handle_key(KeyCode::Esc));
    assert_eq!(app.heap_view.native.depth, Depth::Root);

    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Down);
    insta::assert_snapshot!("ui_native_owner_selected", render(&app));
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::PageDown);
    assert!(app.heap_view.native.scroll > 0);
    insta::assert_snapshot!("ui_native_owner_detail_scrolled", render(&app));
    for _ in 0..3 {
        assert!(!app.handle_key(KeyCode::Esc));
    }
    app.handle_key(KeyCode::Down);
    insta::assert_snapshot!("ui_native_owner_unknown", render(&app));
    assert_eq!(app.heap_view.native.scroll, 0);

    for key in [KeyCode::Up, KeyCode::Enter, KeyCode::End, KeyCode::Up, KeyCode::Enter] {
        app.handle_key(key);
    }
    render_sized(&app, 80, 24);
    app.handle_key(KeyCode::End);
    insta::assert_snapshot!("ui_native_returns_scroll_bottom", render_sized(&app, 80, 24));
    let limit = app.panels.rows.native_scroll_limit.get();
    assert!(limit > 0);
    app.handle_key(KeyCode::PageUp);
    insta::assert_snapshot!("ui_native_returns_scroll_page_up", render_sized(&app, 80, 24));
    assert_eq!(app.heap_view.native.scroll, limit.saturating_sub(5));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn wrapped_operation_details_clamp_after_wrapping_without_hiding_the_last_frame() {
    let text = render_frame_sized(40, 8, |frame| {
        let area = frame.area();
        frame.render_widget(
            wrapped_detail_paragraph(
                &["operation detail ".repeat(100), "application::last_frame".into()],
                Block::default().borders(Borders::ALL),
                area,
                usize::MAX,
            ),
            area,
        );
    });
    insta::assert_snapshot!("ui_wrapped_detail_clamped", text);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn native_inventory_end_navigation_keeps_global_mouse_indices() {
    use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
    let mut native = crate::native_view::fixture::snapshot();
    let owner = native.owners[0];
    native.owners = (0..1024)
        .map(|index| seismograph_rallocator::native::Owner {
            id: 0x1000 + index,
            ..owner
        })
        .collect();
    native.owner_count = 1024;
    let snapshot = representative_capture_with_native(Some(native));
    let mut app = App::offline("large-inventory.seismograph".into());
    app.screen = Screen::Offline {
        path: "large-inventory.seismograph".into(),
        tab: MonitorTab::Heaps,
        snapshot: Some(snapshot),
    };
    render(&app);
    app.handle_key(KeyCode::End);
    assert_eq!(app.heap_view.native.root, 1025);
    insta::assert_snapshot!("ui_native_large_inventory_end", render(&app));
    let (column, row, index) = rendered_target(&app, ListTarget::HeapBuckets);
    assert!(index > 900);
    app.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), column, row),
        Rect::new(0, 0, 180, 60),
    );
    assert_eq!(app.heap_view.native.root, index);
    app.handle_key(KeyCode::Home);
    assert_eq!(app.heap_view.native.root, 0);
    insta::assert_snapshot!("ui_native_large_inventory_home", render(&app));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn native_end_then_page_up_and_resized_up_use_actual_wrapped_bounds() {
    use crossterm::event::KeyCode;

    use super::super::native_ui::Depth;
    let mut native = crate::native_view::fixture::snapshot();
    native.owners[0]
        .observation
        .as_mut()
        .unwrap()
        .classes
        .fill(seismograph_rallocator::native::ClassState {
            object_bytes: 65_536,
            slab_bytes: 262_144,
            capacity: 4,
            observed_slabs: 2,
            ..Default::default()
        });
    let capture = representative_capture_with_native(Some(native));
    let mut app = App::offline("wrapped-native.seismograph".into());
    app.screen = Screen::Offline {
        path: "wrapped-native.seismograph".into(),
        tab: MonitorTab::Heaps,
        snapshot: Some(capture),
    };
    app.heap_view.native.root = 2;
    app.heap_view.native.depth = Depth::Class;
    render_sized(&app, 80, 24);
    app.handle_key(KeyCode::End);
    insta::assert_snapshot!("ui_native_class_scroll_bottom", render_sized(&app, 80, 24));
    let limit = app.panels.rows.native_scroll_limit.get();
    assert!(limit > 5);
    app.handle_key(KeyCode::PageUp);
    insta::assert_snapshot!("ui_native_class_scroll_page_up", render_sized(&app, 80, 24));
    assert_eq!(app.heap_view.native.scroll, limit - 5);
    app.handle_key(KeyCode::End);
    render_sized(&app, 80, 28);
    let resized_limit = app.panels.rows.native_scroll_limit.get();
    assert!(resized_limit > 0 && resized_limit < limit);
    app.handle_key(KeyCode::Up);
    insta::assert_snapshot!("ui_native_class_scroll_resized_up", render_sized(&app, 80, 28));
    assert_eq!(app.heap_view.native.scroll, resized_limit - 1);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn native_missing_decode_and_capture_errors_remain_visible() {
    let mut app = App::offline("native-error.seismograph".into());
    app.screen = Screen::Offline {
        path: "native-error.seismograph".into(),
        tab: MonitorTab::Heaps,
        snapshot: Some(representative_capture_with_native(None)),
    };
    insta::assert_snapshot!("ui_native_missing_source", render(&app));
    if let Screen::Offline {
        snapshot: Some(capture), ..
    } = &mut app.screen
    {
        capture.heap_error = Some("native payload decode failed: invalid class tag".into());
    }
    insta::assert_snapshot!("ui_native_decode_error", render(&app));
    app.snapshot_error = Some("capture unavailable: transport disconnected".into());
    insta::assert_snapshot!("ui_native_capture_error", render(&app));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn native_slot_failure_is_explicit_in_owner_selection() {
    use crossterm::event::KeyCode;
    let mut native = crate::native_view::fixture::snapshot();
    native.owners[1].source = seismograph_rallocator::native::ObservationSource::Unavailable;
    let snapshot = representative_capture_with_native(Some(native));
    let mut app = App::offline("slot-failure.seismograph".into());
    app.screen = Screen::Offline {
        path: "slot-failure.seismograph".into(),
        tab: MonitorTab::Heaps,
        snapshot: Some(snapshot),
    };
    render(&app);
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Down);
    insta::assert_snapshot!("ui_native_owner_unavailable", render(&app));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn native_mouse_drilldowns_and_wheel_focus_the_actual_lists() {
    use crossterm::event::{KeyCode, MouseButton, MouseEventKind};

    use super::super::native_ui::Depth;
    let mut app = App::offline("native-mouse.seismograph".into());
    app.screen = Screen::Offline {
        path: "native-mouse.seismograph".into(),
        tab: MonitorTab::Heaps,
        snapshot: Some(representative_capture()),
    };
    let area = Rect::new(0, 0, 180, 60);
    render(&app);
    let (column, row, index) = rendered_target(&app, ListTarget::HeapBuckets);
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    assert_eq!(app.heap_view.native.root, index);
    insta::assert_snapshot!("ui_native_owner_mouse_clicked", render(&app));
    app.handle_key(KeyCode::Home);
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Enter);
    render(&app);
    let (column, row, index) = rendered_target(&app, ListTarget::NativeSubsystems);
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    assert_eq!(app.heap_view.native.subsystem, index);
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.heap_view.native.depth, Depth::Detail);
    insta::assert_snapshot!("ui_native_mouse_subsystem_detail", render(&app));
    assert!(!app.handle_key(KeyCode::Esc));
    app.handle_key(KeyCode::Home);
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::End);
    render(&app);
    let (column, row, index) = rendered_target(&app, ListTarget::NativeClasses);
    assert_eq!(index, 43);
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.heap_view.native.depth, Depth::Class);
    render(&app);
    let (column, row, _) = rendered_target(&app, ListTarget::NativeClasses);
    app.handle_mouse(mouse_event(MouseEventKind::ScrollUp, column, row), area);
    assert_eq!((app.heap_view.native.depth, app.heap_view.native.class), (Depth::Classes, 42));
    insta::assert_snapshot!("ui_native_mouse_classes_wheel_up", render(&app));
    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Home);
    app.handle_key(KeyCode::Enter);
    render(&app);
    let (column, row, index) = rendered_target(&app, ListTarget::NativeMemory);
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    assert_eq!(app.heap_view.native.memory, index);
    insta::assert_snapshot!("ui_native_memory_unknown", render(&app));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn allocation_event_mode_renders_records_and_missing_stacks() {
    use crossterm::event::KeyCode;
    let mut app = App::offline("allocation-events.seismograph".into());
    app.screen = Screen::Offline {
        path: "allocation-events.seismograph".into(),
        tab: MonitorTab::Allocations,
        snapshot: Some(representative_capture()),
    };
    let hotspots = render(&app);
    app.handle_key(KeyCode::Char('e'));
    insta::assert_snapshot!("ui_allocation_events_mode", render(&app));
    app.handle_key(KeyCode::Down);
    insta::assert_snapshot!("ui_allocation_events_second", render(&app));
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Char('f'));
    insta::assert_snapshot!("ui_allocation_event_without_stack", render(&app));
    app.handle_key(KeyCode::Char('f'));
    app.handle_key(KeyCode::Char('e'));
    assert_eq!(render(&app), hotspots);

    let empty = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
    app.finish_offline_load(empty);
    app.handle_key(KeyCode::Char('e'));
    insta::assert_snapshot!("ui_allocation_events_empty", render(&app));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "full-screen mouse-target rendering exceeds the 10-second Miri test budget; native and cargo careful retain modal and non-press interaction coverage"
)]
fn mouse_modal_and_non_press_events_do_not_activate_background_rows() {
    use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
    let mut app = App::offline("click-test.seismograph".into());
    app.screen = Screen::Offline {
        path: "click-test.seismograph".into(),
        tab: MonitorTab::Runtime,
        snapshot: Some(representative_capture()),
    };
    let area = Rect::new(0, 0, 180, 60);
    render(&app);
    let (column, row, _) = rendered_target(&app, ListTarget::AsynchronousWorkers);
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Down(MouseButton::Right),
    ] {
        app.handle_mouse(mouse_event(kind, column, row), area);
    }
    assert_eq!(app.runtime_view.focus, RuntimeWorkersFocus::Asynchronous);
    app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    assert_eq!(app.runtime_view.focus, RuntimeWorkersFocus::Asynchronous);
    app.recording_configuration_popup = None;
    app.capture_started_at = Some(Instant::now());
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    assert_eq!(app.runtime_view.focus, RuntimeWorkersFocus::Asynchronous);
    app.capture_started_at = None;
    if let Screen::Offline {
        snapshot: Some(snapshot), ..
    } = &mut app.screen
    {
        snapshot.filter_index = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default())
            .unwrap()
            .filter_index;
    }
    app.handle_key(KeyCode::Char('F'));
    assert!(app.filters.popup.is_some());
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    assert_eq!(app.runtime_view.focus, RuntimeWorkersFocus::Asynchronous);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "rendering every live and offline tab exceeds the 10-second Miri test budget; native and cargo careful retain the full renderer-equivalence matrix"
)]
#[cfg_attr(coverage_nightly, coverage(off))] // The fixture's impossible screen mismatch is not product behavior.
fn offline_tabs_reuse_the_live_snapshot_renderers() {
    for tab in [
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
        let mut app = App::new();
        app.screen = Screen::Connected {
            descriptor: descriptor(),
            recording: RecordingConfiguration::default(),
            tab,
            snapshot: Some(representative_capture()),
        };
        let live = render(&app);
        let Screen::Connected { snapshot, .. } = app.screen else {
            unreachable!()
        };
        app.screen = Screen::Offline {
            path: "blob capture.seismograph".into(),
            tab,
            snapshot,
        };
        let offline = render(&app);
        assert!(!live.contains(&format!("{:<18}: ", "Monitor version")), "{tab:?}");
        assert!(!live.contains(&format!("{:<18}: ", "Server version")), "{tab:?}");
        assert!(!offline.contains(&format!("{:<18}: ", "Monitor version")), "{tab:?}");
        assert!(!offline.contains(&format!("{:<18}: ", "Server version")), "{tab:?}");
        // Only the tab border and footer differ; compare every content row.
        assert_eq!(
            offline.lines().skip(4).take(56).collect::<Vec<_>>(),
            live.lines().skip(4).take(56).collect::<Vec<_>>(),
            "{tab:?}"
        );
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn offline_loading_errors_and_info_are_not_live_process_data() {
    let mut app = App::offline("blob capture.seismograph".into());
    insta::assert_snapshot!("ui_offline_info_loading", render(&app));
    if let Screen::Offline { tab, .. } = &mut app.screen {
        *tab = MonitorTab::Heaps;
    }
    insta::assert_snapshot!("ui_offline_heaps_loading", render(&app));
    if let Screen::Offline { tab, .. } = &mut app.screen {
        *tab = MonitorTab::Info;
    }
    app.snapshot_error = Some("invalid snapshot test error".into());
    insta::assert_snapshot!("ui_offline_info_error", render(&app));
    app.snapshot_error = None;
    app.finish_offline_load(representative_capture());
    insta::assert_snapshot!("ui_offline_info_loaded", render(&app));

    let mut capture = representative_capture();
    capture.heap_error = Some("allocator source was not recorded".into());
    app.finish_offline_load(capture);
    insta::assert_snapshot!("ui_offline_info_heap_error", render(&app));
}

#[test]
fn snapshot_time_does_not_invent_missing_capture_metadata() {
    let mut capture = representative_capture();
    let now = capture.captured_instant.unwrap();
    capture.captured_at = None;
    capture.captured_instant = None;
    let timezone_error =
        Err(Timestamp::try_from(std::time::SystemTime::try_from(Timestamp::MAX).unwrap() + Duration::from_secs(1)).unwrap_err());
    assert_eq!(snapshot_time_at(&capture, now, timezone_error), "capture time not recorded");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn live_info_shows_class_rates_and_graphical_threads_without_capturing_events() {
    use crossterm::event::{MouseButton, MouseEventKind};
    use seismograph_protocol::message::{EventClassCounts, RecorderActivity, ThreadRecorderStatistics};

    for (width, height) in [(180, 60), (80, 24)] {
        let mut app = App::new();
        app.screen = Screen::Connected {
            descriptor: descriptor(),
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Info,
            snapshot: None,
        };
        let start = Instant::now();
        for step in [1, 2] {
            app.live_activity.record(
                RecorderActivity {
                    session_id: 1,
                    class_events: EventClassCounts {
                        allocations: step * 5,
                        runtime_tasks: step * 9,
                        ..EventClassCounts::default()
                    },
                    threads: (1..=3)
                        .map(|thread_id| ThreadRecorderStatistics {
                            thread_id,
                            name: format!("live-worker-{thread_id}"),
                            total_events: step * 16,
                            retained_events: step * 16,
                            event_capacity: 64,
                            ..ThreadRecorderStatistics::default()
                        })
                        .collect(),
                    ..RecorderActivity::default()
                },
                start + Duration::from_secs(step),
            );
        }
        let area = Rect::new(0, 0, width, height);
        insta::assert_snapshot!(format!("ui_live_info_{width}x{height}"), render_sized(&app, width, height));
        let target = (0..height)
            .find_map(|y| (0..width).find_map(|x| (app.panels.rows.at(area, x, y) == Some((ListTarget::InfoThreads, 1))).then_some((x, y))))
            .unwrap();
        app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), target.0, target.1), area);
        assert_eq!(app.info_thread_selected, 1);
        app.handle_mouse(mouse_event(MouseEventKind::ScrollDown, target.0, target.1), area);
        assert_eq!(app.info_thread_selected, 2);
        if (width, height) == (80, 24) {
            insta::assert_snapshot!("ui_live_info_80x24_after_click_scroll", render_sized(&app, width, height));
        }
        assert!(matches!(app.screen, Screen::Connected { snapshot: None, .. }));
    }
}

fn render_frame_sized(width: u16, height: u16, draw: impl FnOnce(&mut ratatui::Frame<'_>)) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(draw).unwrap();
    buffer_text(&terminal)
}

fn render_frame(draw: impl FnOnce(&mut ratatui::Frame<'_>)) -> String {
    render_frame_sized(180, 60, draw)
}

fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|span| span.content.as_ref()).collect()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the terminal-size and tab matrix performs repeated full-buffer rendering beyond the 10-second Miri budget; native and cargo careful retain every layout boundary"
)]
fn resized_panels_render_on_small_terminals() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    let mut app = App::offline("capture.seismograph".into());
    app.finish_offline_load(representative_capture());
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
        if let Screen::Offline { tab: selected, .. } = &mut app.screen {
            *selected = tab;
        }
        for (width, height) in [(100, 40), (80, 24), (35, 12), (12, 5)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let terminal_area = Rect::new(0, 0, width, height);
            let [body, ..] = app.screen_areas(terminal_area);
            let [_, content] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(body);
            let second = app.panels.arrange(tab, content).areas[1];
            let (column, row) = if matches!(tab, MonitorTab::Threads | MonitorTab::Io | MonitorTab::Cache | MonitorTab::Hotspots) {
                (second.x, second.y.saturating_add(1))
            } else {
                (second.x.saturating_add(1), second.y)
            };
            for (kind, column, row) in [
                (MouseEventKind::Down(MouseButton::Left), column, row),
                (MouseEventKind::Drag(MouseButton::Left), width * 3 / 4, height * 3 / 4),
            ] {
                app.handle_mouse(
                    MouseEvent {
                        kind,
                        column,
                        row,
                        modifiers: KeyModifiers::NONE,
                    },
                    terminal_area,
                );
            }
            terminal.draw(|frame| app.draw(frame)).unwrap();
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn medium_width_io_and_cache_keep_their_diagnostic_columns() {
    let mut app = App::offline("capture.seismograph".into());
    app.finish_offline_load(representative_capture());
    for (tab, name) in [
        (MonitorTab::Io, "ui_medium_io_100x30"),
        (MonitorTab::Cache, "ui_medium_cache_100x30"),
    ] {
        if let Screen::Offline { tab: selected, .. } = &mut app.screen {
            *selected = tab;
        }
        insta::assert_snapshot!(name, render_sized(&app, 100, 30));
    }
}

#[test]
fn snapshot_age_uses_compact_units() {
    assert_eq!(format_age(Duration::from_secs(125)), "2m ago");

    let mut snapshot = representative_capture();
    let now = snapshot.captured_instant.unwrap() + Duration::from_secs(125);
    for (zone, expected) in [
        (TimeZone::UTC, "00:00:00 (2m ago)"),
        (TimeZone::fixed(jiff::tz::offset(9)), "09:00:00 (2m ago)"),
    ] {
        assert_eq!(snapshot_time_at(&snapshot, now, Ok(zone)), expected);
    }
    for (captured_at, expected) in [
        (std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(3_661), "03:01:01 (2m ago)"),
        (std::time::SystemTime::UNIX_EPOCH - Duration::from_secs(3_661), "00:58:59 (2m ago)"),
    ] {
        snapshot.captured_at = Some(captured_at);
        assert_eq!(
            snapshot_time_at(&snapshot, now, Ok(TimeZone::fixed(jiff::tz::Offset::from_hours(2).unwrap()))),
            expected
        );
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "jiff invalid-timezone database lookup exceeds the 10-second Miri test budget; native and cargo careful retain that error path while smaller synthetic timezone-error tests remain eligible under direct Miri runs"
)]
fn snapshot_time_reports_timezone_errors() {
    let snapshot = representative_capture();
    let rendered = snapshot_time_at(&snapshot, snapshot.captured_instant.unwrap(), TimeZone::get("invalid-zone"));

    assert!(rendered.starts_with("capture time unavailable: "));
    assert!(rendered.ends_with(" (0s ago)"));
}

#[test]
fn snapshot_time_reports_conversion_and_timezone_errors() {
    let mut snapshot = representative_capture();
    let now = snapshot.captured_instant.unwrap();
    let out_of_range = std::time::SystemTime::try_from(Timestamp::MAX).unwrap() + Duration::from_secs(1);
    snapshot.captured_at = Some(out_of_range);
    assert!(snapshot_time_at(&snapshot, now, Ok(TimeZone::UTC)).starts_with("capture time unavailable: "));

    snapshot.captured_at = Some(std::time::SystemTime::UNIX_EPOCH);
    let error = Timestamp::try_from(out_of_range).unwrap_err();
    let expected = format!("capture time unavailable: {error} (0s ago)");
    assert_eq!(snapshot_time_at(&snapshot, now, Err(error)), expected);
}

#[test]
fn pure_formatters_cover_boundaries() {
    assert_eq!(
        [
            format_runtime_duration(1),
            format_runtime_duration(1_000),
            format_runtime_duration(1_234),
            format_runtime_duration(1_000_000),
            format_runtime_duration(1_000_000_000),
            format_event_loss(0, 0),
            format_event_loss(1, 3),
            format_hit_rate(7, 16),
            format_age(Duration::from_secs(1)),
            format_age(Duration::from_secs(59)),
            format_age(Duration::from_mins(1)),
            format_age(Duration::from_hours(1)),
            format_count(1_234_567),
            format_bytes(1),
            format_bytes(1_024),
            format_bytes(1_536),
            format_bytes(1_048_576),
            format_bytes(1_073_741_824),
        ],
        [
            "1ns".to_owned(),
            "1.00µs".to_owned(),
            "1.23µs".to_owned(),
            "1.00ms".to_owned(),
            "1.00s".to_owned(),
            "0.0%".to_owned(),
            "33.3%".to_owned(),
            "43.7%".to_owned(),
            "1s ago".to_owned(),
            "59s ago".to_owned(),
            "1m ago".to_owned(),
            "1h ago".to_owned(),
            "1,234,567".to_owned(),
            "1 B".to_owned(),
            "1.00 KiB".to_owned(),
            "1.50 KiB".to_owned(),
            "1.00 MiB".to_owned(),
            "1.00 GiB".to_owned(),
        ]
    );
}

#[test]
fn info_values_keep_the_identifying_tail_within_the_available_width() {
    assert_eq!(fit_tail("short".into(), 5), "short");
    assert_eq!(fit_tail("abcdef".into(), 5), "…cdef");
    assert_eq!(fit_tail("abcdef".into(), 1), "…");
    assert_eq!(fit_tail("abcdef".into(), 0), "");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn runtime_task_search_popup_shows_input_and_errors() {
    let mut app = App::new();
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Runtime,
        snapshot: Some(representative_capture()),
    };
    assert!(!app.handle_key_with_modifiers(crossterm::event::KeyCode::Char('f'), crossterm::event::KeyModifiers::CONTROL));
    assert!(app.task_search_popup.is_none());
    assert_eq!(app.status, "Task ID search is available in Detail after a snapshot is loaded.");
    if let Screen::Connected { tab, .. } = &mut app.screen {
        *tab = MonitorTab::RuntimeTask;
    }
    insta::assert_snapshot!("ui_runtime_task_empty", render(&app));
    app.handle_key_with_modifiers(crossterm::event::KeyCode::Char('f'), crossterm::event::KeyModifiers::CONTROL);
    app.handle_key(crossterm::event::KeyCode::Enter);
    assert_eq!(
        app.task_search_popup.as_ref().unwrap().error.as_deref(),
        Some("Enter a valid numeric task ID.")
    );
    app.handle_key(crossterm::event::KeyCode::Char('4'));
    assert!(app.task_search_popup.as_ref().unwrap().error.is_none());
    app.handle_key(crossterm::event::KeyCode::Char('2'));
    app.handle_key(crossterm::event::KeyCode::Enter);

    let mut terminal = Terminal::new(TestBackend::new(180, 60)).unwrap();
    terminal
        .draw(|frame| app.draw_with_version(frame, |_| "00:00:00 (0s ago)".into(), "98.76.54"))
        .unwrap();
    insta::assert_snapshot!("ui_runtime_task_search_error", buffer_text(&terminal));
    assert_eq!(terminal.backend().buffer()[(64, 28)].fg, Color::Red);
    app.handle_key(crossterm::event::KeyCode::Backspace);
    assert!(app.task_search_popup.as_ref().unwrap().error.is_none());
}

#[test]
fn hotspot_report_is_initialized_only_when_requested() {
    let capture = representative_capture();
    assert!(capture.hotspots.get().is_none());

    let _report = capture.hotspots();

    assert!(capture.hotspots.get().is_some());
}

#[test]
fn labels_and_visual_helpers_cover_empty_and_active_states() {
    assert_eq!(recording_configuration_label(RecordingConfiguration::default()), "off");
    assert_eq!(
        (
            centered_rect(Rect::new(10, 20, 100, 40), 60, 10),
            centered_rect(Rect::new(10, 20, 20, 4), 60, 10),
            line_text(&metric_line("Metric", "42".into())),
            line_text(&recording_policy_line(
                "Policy",
                RecordingPolicy {
                    enabled: true,
                    capture_backtraces: true,
                    sampling_one_in: 8,
                },
            )),
            line_text(&browse_footer("ready")),
            key_span("key").content.into_owned(),
            key_style(),
        ),
        (
            Rect::new(30, 35, 60, 10),
            Rect::new(10, 20, 20, 4),
            format!("{:<18}: 42", "Metric"),
            format!("{:<18}: custom; backtraces on; sample 1/8 (12.5%)", "Policy"),
            " F1 help  ready  ↑/↓ select  Enter connect  r refresh  q quit".to_owned(),
            "key".to_owned(),
            Style::default().fg(KEY_COLOR).add_modifier(Modifier::BOLD),
        )
    );

    let mut mixed = RecordingConfiguration::default();
    mixed.allocations.enabled = true;
    assert_eq!(recording_configuration_label(mixed), "custom");
    mixed.allocations.capture_backtraces = true;
    assert_eq!(recording_configuration_label(mixed), "on");
    mixed.general_events.enabled = true;
    assert_eq!(recording_configuration_label(mixed), "custom");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn browser_capture_and_configuration_popups_render() {
    let (io, control) = seismograph_protocol::io::MonitorIo::new_mocked();
    let mut app = App::with_io(io.clone());
    app.instances.push(super::super::app::Instance {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        server_version: None,
    });
    app.status = "ready".into();
    app.capture_started_at = Some(io.instant());
    app.capture_step = Some(CaptureStep::Decode);
    control.advance_time(Duration::from_millis(500));
    insta::assert_snapshot!("ui_browser_capture_popup", render_sized(&app, 80, 16));
    app.recording_configuration_popup = Some(RecordingConfigurationPopup::new(RecordingConfiguration::default()));
    insta::assert_snapshot!("ui_browser_recording_popup", render_sized(&app, 80, 16));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "snapshot rendering consults the native system timezone through jiff; native and cargo careful retain the selected-clock rendering invariant"
)]
fn capture_progress_and_snapshot_age_use_the_selected_clock() {
    let (io, control) = seismograph_protocol::io::MonitorIo::new_mocked();
    let mut capture = representative_capture();
    capture.captured_at = Some(io.system_time());
    capture.captured_instant = Some(io.instant());
    let mut app = App::with_io(io.clone());
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Info,
        snapshot: Some(capture),
    };
    app.capture_started_at = Some(io.instant());
    app.capture_step = Some(CaptureStep::Decode);
    control.advance_time(Duration::from_secs(5));
    let mut terminal = Terminal::new(TestBackend::new(180, 60)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let rendered = buffer_text(&terminal);
    assert!(rendered.contains("5.0s"));
    assert!(rendered.contains("5s ago"));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn recording_popup_hides_custom_settings_and_restores_them_when_reselected() {
    use crossterm::event::KeyCode;

    let recording = RecordingConfiguration {
        allocations: RecordingPolicy {
            enabled: true,
            capture_backtraces: true,
            sampling_one_in: 8,
        },
        ..Default::default()
    };
    let mut app = App::new();
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording,
        tab: MonitorTab::Info,
        snapshot: None,
    };
    render_sized(&app, 80, 24);
    app.handle_key(KeyCode::Char('c'));
    let render_popup = |app: &App| {
        render_frame_sized(80, 24, |frame| {
            App::draw_recording_configuration_popup(frame, app.recording_configuration_popup.unwrap());
        })
    };
    insta::assert_snapshot!("ui_recording_popup_custom", render_popup(&app));
    app.handle_key(KeyCode::Left);
    insta::assert_snapshot!("ui_recording_popup_on", render_popup(&app));
    app.handle_key(KeyCode::Left);
    insta::assert_snapshot!("ui_recording_popup_off", render_popup(&app));
    app.handle_key(KeyCode::Right);
    app.handle_key(KeyCode::Right);
    insta::assert_snapshot!("ui_recording_popup_custom", render_popup(&app));
}

#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "edge-state rendering is grouped to verify every panel's empty-data fallback coherently"
)]
fn panel_edge_states_render_without_panics() {
    use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind};

    let mut app = App::new();
    app.instances.push(super::super::app::Instance {
        descriptor: MonitorDescriptor {
            instance: None,
            ..descriptor()
        },
        recording: RecordingConfiguration::default(),
        server_version: None,
    });
    insta::assert_snapshot!("ui_edge_browser_without_instance", render_sized(&app, 100, 12));

    let capture = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Allocations,
        snapshot: Some(capture),
    };
    insta::assert_snapshot!("ui_edge_allocations_empty", render_sized(&app, 120, 20));

    let capture = representative_capture();
    app.allocation_view.selected = 0;
    app.allocation_view.stack_filter = AllocationStackFilter::All;
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Allocations,
        snapshot: Some(capture),
    };
    render(&app);
    app.allocation_view.selected = {
        let Screen::Connected {
            snapshot: Some(capture), ..
        } = &app.screen
        else {
            unreachable!()
        };
        capture
            .model()
            .allocations()
            .hotspots()
            .iter()
            .position(|hotspot| hotspot.call_site().stack_id().is_none())
            .unwrap()
    };
    insta::assert_snapshot!("ui_edge_allocations_no_backtraces", render_sized(&app, 120, 20));

    let capture = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Primitives,
        snapshot: Some(capture),
    };
    insta::assert_snapshot!("ui_edge_primitives_empty", render_sized(&app, 120, 20));

    let capture = representative_capture();
    let group = capture
        .model()
        .primitives()
        .families()
        .iter()
        .find(|group| group.kind() == seismograph_model::operations::Family::Arc)
        .unwrap();
    let mut operations = group.operations().iter().collect::<Vec<_>>();
    operations.sort_by(|left, right| {
        right
            .summary()
            .events()
            .cmp(&left.summary().events())
            .then_with(|| left.operation().cmp(&right.operation()))
    });
    app.primitive_view = App::new().primitive_view;
    app.primitive_view.type_sort = super::super::app::PrimitiveTypeSort::Type;
    app.primitive_view.type_descending = false;
    app.primitive_view.operation_selected = operations
        .iter()
        .position(|operation| operation.operation() == seismograph_model::operations::Operation::ArcDrop)
        .unwrap();
    app.primitive_view.stack_filter = AllocationStackFilter::All;
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Primitives,
        snapshot: Some(capture),
    };
    insta::assert_snapshot!("ui_edge_primitives_no_backtraces", render_sized(&app, 120, 20));

    let thread_capture = |events, threads| {
        super::super::snapshot::prepare({
            let mut value = seismograph::snapshot::DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.threads = threads;
                value.events = events;
                value
            };
            value
        })
        .unwrap()
    };
    let capture = thread_capture(
        Vec::new(),
        vec![ThreadLog::new(ThreadId::new(1)).total_events(1).name("metadata only")],
    );
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Threads,
        snapshot: Some(capture),
    };
    insta::assert_snapshot!("ui_edge_threads_metadata_only", render_sized(&app, 120, 24));

    let allocation = runtime_event(
        1,
        1,
        EventKind::Allocation,
        EventPayload::Allocation(
            Allocation::new(
                AllocationId::new(1),
                EventThreadId::new(1),
                HeapId::new(0),
                HeapKind::General,
                Address::new(1),
            )
            .size(8)
            .alignment(8),
        ),
        &[],
    );
    let capture = thread_capture(vec![allocation], Vec::new());
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Threads,
        snapshot: Some(capture),
    };
    insta::assert_snapshot!("ui_edge_threads_no_related_activity", render_sized(&app, 120, 24));

    let payload = |resource_id| {
        EventPayload::Io(
            IoEvent::new(
                IoOperationId::from_raw(1).unwrap(),
                IoResourceId::from_raw(resource_id).unwrap(),
                IoResourceKind::File,
                IoOutcome::Success,
            )
            .requested_bytes(10)
            .completed_bytes(10)
            .buffer_len(10)
            .buffer_span_count(1),
        )
    };
    let io_capture = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                runtime_event(1, 1, EventKind::IoReadStarted, payload(1), &[]),
                runtime_event(1, 2, EventKind::IoReadFinished, payload(2), &[]),
            ];
            value
        };
        value
    })
    .unwrap();
    app.io_view.resource_selected = 1;
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Io,
        snapshot: Some(io_capture),
    };
    insta::assert_snapshot!("ui_edge_io_empty_operations", render_sized(&app, 120, 20));

    let capture = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot::default()).unwrap();
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Cache,
        snapshot: Some(capture),
    };
    insta::assert_snapshot!("ui_edge_cache_empty", render_sized(&app, 120, 20));

    insta::assert_snapshot!(
        "ui_edge_empty_panel_default",
        render_frame_sized(50, 5, |frame| {
            let area = frame.area();
            draw_empty_panel_with_message(frame, area, " Empty ", None);
        })
    );

    assert_eq!(
        line_text(&connected_footer(
            Some(RecordingConfiguration::default()),
            CaptureMode::Stop,
            None,
            ""
        )),
        " F1 help │ A/E/X/R/I/C: ------ [c configure] [F filters] │ Record and stop [s] [d mode] [C clear] │ Tab tabs │ drag borders to resize │ Esc disconnect │ q quit"
    );

    let capture = super::super::snapshot::prepare({
        let mut value = seismograph::snapshot::DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.threads = [(7, "worker"), (8, "background-runtime-worker")]
                .map(|(id, name)| ThreadLog::new(ThreadId::new(id)).total_events(1).name(name))
                .into();
            value.events = [7, 8]
                .map(|id| runtime_event(id, 1, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(1)), &[]))
                .into();
            value
        };
        value
    })
    .unwrap();
    let thread_view = App::new().thread_view;
    let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
    let mouse = MouseRows::default();
    terminal
        .draw(|frame| {
            mouse.begin(frame.area());
            super::super::thread_ui::draw(
                frame,
                &mouse,
                [Rect::default(), Rect::default(), frame.area(), Rect::default(), Rect::default()],
                Some(&capture),
                None,
                thread_view,
            );
        })
        .unwrap();
    insta::assert_snapshot!("ui_thread_participants_self", buffer_text(&terminal));
}

#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the connected-panel snapshots"
)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one coherent fixture exercises every connected panel and focus mode"
)]
fn every_connected_panel_renders_empty_and_representative_data() {
    let mut app = App::new();
    app.activity_samples.push_back(ActivitySample {
        captured_at: Instant::now(),
        events_per_second: 1_234,
        total_events: 5_678,
    });
    app.recorder_statistics = Some(RecorderStatistics {
        thread_count: 2,
        total_events: 10,
        retained_events: 9,
        lost_events: 1,
        event_capacity_per_thread: 65_536,
        allocated_bytes: 4_096,
        recording: RecordingConfiguration::default(),
    });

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
        app.screen = Screen::Connected {
            descriptor: descriptor(),
            recording: RecordingConfiguration::default(),
            tab,
            snapshot: None,
        };
        app.snapshot_error = Some("capture unavailable".into());
        assert!(render(&app).contains("capture unavailable") || tab == MonitorTab::Info);

        app.screen = Screen::Connected {
            descriptor: descriptor(),
            recording: RecordingConfiguration {
                allocations: RecordingPolicy {
                    enabled: true,
                    capture_backtraces: true,
                    ..Default::default()
                },
                general_events: RecordingPolicy {
                    enabled: true,
                    ..Default::default()
                },
                arc_dereferences: RecordingPolicy {
                    enabled: true,
                    ..Default::default()
                },
                runtime_tasks: RecordingPolicy {
                    enabled: true,
                    ..Default::default()
                },
                io: RecordingPolicy {
                    enabled: true,
                    ..Default::default()
                },
                cache: RecordingPolicy {
                    enabled: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            tab,
            snapshot: Some(representative_capture()),
        };
        app.snapshot_error = None;
        let rendered = render(&app);
        if tab == MonitorTab::Info {
            insta::assert_snapshot!("ui_connected_info_activity_chart", rendered);
        } else {
            assert!(!rendered.is_empty());
        }
    }

    app.allocation_view.stack_filter = AllocationStackFilter::All;
    app.allocation_view.stack_scroll = usize::MAX;
    app.screen = Screen::Connected {
        descriptor: descriptor(),
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Allocations,
        snapshot: Some(representative_capture()),
    };
    insta::assert_snapshot!("ui_connected_allocations_all_frames", render_sized(&app, 120, 24));

    for focus in [PrimitiveFocus::Types, PrimitiveFocus::Operations, PrimitiveFocus::Hotspots] {
        app.primitive_view.focus = focus;
        app.primitive_view.primitive_selected = 1;
        app.primitive_view.operation_selected = 1;
        app.primitive_view.stack_filter = AllocationStackFilter::All;
        app.screen = Screen::Connected {
            descriptor: descriptor(),
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Primitives,
            snapshot: Some(representative_capture()),
        };
        let rendered = render_sized(&app, 120, 24);
        if focus == PrimitiveFocus::Hotspots {
            insta::assert_snapshot!("ui_connected_primitives_hotspots_all_frames", rendered);
        }
    }

    for (focused_index, focus) in [
        ThreadFocus::Threads,
        ThreadFocus::Operations,
        ThreadFocus::Participants,
        ThreadFocus::Objects,
    ]
    .into_iter()
    .enumerate()
    {
        app.thread_view.focus = focus;
        app.thread_view.stack_filter = AllocationStackFilter::All;
        app.screen = Screen::Connected {
            descriptor: descriptor(),
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Threads,
            snapshot: Some(representative_capture()),
        };
        let mut terminal = Terminal::new(TestBackend::new(180, 60)).unwrap();
        terminal.draw(|frame| app.draw_with_test_version(frame, "98.76.54")).unwrap();
        let buffer = terminal.backend().buffer();
        let [body, ..] = app.screen_areas(buffer.area);
        let [_, content] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(body);
        let panes = app.panels.arrange(MonitorTab::Threads, content).areas;
        for (index, pane) in panes[..4].iter().enumerate() {
            let expected = if index == focused_index { Color::Cyan } else { Color::DarkGray };
            assert_eq!(buffer[(pane.x, pane.y)].fg, expected, "{focus:?} pane {index}");
        }
    }

    for focus in [RuntimeWorkersFocus::Asynchronous, RuntimeWorkersFocus::Blocking] {
        app.runtime_view.focus = focus;
        app.runtime_view.activity_scroll = usize::MAX;
        app.screen = Screen::Connected {
            descriptor: descriptor(),
            recording: RecordingConfiguration::default(),
            tab: MonitorTab::Runtime,
            snapshot: Some(representative_capture()),
        };
        let rendered = render_sized(&app, 140, 28);
        if focus == RuntimeWorkersFocus::Blocking {
            insta::assert_snapshot!("ui_connected_runtime_blocking_focus", rendered);
        }
    }
}

#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain every connected-tab snapshot"
)]
#[test]
fn connected_tabs_render_representative_snapshots() {
    let mut app = App::new();
    for (tab, name) in [
        (MonitorTab::Info, "info"),
        (MonitorTab::Heaps, "heaps"),
        (MonitorTab::Allocations, "allocations"),
        (MonitorTab::Primitives, "primitives"),
        (MonitorTab::Threads, "threads"),
        (MonitorTab::Runtime, "runtime"),
        (MonitorTab::Io, "io"),
        (MonitorTab::Cache, "cache"),
        (MonitorTab::Hotspots, "hotspots"),
    ] {
        app.screen = Screen::Connected {
            descriptor: descriptor(),
            recording: RecordingConfiguration::default(),
            tab,
            snapshot: Some(representative_capture()),
        };
        let mut terminal = Terminal::new(TestBackend::new(180, 60)).unwrap();
        terminal
            .draw(|frame| app.draw_with_version(frame, |_| "12:34:56 (now)".into(), "98.76.54"))
            .unwrap();
        insta::assert_snapshot!(format!("ui_connected_tab_{name}"), buffer_text(&terminal));
        if tab == MonitorTab::Info {
            let buffer = terminal.backend().buffer();
            let active_tab = buffer[(1, 1)].style();
            let expected = table_ui::selection_style(true).add_modifier(Modifier::BOLD);
            assert_eq!(
                (active_tab.fg, active_tab.bg, active_tab.add_modifier),
                (expected.fg, expected.bg, expected.add_modifier)
            );
            assert_eq!(buffer[(0, 59)].bg, Color::DarkGray);
        }
    }
    assert_eq!(
        info_heading("Connection").spans[0].style,
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "insta snapshots read stored files from disk, which Miri isolation does not provide; native and cargo careful retain the full UI snapshots"
)]
fn clicking_async_worker_opens_busy_periods_and_reveals_executor_cycles() {
    use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
    use seismograph::recorder::event::{EventClock, EventKind, EventPayload, EventTimestamp, Events};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::{Policies, Policy};

    let event = |sequence: u64, ticks: u64, kind: EventKind, v0: u64, v1: u64| {
        let mut event = runtime_event(
            1,
            sequence,
            kind,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).value_0(v0).value_1(v1)),
            &[],
        );
        event.timestamp = EventTimestamp::from_ticks(ticks);
        event
    };
    let mut events = Events::new();
    events.clock = EventClock::ProcessMonotonic;
    events.recording = Policies::new().runtime_tasks(Policy::enabled());
    events.events = vec![
        event(1, 1_000, EventKind::WorkerStarted, 0, 0),
        event(2, 1_100, EventKind::WorkerCycleStarted, 0, 0),
        event(3, 1_350, EventKind::WorkerCycleFinished, 2, 1),
        event(4, 1_400, EventKind::WorkerCycleStarted, 0, 0),
        event(5, 1_800, EventKind::WorkerCycleFinished, 0, 4),
        event(6, 2_000, EventKind::WorkerParked, 0, 0),
        event(7, 5_000, EventKind::WorkerUnparked, 0, 0),
        event(8, 5_200, EventKind::WorkerCycleStarted, 0, 0),
        event(9, 5_900, EventKind::WorkerCycleFinished, 3, 2),
        event(10, 6_000, EventKind::WorkerParked, 0, 0),
    ];
    let mut app = offline_events(MonitorTab::Runtime, events);
    let area = Rect::new(0, 0, 120, 24);
    let render_sized = |app: &App| {
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal.draw(|frame| app.draw_with_test_version(frame, "98.76.54")).unwrap();
        buffer_text(&terminal)
    };
    let find_target = |app: &App, expected: (ListTarget, usize)| {
        (0..area.height)
            .find_map(|y| (0..area.width).find_map(|x| (app.panels.rows.at(area, x, y) == Some(expected)).then_some((x, y))))
            .unwrap()
    };
    render_sized(&app);
    let (column, row) = find_target(&app, (ListTarget::AsynchronousWorkers, 0));
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    render_sized(&app);
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), column, row), area);
    assert!(matches!(
        app.screen,
        Screen::Offline {
            tab: MonitorTab::RuntimeTask,
            ..
        }
    ));
    insta::assert_snapshot!("ui_worker_detail_first_busy_period", render_sized(&app));

    let (period_col, period_row) = find_target(&app, (ListTarget::RuntimeWorkerBusyPeriods, 1));
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), period_col, period_row), area);
    insta::assert_snapshot!("ui_worker_detail_second_busy_period", render_sized(&app));

    app.handle_key(KeyCode::Enter);
    assert_eq!(
        app.runtime_view.detail_mode,
        crate::commands::monitor::app::RuntimeDetailMode::WorkerCycles
    );
    app.handle_key(KeyCode::Backspace);
    assert_eq!(
        app.runtime_view.detail_mode,
        crate::commands::monitor::app::RuntimeDetailMode::Worker
    );

    let (header_col, header_row) = find_target(
        &app,
        (
            ListTarget::RuntimeWorkerBusyPeriodHeader(crate::commands::monitor::app::BusyPeriodSort::AverageCycle),
            0,
        ),
    );
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), header_col, header_row), area);
    assert_eq!(
        (app.runtime_view.busy_period_sort, app.runtime_view.busy_period_descending),
        (crate::commands::monitor::app::BusyPeriodSort::AverageCycle, true)
    );
    insta::assert_snapshot!("ui_worker_detail_sorted_by_avg_cycle", render_sized(&app));

    let [body, ..] = app.screen_areas(area);
    let [_, content] = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).areas(body);
    let before = app.panels.arrange_runtime_worker_detail(content).areas;
    let divider_x = before[2].x;
    let divider_y = before[2].y + 2;
    app.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), divider_x, divider_y), area);
    app.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), divider_x.saturating_add(10), divider_y),
        area,
    );
    app.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), divider_x.saturating_add(10), divider_y),
        area,
    );
    let after = app.panels.arrange_runtime_worker_detail(content).areas;
    assert!(after[1].width > before[1].width);
}

#[test]
fn keyboard_opens_async_worker_detail_and_navigates_busy_periods_and_cycles() {
    use crossterm::event::KeyCode;
    use seismograph::recorder::event::{EventClock, EventKind, EventPayload, EventTimestamp, Events};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::{Policies, Policy};

    let event = |sequence: u64, ticks: u64, kind: EventKind, v0: u64, v1: u64| {
        let mut event = runtime_event(
            1,
            sequence,
            kind,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).value_0(v0).value_1(v1)),
            &[],
        );
        event.timestamp = EventTimestamp::from_ticks(ticks);
        event
    };
    let mut events = Events::new();
    events.clock = EventClock::ProcessMonotonic;
    events.recording = Policies::new().runtime_tasks(Policy::enabled());
    events.events = vec![
        event(1, 1_000, EventKind::WorkerStarted, 0, 0),
        event(2, 1_100, EventKind::WorkerCycleStarted, 0, 0),
        event(3, 1_350, EventKind::WorkerCycleFinished, 2, 1),
        event(4, 2_000, EventKind::WorkerParked, 0, 0),
        event(5, 5_000, EventKind::WorkerUnparked, 0, 0),
        event(6, 5_200, EventKind::WorkerCycleStarted, 0, 0),
        event(7, 5_900, EventKind::WorkerCycleFinished, 3, 2),
        event(8, 6_000, EventKind::WorkerParked, 0, 0),
    ];
    let mut app = offline_events(MonitorTab::Runtime, events);
    app.handle_key(KeyCode::Char('w'));
    assert!(matches!(
        app.screen,
        Screen::Offline {
            tab: MonitorTab::RuntimeTask,
            ..
        }
    ));
    assert_eq!(
        app.runtime_view.detail_mode,
        crate::commands::monitor::app::RuntimeDetailMode::Worker
    );
    app.handle_key(KeyCode::Down);
    assert_eq!(app.runtime_view.busy_period_selected, 1);
    app.handle_key(KeyCode::Enter);
    assert_eq!(
        app.runtime_view.detail_mode,
        crate::commands::monitor::app::RuntimeDetailMode::WorkerCycles
    );
    app.handle_key(KeyCode::Backspace);
    assert_eq!(
        app.runtime_view.detail_mode,
        crate::commands::monitor::app::RuntimeDetailMode::Worker
    );
    app.handle_key(KeyCode::Char(']'));
    app.handle_key(KeyCode::Char('r'));
    assert_eq!(
        (app.runtime_view.busy_period_sort, app.runtime_view.busy_period_descending),
        (crate::commands::monitor::app::BusyPeriodSort::Duration, false)
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "combined popup buffer rendering exceeds the 10-second Miri test budget; native and cargo careful retain background and layout-bound coverage"
)]
fn popups_clear_background_and_respect_layout_bounds() {
    let red_bg = Style::default().bg(Color::Red);

    // 1. Capture popup clears styled background cells inside the dialog.
    let mut terminal = Terminal::new(TestBackend::new(80, 15)).unwrap();
    terminal
        .draw(|frame| {
            frame.render_widget(Block::default().style(red_bg), frame.area());
            App::draw_capture_popup(frame, Duration::from_millis(150), CaptureStep::ALL[0]);
        })
        .unwrap();
    assert_eq!(terminal.backend().buffer()[(0, 0)].bg, Color::Red);
    assert_eq!(terminal.backend().buffer()[(11, 4)].bg, Color::Reset);

    // 2. Recording configuration popup clears styled background, clamps height at 10 (height 8) and 4 (height 3).
    let mut custom_cfg = RecordingConfiguration::default();
    custom_cfg.allocations.enabled = true;
    custom_cfg.general_events.enabled = true;
    custom_cfg.arc_dereferences.enabled = true;
    custom_cfg.runtime_tasks.enabled = true;
    custom_cfg.io.enabled = true;
    custom_cfg.cache.enabled = true;
    let big_popup = RecordingConfigurationPopup::new(custom_cfg);

    let mut tall = Terminal::new(TestBackend::new(80, 10)).unwrap();
    tall.draw(|frame| {
        frame.render_widget(Block::default().style(red_bg), frame.area());
        App::draw_recording_configuration_popup(frame, big_popup);
    })
    .unwrap();
    // height = (10 - 2).min(20).max(3) = 8 -> y = 1..=8; rows 0 and 9 remain red background.
    assert_eq!(tall.backend().buffer()[(10, 0)].bg, Color::Red);
    assert_eq!(tall.backend().buffer()[(10, 1)].bg, Color::Reset);
    assert_eq!(tall.backend().buffer()[(10, 8)].bg, Color::Reset);
    assert_eq!(tall.backend().buffer()[(10, 9)].bg, Color::Red);
    assert_eq!(tall.backend().buffer()[(60, 4)].bg, Color::Reset);

    let mut short = Terminal::new(TestBackend::new(80, 4)).unwrap();
    short
        .draw(|frame| {
            frame.render_widget(Block::default().style(red_bg), frame.area());
            App::draw_recording_configuration_popup(frame, big_popup);
        })
        .unwrap();
    // height = (4 - 2).min(20).max(3) = 3 -> centered y = 0..=2; row 3 remains red background.
    assert_eq!(short.backend().buffer()[(10, 0)].bg, Color::Reset);
    assert_eq!(short.backend().buffer()[(5, 1)].symbol(), ">");
    assert_eq!(short.backend().buffer()[(5, 1)].bg, Color::Cyan);
    assert_eq!(short.backend().buffer()[(10, 2)].bg, Color::Reset);
    assert_eq!(short.backend().buffer()[(10, 3)].bg, Color::Red);

    // 3. Task search popup clears styled background, places input on row 4 / message on row 5,
    // styles default prompt Gray, clamps layout at height 4 (`Min(1)` vs `Min(2)`), and preserves leading spaces (`Wrap { trim: false }`).
    let mut search_term = Terminal::new(TestBackend::new(80, 12)).unwrap();
    search_term
        .draw(|frame| {
            frame.render_widget(Block::default().style(red_bg), frame.area());
            App::draw_task_search_popup(
                frame,
                &super::super::app::TaskSearchPopup {
                    task_id: "42".into(),
                    error: Some("   indented error".into()),
                    allocation_address: false,
                },
            );
        })
        .unwrap();
    let lines = buffer_text(&search_term).lines().map(ToOwned::to_owned).collect::<Vec<_>>();
    assert!(lines[4].contains("Task ID: 42|"), "{}", lines[4]);
    assert!(lines[5].contains("   indented error"), "{}", lines[5]);
    assert_eq!(search_term.backend().buffer()[(50, 6)].bg, Color::Reset);

    search_term
        .draw(|frame| {
            App::draw_task_search_popup(
                frame,
                &super::super::app::TaskSearchPopup {
                    task_id: "42".into(),
                    error: None,
                    allocation_address: false,
                },
            );
        })
        .unwrap();
    let default_text = buffer_text(&search_term);
    assert!(default_text.contains("Enter a retained numeric task ID."), "{default_text}");
    assert_eq!(search_term.backend().buffer()[(14, 4)].fg, Color::Gray);

    let mut short_search = Terminal::new(TestBackend::new(60, 4)).unwrap();
    short_search
        .draw(|frame| {
            App::draw_task_search_popup(
                frame,
                &super::super::app::TaskSearchPopup {
                    task_id: "42".into(),
                    error: None,
                    allocation_address: false,
                },
            );
        })
        .unwrap();
    let short_search_text = buffer_text(&short_search);
    assert!(short_search_text.contains("Task ID: 42|"), "{short_search_text}");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "the combined multi-panel rendering breadth exceeds the 10-second Miri test budget; native and cargo careful retain the full render matrix while smaller formatter tests remain eligible under direct Miri runs"
)]
fn info_wrapping_footer_and_activity_chart_cover_edge_values() {
    // 1. Info views preserve leading spaces on wrapped continuation lines (`Wrap { trim: false }`).
    let mut offline = App::offline("capture.seismograph".into());
    offline.snapshot_error = Some("aaaaaaaaaaaaaaaaaaaa   offline".into());
    let offline_text = render_sized(&offline, 42, 30);
    assert!(offline_text.lines().any(|line| line.contains("│  offline")), "{offline_text}");

    let mut connected_unknown = App::new();
    let mut desc = descriptor();
    desc.name = "aaaaaaaaaaaaaaaaaaaa   connected".into();
    connected_unknown.screen = Screen::Connected {
        descriptor: desc,
        recording: RecordingConfiguration::default(),
        tab: MonitorTab::Info,
        snapshot: None,
    };
    connected_unknown.recording_unknown = true;
    let unknown_text = render_sized(&connected_unknown, 84, 30);
    assert!(unknown_text.lines().any(|line| line.contains("│  connected")), "{unknown_text}");

    connected_unknown.recording_unknown = false;
    let known_text = render_sized(&connected_unknown, 84, 30);
    assert!(known_text.lines().any(|line| line.contains("│  connected")), "{known_text}");

    // 2. Footer age boundaries (59s, 60s, 3599s, 3600s) and sampling custom label.
    assert_eq!(format_age(Duration::from_secs(59)), "59s ago");
    assert_eq!(format_age(Duration::from_mins(1)), "1m ago");
    assert_eq!(format_age(Duration::from_secs(3599)), "59m ago");
    assert_eq!(format_age(Duration::from_hours(1)), "1h ago");

    let sampling_cfg = RecordingConfiguration {
        allocations: RecordingPolicy {
            enabled: true,
            capture_backtraces: true,
            sampling_one_in: 2,
        },
        ..RecordingConfiguration::default()
    };
    assert_eq!(recording_configuration_label(sampling_cfg), "custom");

    // 3. Aggregate activity chart: zero sample (y upper bound 1.0 + lower bound 0.0), 2 samples (max_x = 1.0, y label = max), 3 samples (max_x = 2.0).
    let now = Instant::now();
    let render_chart = |values: &[(u64, u64)]| {
        let samples = values
            .iter()
            .enumerate()
            .map(|(i, &(rate, total))| ActivitySample {
                captured_at: now + Duration::from_secs(u64::try_from(i).unwrap()),
                events_per_second: rate,
                total_events: total,
            })
            .collect::<VecDeque<_>>();
        let mut term = Terminal::new(TestBackend::new(60, 10)).unwrap();
        term.draw(|frame| draw_activity(frame, frame.area(), &samples)).unwrap();
        buffer_text(&term)
    };
    let zero_chart = render_chart(&[(0, 0)]);
    let zero_rows = zero_chart.lines().skip(1).collect::<Vec<_>>();
    assert!(zero_rows[0].contains("0 events/s · 0 total"), "{zero_chart}");
    // With y bounds [0.0, 1.0], (0.0, 0.0) renders a Braille dot on the bottom plot row.
    assert!(
        zero_rows[1..9]
            .iter()
            .any(|row| row.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c))),
        "{zero_chart}"
    );

    let two_chart = render_chart(&[(0, 0), (50, 50)]);
    let two_rows = two_chart.lines().skip(1).collect::<Vec<_>>();
    // Row 1 carries the y-axis maximum label "50" (not min "0").
    assert!(two_rows[1].contains("50"), "{}", two_rows[1]);
    // With max_x = 1.0, point (1.0, 50.0) reaches the rightmost half of row 1.
    let right_half = two_rows[1].chars().skip(35).collect::<String>();
    assert!(right_half.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)), "{two_chart}");
    // With lower y bound 0.0 (not 1.0), point (0.0, 0.0) is plotted near the bottom-left.
    assert!(
        two_rows[7..9]
            .iter()
            .any(|row| row.chars().take(15).any(|c| ('\u{2801}'..='\u{28ff}').contains(&c))),
        "{two_chart}"
    );

    let three_chart = render_chart(&[(0, 0), (25, 25), (100, 125)]);
    let three_rows = three_chart.lines().skip(1).collect::<Vec<_>>();
    assert!(three_rows[1].contains("100"), "{}", three_rows[1]);
    // With max_x = 2.0 (not 1.0), point (2.0, 100.0) reaches the top row on the right.
    assert!(
        three_rows[1].chars().skip(40).any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)),
        "{three_chart}"
    );
    // And point (1.0, 25.0) is in the middle horizontally, not at the right edge.
    assert!(
        three_rows[5..8]
            .iter()
            .any(|row| row.chars().skip(20).take(20).any(|c| ('\u{2801}'..='\u{28ff}').contains(&c))),
        "{three_chart}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "repeated runtime panel rendering exceeds the 10-second Miri test budget; native and cargo careful retain the keyboard sort matrix"
)]
fn runtime_keyboard_sort_cycles_visible_columns_and_clears_click_trackers() {
    use crossterm::event::KeyCode;

    use super::super::app::{RuntimeSectionFocus, RuntimeTaskRowSort, RuntimeTaskTypeSort, RuntimeWorkerSort, RuntimeWorkersFocus};

    let mut app = App::offline("compact-sort.seismograph".into());
    app.screen = Screen::Offline {
        path: "compact-sort.seismograph".into(),
        tab: MonitorTab::Runtime,
        snapshot: Some(representative_capture()),
    };

    // Compact 80x30 layout renders 4 async worker columns: Thread, Polls, Avg delay, Max delay.
    render_sized(&app, 80, 30);
    assert_eq!(
        app.panels.rows.runtime_worker_sorts(RuntimeWorkersFocus::Asynchronous),
        [
            RuntimeWorkerSort::ThreadId,
            RuntimeWorkerSort::Polls,
            RuntimeWorkerSort::AveragePollDelay,
            RuntimeWorkerSort::MaximumPollDelay,
        ]
    );
    assert!(app.panels.rows.runtime_worker_sorts(RuntimeWorkersFocus::Blocking).is_empty());

    let click_time = Instant::now();
    app.last_runtime_worker_click = Some((0, click_time));
    app.last_runtime_task_click = Some((0, click_time));
    app.handle_key(KeyCode::Down);
    assert_eq!(app.last_runtime_worker_click, Some((0, click_time)));
    assert_eq!(app.last_runtime_task_click, Some((0, click_time)));

    app.handle_key(KeyCode::Char('}'));
    assert_eq!(app.runtime_view.asynchronous_worker_sort, RuntimeWorkerSort::Polls);
    assert_eq!((app.last_runtime_worker_click, app.last_runtime_task_click), (None, None));

    app.last_runtime_worker_click = Some((0, click_time));
    app.last_runtime_task_click = Some((0, click_time));
    app.handle_key(KeyCode::Char('{'));
    assert_eq!(app.runtime_view.asynchronous_worker_sort, RuntimeWorkerSort::ThreadId);
    assert_eq!((app.last_runtime_worker_click, app.last_runtime_task_click), (None, None));

    app.last_runtime_worker_click = Some((0, click_time));
    app.last_runtime_task_click = Some((0, click_time));
    app.handle_key(KeyCode::Char('r'));
    assert_eq!((app.last_runtime_worker_click, app.last_runtime_task_click), (None, None));

    // Compact async TaskTypes hides Avg delay, Max delay, and Avg poll, cycling straight from Polls to Max poll.
    assert!(app.panels.rows.runtime_task_type_sorts(RuntimeWorkersFocus::Blocking).is_empty());
    app.runtime_view.section = RuntimeSectionFocus::TaskTypes;
    app.runtime_view.task_type_sort = RuntimeTaskTypeSort::PollsOrRuns;
    app.handle_key(KeyCode::Char('}'));
    assert_eq!(app.runtime_view.task_type_sort, RuntimeTaskTypeSort::MaximumDuration);

    // Compact GroupTasks cycles only the rendered task columns; switching to Blocking before redraw falls back to blocking sorts.
    app.runtime_view.section = RuntimeSectionFocus::GroupTasks;
    assert_eq!(
        app.panels.rows.runtime_task_sorts(RuntimeWorkersFocus::Asynchronous),
        [
            RuntimeTaskRowSort::Task,
            RuntimeTaskRowSort::State,
            RuntimeTaskRowSort::Operations,
            RuntimeTaskRowSort::Polls,
            RuntimeTaskRowSort::MaximumPoll,
        ]
    );
    assert!(app.panels.rows.runtime_task_sorts(RuntimeWorkersFocus::Blocking).is_empty());
    app.panels.rows.begin(Rect::new(0, 0, 40, 10));
    app.panels.rows.register_item(
        Rect::new(0, 0, 8, 1),
        ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Asynchronous, RuntimeWorkerSort::ThreadId),
        0,
    );
    for (col, sort) in [
        (0, RuntimeTaskRowSort::Task),
        (10, RuntimeTaskRowSort::State),
        (20, RuntimeTaskRowSort::Operations),
    ] {
        app.panels
            .rows
            .register_item(Rect::new(col, 2, 8, 1), ListTarget::RuntimeTaskHeader(sort), 0);
    }
    app.runtime_view.task_sort = RuntimeTaskRowSort::Operations;
    app.handle_key(KeyCode::Char('}'));
    assert_eq!(app.runtime_view.task_sort, RuntimeTaskRowSort::Task);

    render_sized(&app, 80, 30);
    app.runtime_view.task_sort = RuntimeTaskRowSort::Operations;
    app.handle_key(KeyCode::Char('}'));
    assert_eq!(app.runtime_view.task_sort, RuntimeTaskRowSort::Polls);
    app.runtime_view.focus = RuntimeWorkersFocus::Blocking;
    app.runtime_view.task_sort = RuntimeTaskRowSort::Operations;
    app.handle_key(KeyCode::Char('}'));
    assert_eq!(app.runtime_view.task_sort, RuntimeTaskRowSort::Queue);

    // Compact Blocking Workers hides State/Canceled/Panicked/Parks/Unparks/Avg columns and cycles rendered blocking columns.
    app.runtime_view.section = RuntimeSectionFocus::Workers;
    render_sized(&app, 80, 30);
    app.runtime_view.blocking_worker_sort = RuntimeWorkerSort::ThreadId;
    app.handle_key(KeyCode::Char('}'));
    assert_eq!(app.runtime_view.blocking_worker_sort, RuntimeWorkerSort::Runs);
}
