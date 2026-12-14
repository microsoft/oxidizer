// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::{AssertUnwindSafe, catch_unwind};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
use seismograph::recorder::thread::ThreadId;
use seismograph::snapshot::{DecodedSnapshot, Symbol};
use seismograph_model::operations::{Family, Operation};

use super::super::test_ui::buffer_text;
use super::*;

fn view() -> PrimitiveViewState {
    PrimitiveViewState {
        focus: PrimitiveFocus::Types,
        primitive_selected: 0,
        type_sort: PrimitiveTypeSort::Type,
        type_descending: false,
        operation_selected: 0,
        hotspot_selected: 0,
        hotspot_sort: PrimitiveHotspotSort::Events,
        hotspot_descending: false,
        stack_scroll: 0,
        sort: PrimitiveSort::Events,
        descending: false,
        stack_filter: AllocationStackFilter::Application,
    }
}

fn event(thread: u64, sequence: u64, kind: EventKind, object: u64, stack: &[u64]) -> Event {
    Event::new(
        ThreadId::new(thread),
        EventSequence::new(sequence),
        kind,
        EventPayload::Object(ObjectId::new(object)),
    )
    .timestamp(EventTimestamp::from_ticks(sequence))
    .call_stack(stack.iter().copied().map(Address::new).collect())
}

fn prepare(events: Vec<Event>, symbols: Vec<Symbol>) -> Box<CapturedSnapshot> {
    super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = u64::try_from(events.len()).unwrap();
            value.events = events;
            value
        };
        value.symbols = symbols;
        value
    })
    .unwrap()
}

fn snapshot() -> Box<CapturedSnapshot> {
    prepare(
        vec![
            event(1, 1, EventKind::MutexAccess, 7, &[0x1000, 0x2000]),
            event(2, 2, EventKind::MutexContention, 7, &[0x1000, 0x2000]),
            event(3, 3, EventKind::MutexContention, 8, &[]),
        ],
        vec![
            {
                let mut value = Symbol::new(Address::new(0x1000));
                value.name = Some("app::lock".into());
                value.filename = Some("src/worker.rs".into());
                value.line = Some(12);
                value.column = Some(3);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x2000));
                value.name = Some("std::sync::Mutex::lock".into());
                value.filename = Some("library/std/src/sync.rs".into());
                value.line = Some(20);
                value
            },
        ],
    )
}

fn sorting_snapshot() -> Box<CapturedSnapshot> {
    prepare(
        vec![
            event(1, 1, EventKind::ArcCreate, 1, &[0x1000]),
            event(1, 2, EventKind::MutexAccess, 2, &[0x1000]),
            event(1, 3, EventKind::MutexAccess, 3, &[0x1000]),
            event(1, 4, EventKind::MutexAccess, 4, &[0x1000]),
            event(2, 5, EventKind::MutexRelease, 2, &[0x1000]),
            event(3, 6, EventKind::MutexRelease, 3, &[0x1000]),
            event(1, 7, EventKind::NotifyAccess, 5, &[0x1000]),
            event(1, 8, EventKind::NotifyAccess, 6, &[0x1000]),
        ],
        vec![{
            let mut value = Symbol::new(Address::new(0x1000));
            value.name = Some("app::primitive".into());
            value.filename = Some("src/primitive.rs".into());
            value.line = Some(10);
            value
        }],
    )
}

fn stack_snapshot() -> Box<CapturedSnapshot> {
    prepare(
        vec![
            event(
                1,
                1,
                EventKind::MutexContention,
                7,
                &[0x3000, 0x1000, 0x1100, 0x1200, 0x1300, 0x2000],
            ),
            event(
                2,
                2,
                EventKind::MutexContention,
                8,
                &[0x3000, 0x1000, 0x1100, 0x1200, 0x1300, 0x2000],
            ),
            event(3, 3, EventKind::MutexContention, 9, &[0x4000]),
        ],
        vec![
            {
                let mut value = Symbol::new(Address::new(0x3000));
                value.name = Some("performables::instrument".into());
                value.filename = Some("src/instrument.rs".into());
                value.line = Some(1);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x1000));
                value.name = Some("app::first".into());
                value.filename = Some("src/alpha.rs".into());
                value.line = Some(10);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x1100));
                value.name = Some("app::second".into());
                value.filename = Some("src/alpha.rs".into());
                value.line = Some(20);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x1200));
                value.name = Some("app::third".into());
                value.filename = Some("src/alpha.rs".into());
                value.line = Some(30);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x1300));
                value.name = Some("app::fourth".into());
                value.filename = Some("src/alpha.rs".into());
                value.line = Some(40);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x2000));
                value.name = Some("std::sync::Mutex::lock".into());
                value.filename = Some("library/std/src/sync.rs".into());
                value.line = Some(50);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x4000));
                value.name = Some("app::other".into());
                value.filename = Some("src/zeta.rs".into());
                value.line = Some(60);
                value
            },
        ],
    )
}

const AREAS: [Rect; 4] = [
    Rect::new(0, 0, 100, 4),
    Rect::new(0, 4, 100, 4),
    Rect::new(0, 8, 100, 4),
    Rect::new(0, 12, 100, 4),
];
const TYPE_SORTS: [PrimitiveTypeSort; 4] = [
    PrimitiveTypeSort::Type,
    PrimitiveTypeSort::Events,
    PrimitiveTypeSort::Objects,
    PrimitiveTypeSort::Contentions,
];
const OPERATION_SORTS: [PrimitiveSort; 4] = [
    PrimitiveSort::Events,
    PrimitiveSort::Objects,
    PrimitiveSort::Threads,
    PrimitiveSort::Hotspots,
];

/// Draws into a terminal that exactly covers the visible panels.
fn draw_terminal(
    areas: [Rect; 4],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    state: PrimitiveViewState,
) -> Terminal<TestBackend> {
    let bounds = areas.iter().fold(Rect::ZERO, |bounds, area| bounds.union(*area));
    let mut terminal = Terminal::new(TestBackend::new(bounds.width, bounds.height)).unwrap();
    terminal
        .draw(|frame| draw(frame, &MouseRows::default(), areas, snapshot, unavailable, state))
        .unwrap();
    terminal
}

fn render(areas: [Rect; 4], snapshot: Option<&CapturedSnapshot>, unavailable: Option<&str>, state: PrimitiveViewState) -> String {
    buffer_text(&draw_terminal(areas, snapshot, unavailable, state))
}

fn mutex_operation(snapshot: &CapturedSnapshot, operation: Operation) -> &primitives::OperationGroup {
    snapshot
        .model()
        .primitives()
        .families()
        .iter()
        .find(|family| family.kind() == Family::Mutex)
        .unwrap()
        .operations()
        .iter()
        .find(|candidate| candidate.operation() == operation)
        .unwrap()
}

#[test]
fn primitive_type_sort_keys_and_comparator_cover_every_visible_column() {
    for sort in TYPE_SORTS {
        let state = PrimitiveViewState { type_sort: sort, ..view() };
        assert_eq!(TYPE_COLUMNS[type_sort(state)].target, ListTarget::PrimitiveTypeHeader(sort));
    }

    let row = |index, label, events, objects, contentions| TypeRow {
        index,
        label,
        events,
        objects,
        contentions,
    };
    let left = row(0, "Arc", 1, 2, 3);
    let cases = [
        row(0, "Mutex", 1, 2, 3),
        row(0, "Arc", 2, 2, 3),
        row(0, "Arc", 1, 3, 3),
        row(0, "Arc", 1, 2, 4),
    ];
    for (sort, right) in TYPE_SORTS.into_iter().zip(cases) {
        for (type_descending, expected) in [(false, Ordering::Less), (true, Ordering::Greater)] {
            let state = PrimitiveViewState {
                type_sort: sort,
                type_descending,
                ..view()
            };
            assert_eq!(
                compare_types(&left, &right, state),
                expected,
                "{sort:?} descending={type_descending}"
            );
        }
    }

    // Ties use labels, except contention ties, which prefer more events first.
    let state = |type_sort| PrimitiveViewState { type_sort, ..view() };
    assert_eq!(
        compare_types(
            &row(0, "Arc", 1, 2, 0),
            &row(1, "Mutex", 2, 2, 0),
            state(PrimitiveTypeSort::Objects)
        ),
        Ordering::Less
    );
    assert_eq!(
        compare_types(
            &row(0, "Arc", 1, 1, 1),
            &row(1, "Mutex", 2, 1, 1),
            state(PrimitiveTypeSort::Contentions)
        ),
        Ordering::Greater
    );
}

#[test]
fn primitive_operation_and_hotspot_sorts_cover_every_visible_column() {
    for sort in OPERATION_SORTS {
        let state = PrimitiveViewState { sort, ..view() };
        assert_eq!(
            OPERATION_COLUMNS[operation_sort(state)].target,
            ListTarget::PrimitiveOperationHeader(sort)
        );
    }

    let operation = |index, events, objects, threads, hotspots, contention| OperationRow {
        index,
        label: "operation",
        events,
        objects,
        threads,
        hotspots,
        contention,
    };
    let left = operation(0, 1, 2, 3, 4, false);
    assert_eq!(
        compare_operations(&left, &operation(1, 9, 9, 9, 9, true), view()),
        Ordering::Greater
    );
    for (sort, right) in OPERATION_SORTS.into_iter().zip([
        operation(1, 2, 2, 3, 4, false),
        operation(1, 1, 3, 3, 4, false),
        operation(1, 1, 2, 4, 4, false),
        operation(1, 1, 2, 3, 5, false),
    ]) {
        assert_eq!(
            compare_operations(&left, &right, PrimitiveViewState { sort, ..view() }),
            Ordering::Less,
            "{sort:?}"
        );
    }

    let first = HotspotRow {
        call_site: CallSite::unknown(),
        events: 1,
        location: "a.rs".into(),
    };
    let second = HotspotRow {
        call_site: CallSite::unknown(),
        events: 2,
        location: "b.rs".into(),
    };
    for hotspot_sort in [PrimitiveHotspotSort::Events, PrimitiveHotspotSort::Location] {
        assert_eq!(
            compare_hotspots(&first, &second, PrimitiveViewState { hotspot_sort, ..view() }),
            Ordering::Less,
            "{hotspot_sort:?}"
        );
    }
}

#[test]
fn primitive_columns_format_every_metric() {
    let type_row = TypeRow {
        index: 0,
        label: "Mutex",
        events: 12,
        objects: 3,
        contentions: 4,
    };
    assert_eq!(
        TYPE_COLUMNS.iter().map(|column| (column.format)(&type_row)).collect::<Vec<_>>(),
        ["Mutex", "12", "3", "4"]
    );
    let operation = OperationRow {
        index: 0,
        label: "Mutex contention",
        events: 5,
        objects: 2,
        threads: 3,
        hotspots: 4,
        contention: true,
    };
    assert_eq!(
        OPERATION_COLUMNS
            .iter()
            .map(|column| (column.format)(&operation))
            .collect::<Vec<_>>(),
        ["Mutex contention", "5", "2", "3", "4"]
    );
    assert_eq!(hotspot_columns(10)[1].width, 0);
    assert_eq!(hotspot_columns(40)[1].width, 25);
}

#[test]
fn primitive_hotspot_location_header_sorts_and_registers_its_mouse_target() {
    let snapshot = snapshot();
    let areas = [
        Rect::new(0, 0, 40, 5),
        Rect::new(0, 5, 60, 5),
        Rect::new(0, 10, 80, 5),
        Rect::new(0, 15, 50, 5),
    ];
    let state = PrimitiveViewState {
        hotspot_sort: PrimitiveHotspotSort::Location,
        ..view()
    };
    let frame_area = Rect::new(0, 0, 80, 20);
    let mouse = MouseRows::default();
    mouse.begin(frame_area);
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal
        .draw(|frame| draw(frame, &mouse, areas, Some(&snapshot), None, state))
        .unwrap();

    insta::assert_snapshot!("primitive_hotspots_sorted_by_location", buffer_text(&terminal));
    for x in [14, 78] {
        assert_eq!(
            mouse.at(frame_area, x, 11),
            Some((ListTarget::PrimitiveHotspotHeader(PrimitiveHotspotSort::Location), 0))
        );
    }
}

#[test]
fn primitive_totals_distinguish_levels_and_empty_or_poisoned_queries() {
    let snapshot = sorting_snapshot();
    let mut state = view();
    assert_eq!(total(&snapshot, state), 3);
    state.focus = PrimitiveFocus::Operations;
    state.primitive_selected = 1;
    assert_eq!(total(&snapshot, state), 2);
    state.focus = PrimitiveFocus::Hotspots;
    assert_eq!(total(&snapshot, state), 1);

    let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
    assert_eq!(total(&empty, state), 0);

    let poisoned = sorting_snapshot();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _guard = poisoned.ui.primitives.lock().unwrap();
        panic!("poison primitive total cache");
    }));
    assert!(result.is_err());
    assert_eq!(total(&poisoned, state), 0);
}

#[test]
fn primitive_query_caches_refresh_after_family_and_sort_changes() {
    let snapshot = sorting_snapshot();
    let areas = [Rect::new(0, 0, 100, 6), Rect::new(0, 6, 100, 5), Rect::ZERO, Rect::ZERO];
    let mut state = view();
    insta::assert_snapshot!("primitive_types_sorted_by_type", render(areas, Some(&snapshot), None, state));

    state.type_sort = PrimitiveTypeSort::Events;
    insta::assert_snapshot!("primitive_types_sorted_by_events", render(areas, Some(&snapshot), None, state));

    // Mutex is the last type when sorted by events.
    state.primitive_selected = 2;
    insta::assert_snapshot!(
        "primitive_mutex_operations_sorted_by_events",
        render(areas, Some(&snapshot), None, state)
    );

    state.sort = PrimitiveSort::Threads;
    insta::assert_snapshot!(
        "primitive_mutex_operations_sorted_by_threads",
        render(areas, Some(&snapshot), None, state)
    );
}

#[test]
fn primitive_stack_selection_distinguishes_allocation_filters_and_errors() {
    let mut snapshot = stack_snapshot();
    let stack_id = mutex_operation(&snapshot, Operation::MutexContention)
        .hotspots()
        .iter()
        .find(|hotspot| hotspot.events() == 2)
        .and_then(|hotspot| hotspot.call_site().stack_id())
        .unwrap();

    let primitive = selected_frames(&snapshot, Some(&stack_id), false).unwrap();
    assert_eq!(
        primitive.application,
        [
            "app::first (alpha.rs:10)",
            "app::second (alpha.rs:20)",
            "app::third (alpha.rs:30)",
            "app::fourth (alpha.rs:40)",
        ]
    );
    assert_eq!(primitive.complete.len(), 6);
    let allocation = selected_frames(&snapshot, Some(&stack_id), true).unwrap();
    assert_eq!(allocation.application[0], "performables::instrument (instrument.rs:1)");
    assert_eq!(allocation.application.len(), 5);
    let stack_site = CallSite::from_stack(stack_id.clone());
    assert_eq!(
        first_call_site_location(&snapshot, &stack_site, AllocationStackFilter::Application, false),
        "app::first (alpha.rs:10)"
    );
    assert_eq!(
        first_call_site_location(&snapshot, &stack_site, AllocationStackFilter::All, false),
        "performables::instrument (instrument.rs:1)"
    );
    assert_eq!(
        first_call_site_location(
            &snapshot,
            &CallSite::from_location(seismograph::Location::new("src/call.rs", 5, 1)),
            AllocationStackFilter::Application,
            false,
        ),
        "src/call.rs:5:1"
    );
    assert_eq!(
        first_call_site_location(&snapshot, &CallSite::unknown(), AllocationStackFilter::Application, false),
        "not captured"
    );

    snapshot.filter_index = None;
    let Err(error) = selected_frames(&snapshot, Some(&stack_id), false) else {
        panic!("a snapshot without a filter index must reject stack formatting");
    };
    assert_eq!(error, "This snapshot has no capture model.");
    assert_eq!(
        first_call_site_location(&snapshot, &stack_site, AllocationStackFilter::Application, false),
        "No application frames after filtering"
    );
}

#[test]
fn primitive_rendering_exposes_hierarchy_stack_and_totals() {
    let snapshot = snapshot();
    let areas = [
        Rect::new(0, 0, 100, 5),
        Rect::new(0, 5, 100, 5),
        Rect::new(0, 10, 100, 5),
        Rect::new(0, 15, 100, 7),
    ];
    let mut state = PrimitiveViewState {
        type_sort: PrimitiveTypeSort::Contentions,
        type_descending: true,
        sort: PrimitiveSort::Events,
        descending: true,
        ..view()
    };
    insta::assert_snapshot!("primitive_hierarchy_and_stack", render(areas, Some(&snapshot), None, state));
    assert_eq!(total(&snapshot, state), 1);
    state.focus = PrimitiveFocus::Operations;
    assert_eq!(total(&snapshot, state), 2);
    state.focus = PrimitiveFocus::Hotspots;
    assert_eq!(total(&snapshot, state), 2);
}

#[test]
fn primitive_rendering_handles_mixed_panel_visibility_and_empty_models() {
    let snapshot = snapshot();
    let panel = |index: u16| Rect::new(0, index * 5, 100, 5);
    for (name, areas) in [
        ("without_types", [Rect::ZERO, panel(0), panel(1), panel(2)]),
        ("without_operations", [panel(0), Rect::ZERO, panel(1), panel(2)]),
        ("without_hotspots", [panel(0), panel(1), Rect::ZERO, panel(2)]),
        ("types_only", [panel(0), Rect::ZERO, Rect::ZERO, Rect::ZERO]),
        ("types_and_operations", [panel(0), panel(1), Rect::ZERO, Rect::ZERO]),
        ("without_stack", [panel(0), panel(1), panel(2), Rect::ZERO]),
    ] {
        insta::assert_snapshot!(format!("primitive_layout_{name}"), render(areas, Some(&snapshot), None, view()));
    }

    let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
    let terminal = draw_terminal(AREAS, Some(&empty), None, view());
    insta::assert_snapshot!("primitive_empty", buffer_text(&terminal));
    for area in &AREAS[1..] {
        assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
    }
}

#[test]
fn primitive_focus_and_contention_styles_follow_the_selected_panel() {
    let snapshot = snapshot();
    let areas = [0, 5, 10, 15].map(|y| Rect::new(0, y, 100, 5));
    for (focus, focused_border) in [
        (PrimitiveFocus::Types, 0),
        (PrimitiveFocus::Operations, 5),
        (PrimitiveFocus::Hotspots, 10),
    ] {
        let terminal = draw_terminal(areas, Some(&snapshot), None, PrimitiveViewState { focus, ..view() });
        for y in [0, 5, 10] {
            let expected = if y == focused_border { Color::Cyan } else { Color::DarkGray };
            assert_eq!(
                terminal.backend().buffer()[(0, y)].style().fg,
                Some(expected),
                "{focus:?} border at row {y}"
            );
        }
    }

    let terminal = draw_terminal(
        areas,
        Some(&snapshot),
        None,
        PrimitiveViewState {
            focus: PrimitiveFocus::Hotspots,
            ..view()
        },
    );
    let buffer = terminal.backend().buffer();
    assert_ne!(buffer[(1, 2)].style().fg, Some(Color::Yellow));
    assert_eq!(buffer[(51, 2)].style().fg, Some(Color::Yellow));
    assert_eq!(buffer[(1, 7)].style().fg, Some(Color::Yellow));
    assert_ne!(buffer[(1, 8)].style().fg, Some(Color::Yellow));
}

#[test]
fn primitive_rendering_reports_cache_poisoning_without_panicking() {
    let snapshot = snapshot();
    let poisoned = catch_unwind(AssertUnwindSafe(|| {
        let _guard = snapshot.ui.primitives.lock().unwrap();
        panic!("poison primitive query cache");
    }));
    assert!(poisoned.is_err());
    insta::assert_snapshot!("primitive_poisoned_cache", render(AREAS, Some(&snapshot), None, view()));
}

#[test]
fn primitive_rendering_propagates_stack_errors_to_all_panels() {
    let mut snapshot = snapshot();
    snapshot.filter_index = None;
    assert_eq!(
        render(AREAS, Some(&snapshot), None, view())
            .matches("This snapshot has no capture model.")
            .count(),
        4
    );
}

#[test]
fn primitive_stack_rendering_scrolls_and_invalidates_cached_hotspots() {
    let snapshot = stack_snapshot();
    let operation = mutex_operation(&snapshot, Operation::MutexContention);
    let rows = operation
        .hotspots()
        .iter()
        .map(|hotspot| {
            let call_site = hotspot.call_site().clone();
            let location = first_call_site_location(&snapshot, &call_site, AllocationStackFilter::Application, false);
            HotspotRow {
                call_site,
                events: hotspot.events(),
                location,
            }
        })
        .collect::<Vec<_>>();
    let long = rows.iter().find(|row| row.events == 2).unwrap();
    let short = rows.iter().find(|row| row.events == 1).unwrap();
    let area = Rect::new(0, 0, 80, 4);
    let mut cached = None;
    let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
    for (selected, stack_scroll, name) in [
        (long, 1, "primitive_stack_scroll_1"),
        (long, 2, "primitive_stack_scroll_2"),
        (short, 0, "primitive_stack_changed_hotspot"),
    ] {
        let state = PrimitiveViewState { stack_scroll, ..view() };
        terminal
            .draw(|frame| draw_stack(frame, area, &snapshot, &mut cached, Some(selected), state).unwrap())
            .unwrap();
        insta::assert_snapshot!(name, buffer_text(&terminal));
    }
    // Verify scroll clamps to all_lines.len() - (area.height - 2), keeping the last frame visible.
    terminal
        .draw(|frame| {
            draw_stack(
                frame,
                area,
                &snapshot,
                &mut cached,
                Some(long),
                PrimitiveViewState {
                    stack_scroll: usize::MAX,
                    ..view()
                },
            )
            .unwrap();
        })
        .unwrap();
    let bottom = buffer_text(&terminal);
    assert!(bottom.contains("app::third (alpha.rs:30)"), "{bottom}");
    assert!(bottom.contains("app::fourth (alpha.rs:40)"), "{bottom}");
}

#[test]
fn primitive_stack_rendering_handles_missing_selection_and_capture_model() {
    let mut snapshot = stack_snapshot();
    let area = Rect::new(0, 0, 80, 4);
    let mut cached = None;
    let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
    terminal
        .draw(|frame| draw_stack(frame, area, &snapshot, &mut cached, None, view()).unwrap())
        .unwrap();
    insta::assert_snapshot!("primitive_stack_without_selection", buffer_text(&terminal));
    assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::DarkGray));

    let hotspot = mutex_operation(&snapshot, Operation::MutexContention)
        .hotspots()
        .iter()
        .find_map(|hotspot| {
            hotspot.call_site().stack_id().map(|stack_id| HotspotRow {
                call_site: CallSite::from_stack(stack_id),
                events: hotspot.events(),
                location: String::new(),
            })
        })
        .unwrap();
    snapshot.filter_index = None;
    let mut result = None;
    terminal
        .draw(|frame| {
            result = Some(draw_stack(frame, area, &snapshot, &mut cached, Some(&hotspot), view()));
        })
        .unwrap();
    assert_eq!(result.unwrap().unwrap_err(), "This snapshot has no capture model.");
}

#[test]
fn primitive_unavailable_and_empty_selection_messages_fill_each_panel() {
    let areas = [0, 4, 8, 12].map(|y| Rect::new(0, y, 80, 4));
    insta::assert_snapshot!("primitive_unavailable", render(areas, None, Some("capture failed"), view()));
    let terminal = draw_terminal(areas, None, None, view());
    insta::assert_snapshot!("primitive_without_snapshot", buffer_text(&terminal));
    for area in areas {
        assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
    }
}

#[test]
fn primitive_hotspots_group_and_display_recorded_locations_without_backtraces() {
    let mut decoded = DecodedSnapshot::new();
    decoded.events = Events::new().total_events(3).events(vec![
        event(1, 1, EventKind::MutexContention, 10, &[]).location(seismograph::Location::new("src/lock_a.rs", 10, 5)),
        event(1, 2, EventKind::MutexContention, 10, &[]).location(seismograph::Location::new("src/lock_a.rs", 10, 5)),
        event(2, 1, EventKind::MutexContention, 20, &[]).location(seismograph::Location::new("src/lock_b.rs", 20, 9)),
    ]);
    let snapshot = super::super::snapshot::prepare(decoded).unwrap();
    let areas = [
        Rect::new(0, 0, 100, 5),
        Rect::new(0, 5, 100, 5),
        Rect::new(0, 10, 100, 6),
        Rect::new(0, 16, 100, 6),
    ];
    let rendered = render(
        areas,
        Some(&snapshot),
        None,
        PrimitiveViewState {
            hotspot_descending: true,
            ..view()
        },
    );
    insta::assert_snapshot!("primitive_hotspots_recorded_locations", rendered);
}

#[test]
fn primitive_hotspots_preserve_tail_for_long_shared_prefix_locations() {
    let long_stack_symbol = "very_long_crate::deeply::nested::module::handler_name (handler.rs:77)";
    let mut decoded = DecodedSnapshot::new();
    decoded.events = Events::new().total_events(4).events(vec![
        event(1, 1, EventKind::MutexContention, 10, &[]).location(seismograph::Location::new(
            "crates/my_service/src/handlers/orders/checkout.rs",
            42,
            9,
        )),
        event(1, 2, EventKind::MutexContention, 10, &[]).location(seismograph::Location::new(
            "crates/my_service/src/handlers/orders/checkout.rs",
            42,
            9,
        )),
        event(2, 1, EventKind::MutexContention, 20, &[]).location(seismograph::Location::new(
            "crates/my_service/src/handlers/orders/checkout.rs",
            108,
            15,
        )),
        event(3, 1, EventKind::MutexContention, 30, &[0x1000]),
    ]);
    decoded.symbols = vec![Symbol::new(Address::new(0x1000)).name(long_stack_symbol)];
    let snapshot = super::super::snapshot::prepare(decoded).unwrap();
    let areas = [
        Rect::new(0, 0, 80, 5),
        Rect::new(0, 5, 80, 5),
        Rect::new(0, 10, 45, 7),
        Rect::new(0, 17, 80, 6),
    ];
    let rendered = render(
        areas,
        Some(&snapshot),
        None,
        PrimitiveViewState {
            hotspot_descending: true,
            ..view()
        },
    );
    insta::assert_snapshot!("primitive_hotspots_long_locations", rendered);
}

#[test]
fn primitive_hotspots_keep_allocator_named_frames_in_primitive_filter_mode() {
    let mut decoded = DecodedSnapshot::new();
    decoded.events = Events::new()
        .total_events(1)
        .events(vec![event(1, 1, EventKind::MutexContention, 10, &[0x1000])]);
    decoded.symbols = vec![
        Symbol::new(Address::new(0x1000))
            .name("rallocator::internal")
            .filename("src/alloc.rs")
            .line(9),
    ];
    let snapshot = super::super::snapshot::prepare(decoded).unwrap();
    let areas = [
        Rect::new(0, 0, 80, 5),
        Rect::new(0, 5, 80, 5),
        Rect::new(0, 10, 80, 5),
        Rect::new(0, 15, 80, 5),
    ];
    insta::assert_snapshot!("primitive_hotspots_allocator_frame", render(areas, Some(&snapshot), None, view()));
}
