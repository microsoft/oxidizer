// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::SystemTime;

use super::super::data::MemoryTier;
use super::*;

#[test]
fn gamma_survivor_sampling_percentage_uses_precision_for_each_scale() {
    for (sampling, expected) in [
        (0, "100%"),
        (1, "100%"),
        (3, "33.3%"),
        (9, "11.1%"),
        (11, "9.09%"),
        (99, "1.01%"),
        (101, "0.99%"),
        (123, "0.813%"),
        (143, "0.699%"),
        (999, "0.1%"),
        (1001, "0.0999%"),
        (1234, "0.081%"),
        (9999, "0.01%"),
        (10001, "0.009999%"),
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
}

#[test]
fn gamma_survivor_top_level_keys_respect_read_only_and_pending_capture() {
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
fn gamma_survivor_nested_navigation_resets_only_dependent_selection() {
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

fn populated_navigation_fixture() -> (crate::allocator_view::Snapshot, CapturedSnapshot) {
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph_rallocator::callers::{Callers, CallersFields, EventFields};
    let decoded = seismograph::snapshot::DecodedSnapshot {
        capture_duration_nanos: 0,
        sources: Vec::new(),
        symbols: Vec::new(),
        events: Events {
            events: (1..=4)
                .map(|id| Event {
                    thread_id: ThreadId::new(id),
                    sequence: EventSequence::new(1),
                    timestamp: EventTimestamp::from_ticks(id),
                    kind: EventKind::ArcDeref,
                    payload: EventPayload::Object(ObjectId::new(42)),
                    call_stack: vec![Address::new(id)],
                })
                .collect(),
            ..Events::default()
        },
    };
    let mut source = crate::allocator_view::Snapshot::event_only();
    source.callers = Some(Callers::from_fields(CallersFields {
        session_id: 1,
        total_events: 4,
        lost_events: 0,
        threads: Vec::new(),
        thread_names: Vec::new(),
        events: (1..=4)
            .map(|id| {
                seismograph_rallocator::callers::Event::from_fields(EventFields {
                    thread_log_id: 1,
                    event_thread_id: 1,
                    sequence: id,
                    allocation_id: id,
                    kind: if id <= 2 {
                        seismograph_rallocator::callers::EventKind::Allocated
                    } else {
                        seismograph_rallocator::callers::EventKind::Deallocated
                    },
                    heap_id: 1,
                    heap_kind: seismograph_rallocator::callers::HeapKind::General,
                    freed_after_heap_release: false,
                    address: id,
                    size: if id == 2 { 64 } else { 16 },
                    align: 8,
                    call_stack: vec![id],
                })
            })
            .collect(),
    }));
    let index = std::sync::Arc::new(super::super::filter_index::FilterIndex::new(
        decoded,
        Some(source.clone()),
        None,
        Vec::new(),
        std::collections::HashSet::new(),
    ));
    let capture = *index.capture();
    (source, capture)
}

fn recorded_navigation_capture(source: &crate::allocator_view::Snapshot) -> Box<CapturedSnapshot> {
    super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
        events: seismograph::recorder::event::Events {
            events: source
                .callers
                .as_ref()
                .unwrap()
                .events
                .iter()
                .map(|event| {
                    use seismograph::recorder::{alloc, event as raw, thread};
                    raw::Event {
                        thread_id: thread::ThreadId::new(event.thread_log_id),
                        sequence: raw::EventSequence::new(event.sequence),
                        timestamp: raw::EventTimestamp::from_ticks(event.sequence),
                        kind: if event.kind == seismograph_rallocator::callers::EventKind::Allocated {
                            raw::EventKind::Allocation
                        } else {
                            raw::EventKind::Deallocation
                        },
                        payload: raw::EventPayload::Allocation(alloc::Allocation {
                            allocation_id: alloc::AllocationId::new(event.allocation_id),
                            event_thread_id: alloc::EventThreadId::new(event.event_thread_id),
                            heap_id: alloc::HeapId::new(event.heap_id),
                            heap_kind: alloc::HeapKind::General,
                            freed_after_heap_release: false,
                            address: raw::Address::new(event.address),
                            size: event.size,
                            alignment: event.align,
                        }),
                        call_stack: event.call_stack.iter().copied().map(raw::Address::new).collect(),
                    }
                })
                .collect(),
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn gamma_survivor_populated_navigation_counts_rows_and_clears_dependent_state() {
    let (source, capture) = populated_navigation_fixture();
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
    assert_eq!(
        (
            capture.allocations().unwrap().records.len(),
            capture.allocations().unwrap().hotspots.len()
        ),
        (4, 2)
    );
    let allocation_capture = recorded_navigation_capture(&source);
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
fn gamma_survivor_populated_thread_and_heap_navigation_counts_and_resets() {
    let (_source, capture) = populated_navigation_fixture();
    let operation_index = capture.threads().threads[0]
        .operations
        .iter()
        .position(|operation| operation.events > 0)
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
                    capture.threads().threads[0].operations.len().saturating_sub(1).min(1)
                );
            }
            _ => unreachable!(),
        }
    }
    let native = crate::mimalloc_view::fixture::source(&crate::native_view::fixture::snapshot().into());
    let capture = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
        sources: vec![native],
        ..Default::default()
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
    configuration.runtime_tasks.capture_backtraces = true;
    configuration.io.enabled = true;
    configuration.io.capture_backtraces = true;
    configuration.io.sampling_one_in = 4;
    configuration.cache.enabled = true;
    configuration.cache.capture_backtraces = true;
    configuration.cache.sampling_one_in = 10;
    configuration.event_capacity_per_thread = 1_024;

    let popup = RecordingConfigurationPopup::new(configuration);
    assert_eq!(RecordingConfigurationField::RuntimeTaskBacktraces.value(popup), "on");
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
            ("Runtime tasks", "on".into()),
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
    heap.focus = HeapFocus::Hotspots;
    heap.bucket_selected = 3;
    heap.hotspot_selected = 4;
    heap.stack_scroll = 5;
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
fn next_tab_wraps_to_info() {
    assert_eq!(MonitorTab::Cache.next(), MonitorTab::Info);
}

#[test]
fn previous_tab_wraps_to_cache() {
    assert_eq!(MonitorTab::Info.previous(), MonitorTab::Cache);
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
            popup.draft.allocations.capture_backtraces,
            popup.configuration().allocations,
        ),
        (
            RecordingMode::On,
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
fn sampling_percentages_remain_readable_across_the_picker_range() {
    assert_eq!(
        (
            format_sampling_percentage(1),
            format_sampling_percentage(20),
            format_sampling_percentage(100),
            format_sampling_percentage(1_000),
            format_sampling_percentage(10_000),
            format_sampling_percentage(65_536),
        ),
        (
            "100%".into(),
            "5%".into(),
            "1%".into(),
            "0.1%".into(),
            "0.01%".into(),
            "0.001526%".into()
        )
    );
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
        assert!(handle_runtime_task_key(KeyCode::PageDown, &mut view, None));
    }

    assert_eq!(view.activity_scroll, 15);
    assert!(handle_runtime_task_key(KeyCode::Char('t'), &mut view, None));
    assert_eq!(view.detail_mode, RuntimeDetailMode::Group);
    assert_eq!(view.group_histogram, GroupHistogram::Secondary);
    assert_eq!(view.activity_scroll, 15);
    assert!(!handle_runtime_task_key(KeyCode::Char('e'), &mut view, None));
    assert!(handle_runtime_task_key(KeyCode::PageUp, &mut view, None));
    assert_eq!(view.activity_scroll, 10);
    assert!(handle_runtime_key(KeyCode::PageDown, &mut view, None));
    assert_eq!(view.activity_scroll, 15);
    assert!(handle_runtime_key(KeyCode::Up, &mut view, None));
    assert_eq!(view.activity_scroll, 0);
    view.detail_mode = RuntimeDetailMode::Task;
    view.focus = RuntimeWorkersFocus::Blocking;
    assert!(!handle_runtime_key(KeyCode::Char('t'), &mut view, None));
}

#[test]
fn io_keyboard_navigation_uses_the_visible_resource_order() {
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
    use seismograph::recorder::thread::ThreadId;

    let index = std::sync::Arc::new(super::super::filter_index::FilterIndex::new(
        seismograph::snapshot::DecodedSnapshot {
            events: Events {
                events: [(1, 1, 1), (2, 2, 10), (3, 2, 10), (4, 2, 10)]
                    .map(|(operation, resource, bytes)| Event {
                        thread_id: ThreadId::new(1),
                        sequence: EventSequence::new(operation),
                        timestamp: EventTimestamp::from_ticks(operation),
                        kind: EventKind::IoReadFinished,
                        payload: EventPayload::Io(IoEvent {
                            operation_id: IoOperationId::from_raw(operation).unwrap(),
                            resource_id: IoResourceId::from_raw(resource).unwrap(),
                            buffer_id: None,
                            requested_bytes: bytes,
                            completed_bytes: bytes,
                            buffer_len: bytes,
                            buffer_span_count: 1,
                            resource_kind: IoResourceKind::File,
                            outcome: IoOutcome::Success,
                        }),
                        call_stack: vec![],
                    })
                    .into(),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
        None,
        vec![],
        std::collections::HashSet::default(),
    ));
    let mut app = App::offline("io-fixture.seismograph".into());
    app.finish_offline_load(index.capture());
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
            app.heap_view.tier,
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
                MemoryTier::Small,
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
                MemoryTier::Small,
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
                MemoryTier::Small,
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
                MemoryTier::Small,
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
                MemoryTier::Small,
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
                MemoryTier::Small,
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
                MemoryTier::Small,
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
                MemoryTier::Small,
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
    browse.refresh_with(|| Ok(Discovery::default()), |_descriptor| Ok(RecorderUpdate::default()));
    let browse_state = (browse.next_refresh() > before, browse.discovery_receiver.is_some());

    let mut connected = connected_app(MonitorTab::Info);
    connected.refresh_with(|| Ok(Discovery::default()), |_descriptor| Ok(RecorderUpdate::default()));
    let connected_state = (connected.statistics_receiver.is_some(), connected.discovery_receiver.is_none());

    assert_eq!((browse_state, connected_state), ((true, true), (true, true)));
    assert_eq!(
        [
            workers_are_idle(false, false, false),
            workers_are_idle(true, false, false),
            workers_are_idle(false, true, false),
            workers_are_idle(false, false, true),
            workers_are_idle(true, true, false),
            workers_are_idle(true, false, true),
            workers_are_idle(false, true, true),
            workers_are_idle(true, true, true),
        ],
        [true, false, false, false, false, false, false, false]
    );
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
fn connected_capture_key_starts_background_capture() {
    let mut app = connected_app(MonitorTab::Info);

    app.handle_key(KeyCode::Char('s'));

    assert!(app.capture_receiver.is_some());
}

#[test]
fn allocation_sort_key_moves_to_next_column() {
    let mut view = AllocationViewState::new();
    handle_allocation_key(KeyCode::Char(']'), &mut view, None);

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
}

#[test]
fn allocation_filter_key_shows_all_frames() {
    let mut view = AllocationViewState::new();
    handle_allocation_key(KeyCode::Char('f'), &mut view, None);

    assert_eq!(view.stack_filter, AllocationStackFilter::All);
}

#[test]
fn allocation_keys_cover_navigation_sorting_and_scroll() {
    let mut view = AllocationViewState::new();
    let (source, _) = populated_navigation_fixture();
    let capture = recorded_navigation_capture(&source);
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
fn activity_rate_uses_event_delta_over_elapsed_time() {
    assert_eq!(activity_rate(1_000, 2_500, Duration::from_millis(500)), 3_000);
}

#[test]
fn activity_rate_handles_zero_time_counter_reset_and_overflow() {
    assert_eq!(
        (
            activity_rate(10, 20, Duration::from_nanos(1)),
            activity_rate(20, 10, Duration::from_secs(1)),
            activity_rate(0, u64::MAX, Duration::from_millis(1)),
        ),
        (0, 0, u64::MAX)
    );
}

#[test]
fn first_activity_observation_only_establishes_the_baseline() {
    let mut app = App::new();
    app.record_activity(recorder_statistics_with_total(10));

    assert_eq!(app.activity_samples, VecDeque::new());
}

#[test]
fn zero_activity_after_the_baseline_is_retained() {
    let mut app = App::new();
    app.record_activity(recorder_statistics_with_total(10));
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
    let mut app = connected_app(MonitorTab::Info);
    assert!(connected_snapshot_ptr(&Screen::Browse).is_none());
    let snapshot_before = connected_snapshot_ptr(&app.screen).unwrap();
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.record_activity(RecorderStatistics {
        total_events: 100,
        ..Default::default()
    });
    app.record_activity(RecorderStatistics {
        total_events: 110,
        ..Default::default()
    });
    let (sender, receiver) = unbounded();
    app.capture_receiver = Some(receiver);
    sender
        .send(CaptureMessage::Recording(Ok(RecordingConfiguration::default())))
        .unwrap();
    sender.send(CaptureMessage::Cleared(Ok(()))).unwrap();
    app.poll_snapshot_capture();
    let snapshot_after = connected_snapshot_ptr(&app.screen).unwrap();
    assert_eq!(snapshot_before, snapshot_after);
    assert!(app.status.contains("Server buffers cleared"));
    assert!(app.activity_samples.is_empty());
    assert!(app.recorder_statistics.is_none());
    assert!(app.activity_observed_at.is_none());
    assert!(app.capture_receiver.is_none());
    assert!(app.capture_started_at.is_none());
}

#[test]
fn stale_capture_and_clear_completions_cannot_mutate_a_new_connection() {
    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.connection_generation += 1;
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

#[test]
fn failed_reconciliation_marks_state_unknown_without_claiming_deallocation() {
    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.reconcile_recording(Err("connection lost".into()));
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

    thread::scope(|scope| {
        let worker = scope.spawn(|| capture_connected_snapshot(&io, &descriptor, CaptureMode::Stop, &sender));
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

        assert_eq!(error, "monitor rejected the request: source failed after recorder cleanup");
        assert!(matches!(
            receiver.try_recv().unwrap(),
            CaptureMessage::Progress(CaptureStep::Capture)
        ));
        assert!(matches!(receiver.try_recv().unwrap(), CaptureMessage::Recording(Ok(configuration))
                if configuration == RecordingConfiguration::default()));
        assert!(receiver.try_recv().err().unwrap().is_empty());
    });
}

#[test]
fn live_capture_prepares_a_queryable_model_and_preserves_capture_time_and_saved_bytes() {
    use seismograph_protocol::message::{Request, Response};
    use seismograph_protocol::monitor::MonitorEndpoint;
    use seismograph_protocol::transport::Listener;
    use seismograph_protocol::{read_request, write_response};

    let payload = crate::mimalloc_view::fixture::snapshot();
    let source = crate::mimalloc_view::fixture::source(&payload);
    let bytes = crate::mimalloc_view::fixture::container(std::slice::from_ref(&source));
    let (io, control) = MonitorIo::new_mocked();
    control.advance_time(Duration::from_secs(3));
    let captured_at = io.system_time();
    let captured_instant = io.instant();
    let directory = seismograph_protocol::discovery::Directory::current(&io).unwrap();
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
    let listener = Listener::bind(&io, &descriptor).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (sender, _receiver) = unbounded();

    let outcome = thread::scope(|scope| {
        let worker = scope.spawn(|| capture_connected_snapshot(&io, &descriptor, CaptureMode::Continue, &sender));
        let mut stream = loop {
            match listener.accept() {
                Ok(stream) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(!worker.is_finished(), "capture returned before requesting the snapshot");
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
        assert_eq!(
            read_request(&mut stream).unwrap(),
            (2, Request::CaptureSnapshot(SnapshotOptions::default())),
        );
        write_response(&mut stream, 2, &Response::Snapshot(bytes.clone())).unwrap();
        worker.join().unwrap().unwrap()
    });

    assert_eq!(
        (outcome.snapshot.captured_at, outcome.snapshot.captured_instant),
        (Some(captured_at), Some(captured_instant)),
    );
    assert_eq!(outcome.snapshot.test.mimalloc.as_deref(), Some(&payload));
    assert!(outcome.snapshot.heap_error.is_none());
    assert_eq!(outcome.snapshot.model_view().capture().sources()[0].data, source.data);
    assert_eq!(
        control.file_bytes(&std::path::Path::new(".").join(format!("model-{process_id}-3000000000.seismograph"))),
        Some(bytes),
    );
}

#[test]
fn successful_snapshot_capture_resets_views_and_installs_snapshot() {
    let mut app = connected_app(MonitorTab::Info);
    app.capture_instance_id = connected_fields(&app.screen).map(|fields| fields.0);
    app.heap_view.focus = HeapFocus::Hotspots;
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
        super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
            sources,
            ..Default::default()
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

    let (sender, receiver) = unbounded();
    sender.send(Ok(Discovery::default())).unwrap();
    app.discovery_receiver = Some(receiver);
    assert!(app.poll_discovery());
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
            connected_fields(&app.screen).map(|(_, recording, _, _)| recording.io.enabled),
            app.recorder_statistics.map(|statistics| statistics.event_capacity_per_thread),
        ),
        (Some(true), Some(128))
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
}

#[test]
fn recording_configuration_apply_starts_a_worker() {
    let mut app = connected_app(MonitorTab::Info);
    let mut configuration = RecordingConfiguration::default();
    configuration.io.enabled = true;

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
    let (statistics_sender, statistics_receiver) = unbounded();
    statistics_sender.send(Ok(recorder_update_with_total(10))).unwrap();
    app.statistics_receiver = Some(statistics_receiver);
    let (_sender, receiver) = unbounded();
    app.finish_start_recording_configuration(receiver, Ok(()));

    app.refresh_with(|| panic!("connected discovery"), |_| panic!("read during write"));
    app.poll_recorder_statistics();

    assert_eq!((app.statistics_receiver.is_none(), app.recorder_statistics), (true, None));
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
fn on_preset_enables_backtraces_without_sampling() {
    let mut configuration = RecordingConfiguration::default();
    configuration.allocations.enabled = true;
    configuration.allocations.capture_backtraces = true;
    configuration.allocations.sampling_one_in = 8;
    let mut popup = RecordingConfigurationPopup::new(configuration);
    RecordingConfigurationField::AllocationRecording.adjust(&mut popup, -1);

    assert_eq!(
        (
            RecordingConfigurationField::AllocationRecording.value(popup),
            popup.configuration().allocations,
        ),
        (
            "on".to_owned(),
            seismograph_protocol::message::RecordingPolicy {
                enabled: true,
                capture_backtraces: true,
                sampling_one_in: 1,
            },
        )
    );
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
fn primitive_enter_and_backspace_move_between_levels() {
    let mut view = PrimitiveViewState::new();
    handle_primitive_key(KeyCode::Enter, &mut view, None);
    handle_primitive_key(KeyCode::Enter, &mut view, None);
    handle_primitive_key(KeyCode::Backspace, &mut view, None);

    assert_eq!(view.focus, PrimitiveFocus::Operations);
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
        KeyCode::Char('f'),
        KeyCode::Backspace,
        KeyCode::Backspace,
    ] {
        assert!(handle_primitive_key(key, &mut view, None));
    }
    assert!(!handle_primitive_key(KeyCode::Backspace, &mut view, None));
    assert!(!handle_primitive_key(KeyCode::Char('x'), &mut view, None));
    assert!(!view.hotspot_descending);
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
fn runtime_keys_cover_stable_panel_navigation() {
    let mut view = RuntimeViewState::new();
    assert!(handle_runtime_key(KeyCode::Char('b'), &mut view, None));
    assert_eq!(view.focus, RuntimeWorkersFocus::Blocking);
    assert!(handle_runtime_key(KeyCode::Enter, &mut view, None));
    assert_eq!(view.section, RuntimeSectionFocus::TaskTypes);
    assert!(handle_runtime_key(KeyCode::Enter, &mut view, None));
    assert_eq!(view.section, RuntimeSectionFocus::GroupTasks);
    assert!(handle_runtime_key(KeyCode::Backspace, &mut view, None));
    assert_eq!(view.section, RuntimeSectionFocus::TaskTypes);
    assert!(!handle_runtime_key(KeyCode::Char('x'), &mut view, None));

    let original = RuntimeViewState::new();
    let mut unchanged = original;
    assert!(!handle_runtime_key(KeyCode::Tab, &mut unchanged, None));
    assert_eq!(unchanged, original);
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
    let mut app = connected_app(MonitorTab::Info);

    app.handle_key(KeyCode::Char('C'));

    assert!(app.clear_in_progress);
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
fn thread_enter_and_backspace_move_between_levels() {
    let mut view = ThreadViewState::new();
    handle_thread_key(KeyCode::Enter, &mut view, None);
    handle_thread_key(KeyCode::Enter, &mut view, None);
    handle_thread_key(KeyCode::Enter, &mut view, None);
    handle_thread_key(KeyCode::Backspace, &mut view, None);

    assert_eq!(view.focus, ThreadFocus::Participants);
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
        KeyCode::Backspace,
        KeyCode::Backspace,
    ] {
        assert!(handle_thread_key(key, &mut view, None));
    }
    assert!(!handle_thread_key(KeyCode::Backspace, &mut view, None));
    assert!(!handle_thread_key(KeyCode::Char('x'), &mut view, None));
}

#[test]
fn progress_reporting_succeeds_and_reports_closed_receiver() {
    let (sender, receiver) = unbounded();
    report_capture_step(&sender, CaptureStep::Save).unwrap();
    assert!(matches!(receiver.try_recv().unwrap(), CaptureMessage::Progress(CaptureStep::Save)));
    drop(receiver);
    assert_eq!(
        report_capture_step(&sender, CaptureStep::Save),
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
        let decoded = seismograph::snapshot::DecodedSnapshot {
            sources: vec![seismograph::snapshot::SourceSnapshot {
                id,
                name: "not-used-for-identification".into(),
                schema_version: if id == seismograph_runtime::snapshot::source::ID {
                    seismograph_runtime::snapshot::source::SCHEMA_VERSION
                } else {
                    seismograph_rallocator::snapshot::SCHEMA_VERSION
                },
                data: Vec::new(),
            }],
            ..Default::default()
        };
        let result = super::super::snapshot::prepare(decoded);
        assert_eq!(
            result.err().map(|error| error.split(':').next().unwrap().to_owned()),
            expected.map(str::to_owned),
        );
    }
}

#[test]
fn offline_initial_status_reports_loading_before_a_snapshot_arrives() {
    let app = App::offline(PathBuf::from("capture.seismograph"));

    assert_eq!(app.status, "Loading snapshot…");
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
        app.refresh_with(|| panic!("offline discovery"), |_| panic!("offline statistics"));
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
    assert!(super::super::task_events_model_ui::handle_key(
        KeyCode::Char(']'),
        &mut events,
        &capture
    ));
    assert!(super::super::task_events_model_ui::handle_key(
        KeyCode::Char('r'),
        &mut events,
        &capture
    ));
    events.focus = TaskEventsFocus::Occurrences;
    assert!(super::super::task_events_model_ui::handle_key(
        KeyCode::Char(']'),
        &mut events,
        &capture
    ));
    assert!(super::super::task_events_model_ui::handle_key(
        KeyCode::Char('r'),
        &mut events,
        &capture
    ));
}
