// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::{AssertUnwindSafe, catch_unwind};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
use seismograph::recorder::thread::ThreadLog;
use seismograph::snapshot::{DecodedSnapshot, Symbol};

use super::super::test_ui::buffer_text;
use super::*;

fn view() -> ThreadViewState {
    ThreadViewState {
        focus: ThreadFocus::Threads,
        thread_selected: 0,
        thread_sort: ThreadListSort::Id,
        thread_descending: false,
        operation_selected: 0,
        operation_sort: ThreadOperationSort::Operation,
        operation_descending: false,
        participant_selected: 0,
        participant_sort: ThreadParticipantSort::Id,
        participant_descending: false,
        object_selected: 0,
        object_sort: ThreadObjectSort::Object,
        object_descending: false,
        stack_scroll: 0,
        stack_filter: super::super::data::AllocationStackFilter::Application,
    }
}

fn snapshot() -> Box<CapturedSnapshot> {
    let event = |thread, sequence, kind, object, stack| {
        Event::new(
            ThreadId::new(thread),
            EventSequence::new(sequence),
            kind,
            EventPayload::Object(ObjectId::new(object)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
        .call_stack(vec![Address::new(stack)])
    };
    super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = 5;
            value.lost_events = 1;
            value.threads = vec![
                ThreadLog::new(ThreadId::new(1)).total_events(2).name("producer"),
                ThreadLog::new(ThreadId::new(2)).total_events(2).name("consumer"),
                ThreadLog::new(ThreadId::new(3)).total_events(1).name("seismograph-monitor-reader"),
            ];
            value.events = vec![
                event(1, 1, EventKind::ArcClone, 7, 0x1000),
                event(2, 2, EventKind::ArcDeref, 7, 0x2000),
                event(1, 3, EventKind::ArcDrop, 7, 0x1000),
                event(2, 4, EventKind::ArcDrop, 7, 0x2000),
                event(3, 5, EventKind::MutexAccess, 8, 0x3000),
            ];
            value
        };
        value.symbols = vec![
            {
                let mut value = Symbol::new(Address::new(0x1000));
                value.name = Some("app::produce".into());
                value.filename = Some("src/producer.rs".into());
                value.line = Some(10);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x2000));
                value.name = Some("app::consume".into());
                value.filename = Some("src/consumer.rs".into());
                value.line = Some(20);
                value
            },
        ];
        value
    })
    .unwrap()
}

fn empty_snapshot() -> Box<CapturedSnapshot> {
    super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap()
}

fn stack_snapshot() -> Box<CapturedSnapshot> {
    let event = |sequence, stack| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            EventKind::ArcClone,
            EventPayload::Object(ObjectId::new(7)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
        .call_stack(vec![Address::new(stack)])
    };
    super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = 3;
            value.threads = vec![ThreadLog::new(ThreadId::new(1)).total_events(3).name("worker")];
            value.events = vec![event(1, 0x1000), event(2, 0x2000), event(3, 0x2000)];
            value
        };
        value.symbols = vec![
            {
                let mut value = Symbol::new(Address::new(0x1000));
                value.name = Some("app::less_frequent".into());
                value.filename = Some("src/worker.rs".into());
                value.line = Some(10);
                value
            },
            {
                let mut value = Symbol::new(Address::new(0x2000));
                value.name = Some("app::most_frequent".into());
                value.filename = Some("src/worker.rs".into());
                value.line = Some(20);
                value
            },
        ];
        value
    })
    .unwrap()
}

fn navigation_snapshot() -> Box<CapturedSnapshot> {
    navigation_snapshot_with_peer(2)
}

fn navigation_snapshot_with_peer(peer: u64) -> Box<CapturedSnapshot> {
    let event = |thread, sequence, kind, object, stack| {
        Event::new(
            ThreadId::new(thread),
            EventSequence::new(sequence),
            kind,
            EventPayload::Object(ObjectId::new(object)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
        .call_stack(vec![Address::new(stack)])
    };
    super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = 8;
            value.threads = vec![
                ThreadLog::new(ThreadId::new(1)).total_events(5).name("zeta"),
                ThreadLog::new(ThreadId::new(peer)).total_events(3).name("alpha"),
            ];
            value.events = vec![
                event(1, 1, EventKind::ArcClone, 7, 0x1000),
                event(1, 2, EventKind::ArcClone, 7, 0x1000),
                event(1, 3, EventKind::ArcClone, 8, 0x2000),
                event(1, 4, EventKind::ArcDrop, 7, 0x5000),
                event(1, 5, EventKind::ArcDrop, 8, 0x6000),
                event(peer, 6, EventKind::ArcDeref, 7, 0x3000),
                event(peer, 7, EventKind::ArcDeref, 8, 0x4000),
                event(peer, 8, EventKind::ArcDeref, 8, 0x4000),
            ];
            value
        };
        value.symbols = [
            (0x1000, "app::clone_seven"),
            (0x2000, "app::clone_eight"),
            (0x3000, "app::consume_seven"),
            (0x4000, "app::consume_eight"),
            (0x5000, "app::drop_seven"),
            (0x6000, "app::drop_eight"),
        ]
        .into_iter()
        .map(|(address, name)| {
            let mut value = Symbol::new(Address::new(address));
            value.name = Some(name.into());
            value.filename = Some("src/navigation.rs".into());
            value.line = Some(u32::try_from(address / 0x1000).unwrap());
            value
        })
        .collect();
        value
    })
    .unwrap()
}

fn contention_snapshot() -> Box<CapturedSnapshot> {
    let event = |sequence, kind| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            kind,
            EventPayload::Object(ObjectId::new(9)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
        .call_stack(vec![Address::new(0x9000)])
    };
    super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = 2;
            value.threads = vec![ThreadLog::new(ThreadId::new(1)).total_events(2).name("locker")];
            value.events = vec![event(1, EventKind::MutexAccess), event(2, EventKind::MutexContention)];
            value
        };
        value
    })
    .unwrap()
}

fn areas(width: u16) -> [Rect; 5] {
    [
        Rect::new(0, 0, width, 5),
        Rect::new(0, 5, width, 5),
        Rect::new(0, 10, width, 5),
        Rect::new(0, 15, width, 5),
        Rect::new(0, 20, width, 8),
    ]
}

/// Draws into a terminal that exactly covers the visible panels.
fn draw_terminal(
    areas: [Rect; 5],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    state: ThreadViewState,
) -> Terminal<TestBackend> {
    let bounds = areas.iter().fold(Rect::ZERO, |bounds, area| bounds.union(*area));
    let mut terminal = Terminal::new(TestBackend::new(bounds.width, bounds.height)).unwrap();
    terminal
        .draw(|frame| draw(frame, &MouseRows::default(), areas, snapshot, unavailable, state))
        .unwrap();
    terminal
}

fn render(areas: [Rect; 5], snapshot: Option<&CapturedSnapshot>, unavailable: Option<&str>, state: ThreadViewState) -> String {
    buffer_text(&draw_terminal(areas, snapshot, unavailable, state))
}

fn thread_row(id: u64, name: &str, retained: u64, lost: u64) -> ThreadRow {
    ThreadRow {
        id: ThreadId::new(id),
        name: name.into(),
        retained,
        lost,
    }
}

fn operation_row(label: &'static str, events: u64, objects: u64, threads: u64) -> OperationRow {
    OperationRow {
        operation: Operation::ArcClone,
        label,
        events,
        objects,
        threads,
        contention: false,
    }
}

fn participant_row(id: u64, name: &str, objects: u64, events: u64) -> ParticipantRow {
    ParticipantRow {
        id: ThreadId::new(id),
        name: name.into(),
        objects,
        events,
        is_self: false,
    }
}

fn object_row(numeric: u64, own: u64, related: u64, total: u64) -> ObjectRow {
    ObjectRow {
        identity: ObjectIdentity::Address(ObjectId::new(numeric)),
        numeric,
        own,
        related,
        total,
    }
}

#[test]
fn sort_indices_mark_their_visible_columns() {
    for (thread_sort, operation_sort, participant_sort, object_sort) in [
        (
            ThreadListSort::Id,
            ThreadOperationSort::Operation,
            ThreadParticipantSort::Id,
            ThreadObjectSort::Object,
        ),
        (
            ThreadListSort::Name,
            ThreadOperationSort::Events,
            ThreadParticipantSort::Name,
            ThreadObjectSort::Own,
        ),
        (
            ThreadListSort::Retained,
            ThreadOperationSort::Objects,
            ThreadParticipantSort::Objects,
            ThreadObjectSort::Related,
        ),
        (
            ThreadListSort::Overwritten,
            ThreadOperationSort::Threads,
            ThreadParticipantSort::Events,
            ThreadObjectSort::Total,
        ),
    ] {
        let [threads, operations, participants, objects] = sort_indices(ThreadViewState {
            thread_sort,
            operation_sort,
            participant_sort,
            object_sort,
            ..view()
        });
        assert_eq!(thread_columns(100, 10)[threads].target, ListTarget::ThreadHeader(thread_sort));
        assert_eq!(
            OPERATION_COLUMNS[operations].target,
            ListTarget::ThreadOperationHeader(operation_sort)
        );
        assert_eq!(
            participant_columns(100, 10)[participants].target,
            ListTarget::ThreadParticipantHeader(participant_sort)
        );
        assert_eq!(OBJECT_COLUMNS[objects].target, ListTarget::ThreadObjectHeader(object_sort));
    }
}

#[test]
fn thread_and_operation_comparators_follow_selected_columns() {
    let mut state = view();
    let left = thread_row(1, "alpha", 2, 3);
    for (sort, right) in [
        ThreadListSort::Id,
        ThreadListSort::Name,
        ThreadListSort::Retained,
        ThreadListSort::Overwritten,
    ]
    .into_iter()
    .zip([
        thread_row(2, "alpha", 2, 3),
        thread_row(2, "beta", 2, 3),
        thread_row(2, "alpha", 3, 3),
        thread_row(2, "alpha", 2, 4),
    ]) {
        state.thread_sort = sort;
        assert_eq!(compare_threads(&left, &right, state), Ordering::Less);
    }

    let left = operation_row("a", 1, 2, 3);
    for (sort, right) in [
        ThreadOperationSort::Operation,
        ThreadOperationSort::Events,
        ThreadOperationSort::Objects,
        ThreadOperationSort::Threads,
    ]
    .into_iter()
    .zip([
        operation_row("b", 1, 2, 3),
        operation_row("b", 2, 2, 3),
        operation_row("b", 1, 3, 3),
        operation_row("b", 1, 2, 4),
    ]) {
        state.operation_sort = sort;
        assert_eq!(compare_operations(&left, &right, state), Ordering::Less);
    }

    state.thread_sort = ThreadListSort::Name;
    state.thread_descending = true;
    assert_eq!(
        compare_threads(&thread_row(1, "same", 0, 0), &thread_row(2, "same", 0, 0), state),
        Ordering::Greater
    );
    assert_eq!(
        compare_threads(&thread_row(1, "alpha", 0, 0), &thread_row(2, "beta", 0, 0), state),
        Ordering::Greater
    );
    state.thread_descending = false;
    assert_eq!(
        compare_threads(&thread_row(1, "same", 0, 0), &thread_row(2, "same", 0, 0), state),
        Ordering::Less
    );
    state.thread_sort = ThreadListSort::Retained;
    state.thread_descending = true;
    assert_eq!(
        compare_threads(&thread_row(1, "left", 5, 0), &thread_row(2, "right", 5, 0), state),
        Ordering::Less
    );
}

#[test]
fn participant_and_object_comparators_follow_selected_columns() {
    let mut state = view();
    let left = participant_row(1, "a", 2, 3);
    for (sort, right) in [
        ThreadParticipantSort::Id,
        ThreadParticipantSort::Name,
        ThreadParticipantSort::Objects,
        ThreadParticipantSort::Events,
    ]
    .into_iter()
    .zip([
        participant_row(2, "a", 2, 3),
        participant_row(2, "b", 2, 3),
        participant_row(2, "a", 3, 3),
        participant_row(2, "a", 2, 4),
    ]) {
        state.participant_sort = sort;
        assert_eq!(compare_participants(&left, &right, state), Ordering::Less);
    }

    let left = object_row(1, 2, 3, 4);
    for (sort, right) in [
        ThreadObjectSort::Object,
        ThreadObjectSort::Own,
        ThreadObjectSort::Related,
        ThreadObjectSort::Total,
    ]
    .into_iter()
    .zip([
        object_row(2, 2, 3, 4),
        object_row(2, 3, 3, 4),
        object_row(2, 2, 4, 4),
        object_row(2, 2, 3, 5),
    ]) {
        state.object_sort = sort;
        assert_eq!(compare_objects(&left, &right, state), Ordering::Less);
    }

    state.participant_sort = ThreadParticipantSort::Name;
    state.participant_descending = true;
    assert_eq!(
        compare_participants(&participant_row(1, "same", 0, 0), &participant_row(2, "same", 0, 0), state),
        Ordering::Greater
    );
    assert_eq!(
        compare_participants(&participant_row(1, "alpha", 0, 0), &participant_row(2, "beta", 0, 0), state),
        Ordering::Greater
    );
    state.participant_descending = false;
    assert_eq!(
        compare_participants(&participant_row(1, "same", 0, 0), &participant_row(2, "same", 0, 0), state),
        Ordering::Less
    );
    state.participant_sort = ThreadParticipantSort::Objects;
    state.participant_descending = true;
    assert_eq!(
        compare_participants(&participant_row(1, "left", 5, 0), &participant_row(2, "right", 5, 0), state),
        Ordering::Less
    );
}

#[test]
fn thread_and_participant_columns_format_unnamed_rows_and_clamp_widths() {
    let thread = thread_row(42, "", 12, 3);
    let columns = thread_columns(100, 10);
    assert!(columns.iter().all(|column| column.sortable));
    assert_eq!(
        columns.iter().map(|column| (column.format)(&thread)).collect::<Vec<_>>(),
        ["#42", "-", "12", "3"]
    );
    assert_eq!(thread_columns(0, 10)[1].width, 12);

    let participant = ParticipantRow {
        is_self: true,
        ..participant_row(7, "worker", 4, 9)
    };
    let columns = participant_columns(100, 10);
    assert!(columns.iter().all(|column| column.sortable));
    assert_eq!(
        columns.iter().map(|column| (column.format)(&participant)).collect::<Vec<_>>(),
        ["#7", "worker (self)", "4", "9"]
    );
    assert_eq!((columns[1].format)(&participant_row(7, "", 4, 9)), "-");
    assert_eq!(participant_columns(0, 10)[1].width, 12);
    assert_eq!(thread_id_width([ThreadId::new(1), ThreadId::new(u64::MAX)].into_iter()), 21);
}

#[test]
fn relationship_labels_cover_all_operations() {
    let labels = Operation::ALL
        .iter()
        .map(|operation| format!("{operation:?}: {}", relationship_label(*operation)))
        .collect::<Vec<_>>();
    insta::assert_snapshot!("thread_relationship_labels", labels.join("\n"));
}

#[test]
fn thread_rendering_exposes_relationship_navigation_stacks_and_hidden_sources() {
    let snapshot = snapshot();
    insta::assert_snapshot!("thread_relationship_navigation", render(areas(110), Some(&snapshot), None, view()));
    assert_eq!(total(&snapshot, ThreadFocus::Threads), 2);
    assert_eq!(total(&snapshot, ThreadFocus::Operations), 2);
}

#[test]
fn empty_capture_and_default_prompt_render_exact_dependent_messages() {
    let snapshot = empty_snapshot();
    for focus in [
        ThreadFocus::Threads,
        ThreadFocus::Operations,
        ThreadFocus::Participants,
        ThreadFocus::Objects,
    ] {
        assert_eq!(total(&snapshot, focus), 0);
    }
    insta::assert_snapshot!("thread_empty_capture", render(areas(80), Some(&snapshot), None, view()));
    insta::assert_snapshot!(
        "thread_without_snapshot",
        render(
            [Rect::new(0, 0, 80, 4), Rect::ZERO, Rect::ZERO, Rect::ZERO, Rect::ZERO],
            None,
            None,
            view()
        )
    );
}

#[test]
fn dependent_messages_start_at_the_requested_nonempty_panel_and_are_not_focused() {
    let areas = [
        Rect::new(0, 0, 80, 4),
        Rect::new(0, 4, 80, 4),
        Rect::ZERO,
        Rect::new(0, 8, 80, 4),
        Rect::new(0, 12, 80, 4),
    ];
    let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
    terminal.draw(|frame| messages(frame, &areas, 2, "dependent unavailable")).unwrap();
    insta::assert_snapshot!("thread_dependent_messages", buffer_text(&terminal));
    for y in [8, 12] {
        assert_eq!(terminal.backend().buffer()[(0, y)].style().fg, Some(Color::DarkGray));
    }

    terminal.draw(|frame| draw_empty_dependents(frame, &areas, 2)).unwrap();
    insta::assert_snapshot!("thread_empty_dependents", buffer_text(&terminal));
}

#[test]
fn navigation_sorts_and_selection_refresh_cached_tables() {
    let snapshot = navigation_snapshot();
    let initial = view();
    // Each sort step keeps the earlier state, so the changed table is re-sorted from
    // its cached rows instead of being reloaded for a new source.
    let objects_by_own = ThreadViewState {
        object_sort: ThreadObjectSort::Own,
        ..initial
    };
    let operations_by_events = ThreadViewState {
        operation_sort: ThreadOperationSort::Events,
        ..objects_by_own
    };
    let participants_by_name = ThreadViewState {
        participant_sort: ThreadParticipantSort::Name,
        ..operations_by_events
    };
    let threads_by_name = ThreadViewState {
        thread_sort: ThreadListSort::Name,
        ..participants_by_name
    };
    // "Arc final drop" follows "Arc clone" in the default operation order.
    let final_drop_selected = ThreadViewState {
        operation_selected: 1,
        ..initial
    };
    for (name, state) in [
        ("thread_navigation", initial),
        ("thread_navigation_objects_by_own", objects_by_own),
        ("thread_navigation_operations_by_events", operations_by_events),
        ("thread_navigation_participants_by_name", participants_by_name),
        ("thread_navigation_threads_by_name", threads_by_name),
        ("thread_navigation_final_drop_selected", final_drop_selected),
    ] {
        insta::assert_snapshot!(name, render(areas(120), Some(&snapshot), None, state));
    }
}

#[test]
fn thread_and_participant_header_edges_target_the_displayed_metric() {
    let snapshot = navigation_snapshot();
    let mouse = MouseRows::default();
    let bounds = Rect::new(0, 0, 110, 28);
    let mut terminal = Terminal::new(TestBackend::new(bounds.width, bounds.height)).unwrap();
    terminal
        .draw(|frame| {
            mouse.begin(frame.area());
            draw(frame, &mouse, areas(110), Some(&snapshot), None, view());
        })
        .unwrap();

    for (x, y, target) in [
        (10, 1, ListTarget::ThreadHeader(ThreadListSort::Id)),
        (86, 1, ListTarget::ThreadHeader(ThreadListSort::Name)),
        (96, 1, ListTarget::ThreadHeader(ThreadListSort::Retained)),
        (10, 11, ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Id)),
        (92, 11, ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Name)),
        (100, 11, ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Objects)),
    ] {
        assert_eq!(mouse.at(bounds, x, y), Some((target, 0)));
        assert_eq!(mouse.at(bounds, x + 1, y), None);
    }
}

#[test]
fn compact_tables_with_long_ids_keep_header_hit_areas_aligned() {
    let snapshot = navigation_snapshot_with_peer(1_000_000_000_000);
    for (width, x, y, target) in [
        (48, 12, 1, ListTarget::ThreadHeader(ThreadListSort::Id)),
        (51, 14, 1, ListTarget::ThreadHeader(ThreadListSort::Id)),
        (45, 14, 11, ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Id)),
    ] {
        let mouse = MouseRows::default();
        let bounds = Rect::new(0, 0, width, 28);
        let mut terminal = Terminal::new(TestBackend::new(width, bounds.height)).unwrap();
        terminal
            .draw(|frame| {
                mouse.begin(frame.area());
                draw(frame, &mouse, areas(width), Some(&snapshot), None, view());
            })
            .unwrap();

        assert_eq!(mouse.at(bounds, x, y), Some((target, 0)));
        assert_eq!(mouse.at(bounds, x + 1, y), None);
    }
}

#[test]
fn contention_operations_are_highlighted_without_highlighting_other_operations() {
    let snapshot = contention_snapshot();
    let thread = snapshot.model().threads().get(ThreadId::new(1)).unwrap();
    let mut grid = Grid::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
    terminal
        .draw(|frame| {
            draw_operations(frame, &MouseRows::default(), Rect::new(0, 0, 100, 8), &mut grid, thread, view());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text = buffer_text(&terminal);
    for (operation, yellow) in [(Operation::MutexAccess, false), (Operation::MutexContention, true)] {
        let y = text
            .lines()
            .skip(1)
            .position(|row| row.contains(operation_label(operation)))
            .unwrap();
        assert_eq!(buffer[(1, u16::try_from(y).unwrap())].fg == Color::Yellow, yellow);
    }
}

#[test]
fn cache_failures_are_reported_instead_of_panicking() {
    let snapshot = empty_snapshot();
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _guard = snapshot.ui.threads.lock().unwrap();
        panic!("poison thread query cache");
    }));
    insta::assert_snapshot!("thread_poisoned_cache", render(areas(80), Some(&snapshot), None, view()));
    assert_eq!(total(&snapshot, ThreadFocus::Threads), 0);
}

#[test]
fn missing_capture_index_reports_stack_loading_failure_in_every_panel() {
    let mut snapshot = snapshot();
    snapshot.filter_index = None;
    assert_eq!(
        render(areas(110), Some(&snapshot), None, view())
            .matches("This snapshot has no capture model.")
            .count(),
        5
    );
}

#[test]
fn top_stack_uses_the_most_frequent_stack_and_stack_scrolling_clamps_to_content() {
    let snapshot = stack_snapshot();
    let thread = snapshot.model().threads().get(ThreadId::new(1)).unwrap();
    let operation = thread
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::ArcClone)
        .unwrap();
    let participant = operation.participants().iter().find(|participant| participant.is_self()).unwrap();
    let object = participant
        .objects()
        .iter()
        .find(|object| object.identity() == &ObjectIdentity::Address(ObjectId::new(7)))
        .unwrap();
    assert_eq!(top_call_site(&[]), None);
    let (events, call_site) = top_call_site(object.own_stacks()).unwrap();
    assert_eq!(events, 2);
    let stack_id = call_site.stack_id().unwrap();
    assert_eq!(snapshot.model().capture().stack(&stack_id).unwrap(), [Address::new(0x2000)]);

    let detail = primitive_ui::selected_frames(&snapshot, Some(&stack_id), false).unwrap();
    let stacks = InteractionStacks {
        own: Some((events, call_site, detail)),
        related: None,
    };
    let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
    for (stack_scroll, name) in [(0, "thread_stacks"), (usize::MAX, "thread_stacks_scrolled")] {
        let state = ThreadViewState { stack_scroll, ..view() };
        terminal
            .draw(|frame| draw_stacks(frame, Rect::new(0, 0, 80, 6), &stacks, 7, state))
            .unwrap();
        insta::assert_snapshot!(name, buffer_text(&terminal));
    }
}

#[test]
fn thread_unavailable_message_fills_all_panels() {
    let areas = [0, 4, 8, 12, 16].map(|y| Rect::new(0, y, 80, 4));
    insta::assert_snapshot!("thread_unavailable", render(areas, None, Some("capture failed"), view()));
}

#[test]
fn thread_stacks_display_recorded_location_from_call_site() {
    let detail = primitive_ui::selected_frames(&empty_snapshot(), None, false).unwrap();
    let stacks = InteractionStacks {
        own: Some((
            3,
            CallSite::from_location(seismograph::Location::new("src/shared.rs", 14, 5)),
            detail,
        )),
        related: None,
    };
    let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
    terminal
        .draw(|frame| draw_stacks(frame, Rect::new(0, 0, 60, 10), &stacks, 7, view()))
        .unwrap();
    insta::assert_snapshot!("thread_stacks_recorded_location", buffer_text(&terminal));
}

#[test]
fn top_call_site_prefers_strongest_call_site_kind_on_max_count_tie() {
    let loc_a = seismograph::Location::new("src/a.rs", 10, 1);
    let loc_b = seismograph::Location::new("src/b.rs", 20, 1);
    let base = |thread, sequence| {
        Event::new(
            ThreadId::new(thread),
            EventSequence::new(sequence),
            EventKind::ArcClone,
            EventPayload::Object(ObjectId::new(7)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
    };
    let snapshot = super::super::snapshot::prepare({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.threads = vec![
                ThreadLog::new(ThreadId::new(1)).total_events(6).name("worker-stack"),
                ThreadLog::new(ThreadId::new(2)).total_events(6).name("worker-location"),
            ];
            value.events = vec![
                base(1, 1),
                base(1, 2),
                base(1, 3).location(loc_a.clone()),
                base(1, 4).location(loc_a.clone()),
                base(1, 5).call_stack(vec![Address::new(0x1000)]),
                base(1, 6).call_stack(vec![Address::new(0x1000)]),
                base(2, 7),
                base(2, 8),
                base(2, 9).location(loc_b.clone()),
                base(2, 10).location(loc_b),
                base(2, 11).location(loc_a.clone()),
                base(2, 12).location(loc_a),
            ];
            value
        };
        value.symbols = vec![{
            let mut value = Symbol::new(Address::new(0x1000));
            value.name = Some("app::tied_stack".into());
            value.filename = Some("src/stack.rs".into());
            value.line = Some(30);
            value
        }];
        value
    })
    .unwrap();

    let object = &snapshot
        .model()
        .threads()
        .get(ThreadId::new(1))
        .unwrap()
        .operations()
        .iter()
        .find(|operation| operation.operation() == Operation::ArcClone)
        .unwrap()
        .participants()
        .iter()
        .find(|participant| participant.thread_id() == ThreadId::new(2))
        .unwrap()
        .objects()[0];
    let key = DetailKey {
        thread: 1,
        operation: Operation::ArcClone,
        participant: 2,
        object: object.identity().clone(),
    };
    let mut queries = Queries::default();
    let mut terminal = Terminal::new(TestBackend::new(70, 10)).unwrap();
    terminal
        .draw(|frame| {
            draw_selected_stacks(frame, Rect::new(0, 0, 70, 10), &snapshot, &mut queries, key, object, view()).unwrap();
        })
        .unwrap();
    insta::assert_snapshot!("thread_stacks_tie_preference", buffer_text(&terminal));
}
