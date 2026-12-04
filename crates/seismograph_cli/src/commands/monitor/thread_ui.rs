// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Captured thread relationships backed by typed model collections.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use seismograph::recorder::thread::ThreadId;
use seismograph_model::operations::{Family, Operation};
use seismograph_model::threads::{self, Participant, Thread};
use seismograph_model::{ObjectIdentity, StackId};

use super::app::{ThreadFocus, ThreadListSort, ThreadObjectSort, ThreadOperationSort, ThreadParticipantSort, ThreadViewState};
use super::data::CapturedSnapshot;
use super::formatting::{format_count, operation_label};
use super::grid::{self, Column, Grid, Page, Presentation, Source};
use super::mouse::{ListTarget, MouseRows};
use super::primitive_ui::{self, StackDetail};
use super::table_ui;

#[derive(Default)]
pub(super) struct Queries {
    threads: Grid<ThreadRow>,
    operations: Grid<OperationRow>,
    participants: Grid<ParticipantRow>,
    objects: Grid<ObjectRow>,
    detail: Option<(DetailKey, InteractionStacks)>,
}

#[derive(Eq, PartialEq)]
struct DetailKey {
    thread: u64,
    operation: Operation,
    participant: u64,
    object: ObjectIdentity,
}

struct InteractionStacks {
    own: Option<(u64, StackDetail)>,
    related: Option<(u64, StackDetail)>,
}

struct ThreadRow {
    id: ThreadId,
    name: String,
    retained: u64,
    lost: u64,
}

struct OperationRow {
    operation: Operation,
    label: &'static str,
    events: u64,
    objects: u64,
    threads: u64,
    contention: bool,
}

pub(super) const fn relationship_label(operation: Operation) -> &'static str {
    match operation {
        Operation::Allocation => "Threads that resized or deallocated these allocations",
        Operation::Deallocation => "Threads that created or resized these allocations",
        _ => match operation.family() {
            Family::Allocation => "Threads observed on these allocation lifetimes",
            Family::Arc => "Threads (including self) observed on the same Arc objects",
            Family::Mutex => "Threads (including self) observed on the same Mutex objects",
            Family::RwLock => "Threads (including self) observed on the same RwLock objects",
            Family::Barrier => "Threads (including self) observed on the same Barrier objects",
            Family::Condvar => "Threads (including self) observed on the same Condvar objects",
            Family::Notify => "Threads (including self) observed on the same Notify objects",
            Family::Once => "Threads (including self) observed on the same once-initialized objects",
            Family::Channel => "Threads (including self) observed on the same Channel objects",
            Family::UnknownLock => "Threads (including self) observed on the same Mutex or RwLock objects",
        },
    }
}

struct ParticipantRow {
    id: ThreadId,
    name: String,
    objects: u64,
    events: u64,
    is_self: bool,
}

struct ObjectRow {
    identity: ObjectIdentity,
    numeric: u64,
    own: u64,
    related: u64,
    total: u64,
}

fn sort_indices(view: ThreadViewState) -> [usize; 4] {
    [
        match view.thread_sort {
            ThreadListSort::Id => 0,
            ThreadListSort::Name => 1,
            ThreadListSort::Retained => 2,
            ThreadListSort::Overwritten => 3,
        },
        match view.operation_sort {
            ThreadOperationSort::Operation => 0,
            ThreadOperationSort::Events => 1,
            ThreadOperationSort::Objects => 2,
            ThreadOperationSort::Threads => 3,
        },
        match view.participant_sort {
            ThreadParticipantSort::Id => 0,
            ThreadParticipantSort::Name => 1,
            ThreadParticipantSort::Objects => 2,
            ThreadParticipantSort::Events => 3,
        },
        match view.object_sort {
            ThreadObjectSort::Object => 0,
            ThreadObjectSort::Own => 1,
            ThreadObjectSort::Related => 2,
            ThreadObjectSort::Total => 3,
        },
    ]
}

fn compare_threads(left: &ThreadRow, right: &ThreadRow, view: ThreadViewState) -> Ordering {
    let primary = match view.thread_sort {
        ThreadListSort::Id => left.id.cmp(&right.id),
        ThreadListSort::Name => left.name.cmp(&right.name),
        ThreadListSort::Retained => left.retained.cmp(&right.retained),
        ThreadListSort::Overwritten => left.lost.cmp(&right.lost),
    };
    table_ui::directed(primary, view.thread_descending).then_with(|| {
        if view.thread_sort == ThreadListSort::Name && view.thread_descending {
            right.id.cmp(&left.id)
        } else {
            left.id.cmp(&right.id)
        }
    })
}

fn compare_operations(left: &OperationRow, right: &OperationRow, view: ThreadViewState) -> Ordering {
    let primary = match view.operation_sort {
        ThreadOperationSort::Operation => left.label.cmp(right.label),
        ThreadOperationSort::Events => left.events.cmp(&right.events),
        ThreadOperationSort::Objects => left.objects.cmp(&right.objects),
        ThreadOperationSort::Threads => left.threads.cmp(&right.threads),
    };
    table_ui::directed(primary, view.operation_descending).then_with(|| left.label.cmp(right.label))
}

fn compare_participants(left: &ParticipantRow, right: &ParticipantRow, view: ThreadViewState) -> Ordering {
    let primary = match view.participant_sort {
        ThreadParticipantSort::Id => left.id.cmp(&right.id),
        ThreadParticipantSort::Name => left.name.cmp(&right.name),
        ThreadParticipantSort::Objects => left.objects.cmp(&right.objects),
        ThreadParticipantSort::Events => left.events.cmp(&right.events),
    };
    table_ui::directed(primary, view.participant_descending).then_with(|| {
        if view.participant_sort == ThreadParticipantSort::Name && view.participant_descending {
            right.id.cmp(&left.id)
        } else {
            left.id.cmp(&right.id)
        }
    })
}

fn compare_objects(left: &ObjectRow, right: &ObjectRow, view: ThreadViewState) -> Ordering {
    let primary = match view.object_sort {
        ThreadObjectSort::Object => left.numeric.cmp(&right.numeric),
        ThreadObjectSort::Own => left.own.cmp(&right.own),
        ThreadObjectSort::Related => left.related.cmp(&right.related),
        ThreadObjectSort::Total => left.total.cmp(&right.total),
    };
    table_ui::directed(primary, view.object_descending).then_with(|| left.numeric.cmp(&right.numeric))
}

fn thread_names(snapshot: &CapturedSnapshot) -> BTreeMap<ThreadId, String> {
    snapshot
        .model()
        .capture()
        .thread_logs()
        .iter()
        .filter(|thread| !thread.name.is_empty())
        .map(|thread| (thread.thread_id, thread.name.clone()))
        .collect()
}

fn thread_id_width(ids: impl Iterator<Item = ThreadId>) -> u16 {
    ids.fold(10, |width, id| {
        width.max(u16::try_from(id.get().to_string().len() + 1).expect("a u64 thread ID has at most 20 decimal digits plus the '#' prefix"))
    })
}

fn thread_columns(width: u16, id_width: u16) -> [Column<ThreadRow>; 4] {
    [
        Column {
            heading: "ID",
            width: id_width,
            alignment: Alignment::Left,
            sortable: true,
            format: |row| format!("#{}", row.id.get()),
            target: ListTarget::ThreadHeader(ThreadListSort::Id),
        },
        Column {
            heading: "Name",
            width: width.saturating_sub(35).saturating_sub(id_width - 10).max(12),
            alignment: Alignment::Left,
            sortable: true,
            format: |row| if row.name.is_empty() { "-".into() } else { row.name.clone() },
            target: ListTarget::ThreadHeader(ThreadListSort::Name),
        },
        Column {
            heading: "Retained",
            width: 9,
            alignment: Alignment::Right,
            sortable: true,
            format: |row| format_count(row.retained),
            target: ListTarget::ThreadHeader(ThreadListSort::Retained),
        },
        Column {
            heading: "Overwritten",
            width: 11,
            alignment: Alignment::Right,
            sortable: true,
            format: |row| format_count(row.lost),
            target: ListTarget::ThreadHeader(ThreadListSort::Overwritten),
        },
    ]
}

fn participant_columns(width: u16, id_width: u16) -> [Column<ParticipantRow>; 4] {
    [
        Column {
            heading: "ID",
            width: id_width,
            alignment: Alignment::Left,
            sortable: true,
            format: |row| format!("#{}", row.id.get()),
            target: ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Id),
        },
        Column {
            heading: "Name",
            width: width.saturating_sub(29).saturating_sub(id_width - 10).max(12),
            alignment: Alignment::Left,
            sortable: true,
            format: |row| {
                let name = if row.name.is_empty() { "-" } else { &row.name };
                if row.is_self { format!("{name} (self)") } else { name.into() }
            },
            target: ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Name),
        },
        Column {
            heading: "Objects",
            width: 7,
            alignment: Alignment::Right,
            sortable: true,
            format: |row| format_count(row.objects),
            target: ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Objects),
        },
        Column {
            heading: "Events",
            width: 7,
            alignment: Alignment::Right,
            sortable: true,
            format: |row| format_count(row.events),
            target: ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Events),
        },
    ]
}

const OPERATION_COLUMNS: &[Column<OperationRow>] = &[
    Column {
        heading: "Operation",
        width: 28,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| row.label.into(),
        target: ListTarget::ThreadOperationHeader(ThreadOperationSort::Operation),
    },
    Column {
        heading: "Events",
        width: 10,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.events),
        target: ListTarget::ThreadOperationHeader(ThreadOperationSort::Events),
    },
    Column {
        heading: "Objects",
        width: 10,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.objects),
        target: ListTarget::ThreadOperationHeader(ThreadOperationSort::Objects),
    },
    Column {
        heading: "Threads",
        width: 13,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.threads),
        target: ListTarget::ThreadOperationHeader(ThreadOperationSort::Threads),
    },
];

const OBJECT_COLUMNS: &[Column<ObjectRow>] = &[
    Column {
        heading: "Object",
        width: 16,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| format!("{:016x}", row.numeric),
        target: ListTarget::ThreadObjectHeader(ThreadObjectSort::Object),
    },
    Column {
        heading: "Own",
        width: 5,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.own),
        target: ListTarget::ThreadObjectHeader(ThreadObjectSort::Own),
    },
    Column {
        heading: "Rel",
        width: 5,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.related),
        target: ListTarget::ThreadObjectHeader(ThreadObjectSort::Related),
    },
    Column {
        heading: "Total",
        width: 5,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.total),
        target: ListTarget::ThreadObjectHeader(ThreadObjectSort::Total),
    },
];

pub(super) fn total(snapshot: &CapturedSnapshot, focus: ThreadFocus) -> usize {
    snapshot.ui.threads.lock().ok().map_or(0, |queries| match focus {
        ThreadFocus::Threads => queries.threads.total(),
        ThreadFocus::Operations => queries.operations.total(),
        ThreadFocus::Participants => queries.participants.total(),
        ThreadFocus::Objects => queries.objects.total(),
    })
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 5],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: ThreadViewState,
) {
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Rendering into five empty rectangles is a no-op; this guard only avoids the cache lock and message setup.")]
    if areas.iter().all(|area| area.is_empty()) {
        return;
    }
    let result = snapshot.map_or_else(
        || Err(unavailable.unwrap_or("Capture a snapshot to inspect thread activity.").to_owned()),
        |snapshot| draw_capture(frame, mouse, areas, snapshot, view),
    );
    if let Err(error) = result {
        messages(frame, &areas, 0, &error);
    }
}

fn messages(frame: &mut ratatui::Frame<'_>, areas: &[Rect; 5], from: usize, message: &str) {
    for (area, title) in areas
        .iter()
        .zip(["Threads", "Operations", "Related Threads", "Objects", "Stack Trace"])
        .skip(from)
    {
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Rendering a widget into an empty rectangle is a no-op, so removing this guard cannot change the terminal buffer.")]
        if !area.is_empty() {
            grid::draw_message(frame, *area, format!(" {title} "), message, false);
        }
    }
}

fn draw_threads(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    grid: &mut Grid<ThreadRow>,
    model: &threads::Model,
    names: &BTreeMap<ThreadId, String>,
    view: ThreadViewState,
) -> Option<ThreadId> {
    let hidden = model
        .threads()
        .iter()
        .filter(|thread| names.get(&thread.id()).is_some_and(|name| name.starts_with("seismograph-monitor")))
        .count();
    let threads = grid.load(
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "This is an opaque cache namespace for the one global thread collection; any stable singleton value has identical behavior.")]
        Source::single(0),
        sort_indices(view)[0],
        view.thread_descending,
        || {
            model
                .threads()
                .iter()
                .filter(|thread| !names.get(&thread.id()).is_some_and(|name| name.starts_with("seismograph-monitor")))
                .map(|thread| ThreadRow {
                    id: thread.id(),
                    name: names.get(&thread.id()).cloned().unwrap_or_default(),
                    retained: thread.events().summary().selected,
                    lost: thread.events().summary().lost.unwrap_or(0),
                })
                .collect()
        },
        |left, right| compare_threads(left, right, view),
        view.thread_selected,
    );
    let id_width = thread_id_width(threads.rows().iter().map(|row| row.id));
    let columns = thread_columns(area.width, id_width);
    grid::draw(
        frame,
        mouse,
        area,
        &threads,
        Presentation {
            title: " Threads ".into(),
            context: if hidden == 0 {
                String::new()
            } else {
                format!(" · {hidden} telemetry sources hidden")
            },
            detail: None,
            empty: "No retained thread activity.",
            columns: &columns,
            sort: sort_indices(view)[0],
            descending: view.thread_descending,
            selected: view.thread_selected,
            focused: view.focus == ThreadFocus::Threads,
            target: ListTarget::Threads,
            style: |_, _| Style::default(),
        },
    );
    threads.selected(view.thread_selected).map(|row| row.id)
}

fn draw_operations(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    grid: &mut Grid<OperationRow>,
    thread: &Thread,
    view: ThreadViewState,
) -> Option<Operation> {
    let operations = grid.load(
        Source::single(thread.id().get()),
        sort_indices(view)[1],
        view.operation_descending,
        || {
            thread
                .operations()
                .iter()
                .map(|operation| OperationRow {
                    operation: operation.operation(),
                    label: operation_label(operation.operation()),
                    events: operation.summary().events(),
                    objects: operation.summary().objects(),
                    threads: u64::try_from(operation.participants().len()).expect("participant counts fit in u64 on supported targets"),
                    contention: operation.operation().is_contention(),
                })
                .collect()
        },
        |left, right| compare_operations(left, right, view),
        view.operation_selected,
    );
    grid::draw(
        frame,
        mouse,
        area,
        &operations,
        Presentation {
            title: " Operations ".into(),
            context: String::new(),
            detail: None,
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "A retained thread row is created only when its operation collection is nonempty.")]
            empty: "No operations match this thread.",
            columns: OPERATION_COLUMNS,
            sort: sort_indices(view)[1],
            descending: view.operation_descending,
            selected: view.operation_selected,
            focused: view.focus == ThreadFocus::Operations,
            target: ListTarget::ThreadOperations,
            style: |row, _| {
                if row.contention {
                    Style::default().fg(Color::Yellow)
                } else {
                    Style::default()
                }
            },
        },
    );
    operations.selected(view.operation_selected).map(|row| row.operation)
}

fn operation_by_kind(thread: &Thread, operation_kind: Operation) -> &threads::ThreadOperation {
    thread
        .operations()
        .iter()
        .find(|operation| operation.operation() == operation_kind)
        .expect("a selected operation row comes from the same thread")
}

fn draw_capture(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 5],
    snapshot: &CapturedSnapshot,
    view: ThreadViewState,
) -> Result<(), String> {
    let mut queries = snapshot
        .ui
        .threads
        .lock()
        .map_err(|error| format!("The thread cache is unavailable after a panic: {error}"))?;
    let model = snapshot.model().threads();
    let names = thread_names(snapshot);
    let selected_thread = draw_threads(frame, mouse, areas[0], &mut queries.threads, model, &names, view);
    let Some(thread_id) = selected_thread else {
        draw_empty_dependents(frame, &areas, 0);
        return Ok(());
    };
    let thread = model
        .get(thread_id)
        .expect("a selected thread row comes from the same thread model");
    let selected_operation = draw_operations(frame, mouse, areas[1], &mut queries.operations, thread, view);
    let Some(operation_kind) = selected_operation else {
        // #[gamma::skip(call.replace_with_default, stmt.delete_call, literal.int_decrement, tag = "unreachable", reason = "A retained thread row is created from retained operations, so its operation collection cannot be empty.")]
        draw_empty_dependents(frame, &areas, 1);
        // #[gamma::skip(result.ok_to_err, tag = "unreachable", reason = "This return follows the impossible empty-operation state described above.")]
        return Ok(());
    };
    let operation = operation_by_kind(thread, operation_kind);
    let operation_index = Operation::ALL
        .binary_search(&operation_kind)
        .expect("a selected thread operation belongs to the operation catalog");
    let operation_index = u64::try_from(operation_index).expect("the operation catalog length fits in u64");
    let participant_source = Source::pair(thread_id.get(), operation_index);
    let participants = queries.participants.load(
        participant_source,
        sort_indices(view)[2],
        view.participant_descending,
        || {
            operation
                .participants()
                .iter()
                .map(|participant| ParticipantRow {
                    id: participant.thread_id(),
                    name: names.get(&participant.thread_id()).cloned().unwrap_or_default(),
                    objects: participant.summary().objects(),
                    events: participant.summary().events(),
                    is_self: participant.is_self(),
                })
                .collect()
        },
        |left, right| compare_participants(left, right, view),
        view.participant_selected,
    );
    let selected_participant = draw_participants(frame, mouse, areas[2], &participants, operation_kind, view);
    let Some(participant_id) = selected_participant else {
        // #[gamma::skip(literal.int_decrement, literal.int_to_zero, tag = "unreachable", reason = "A retained operation row is built from at least one participating thread.")]
        draw_empty_dependents(frame, &areas, 2);
        // #[gamma::skip(result.ok_to_err, tag = "unreachable", reason = "This return follows the impossible empty-participant state described above.")]
        return Ok(());
    };
    let participant = operation
        .participants()
        .iter()
        .find(|participant| participant.thread_id() == participant_id)
        .expect("a selected participant row comes from the same operation");
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Source values form only an opaque equality key for cached object rows; reversing every component is a bijection and preserves cache identity and invalidation.")]
    let object_source = Source::values([
        thread_id.get(),
        operation_index,
        participant_id.get(),
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "This final value is an opaque namespace discriminator for object rows; any stable value preserves cache identity.")]
        0,
    ]);
    let selected_object = draw_objects(frame, mouse, areas[3], &mut queries.objects, participant, object_source, view);
    if let Some(identity) = selected_object {
        let object = participant
            .objects()
            .iter()
            .find(|object| object.identity() == &identity)
            .expect("a selected object row comes from the same participant");
        draw_selected_stacks(
            frame,
            areas[4],
            snapshot,
            &mut queries,
            DetailKey {
                thread: thread_id.get(),
                operation: operation_kind,
                participant: participant_id.get(),
                object: identity,
            },
            object,
            view,
        )?;
    } else {
        // #[gamma::skip(call.replace_with_default, stmt.delete_call, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, tag = "unreachable", reason = "A retained participant row is built from at least one shared retained object.")]
        draw_empty_dependents(frame, &areas, 3);
    }
    Ok(())
}

fn draw_participants(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    participants: &Page<'_, ParticipantRow>,
    operation: Operation,
    view: ThreadViewState,
) -> Option<ThreadId> {
    let participant_width = thread_id_width(participants.rows().iter().map(|row| row.id));
    let columns = participant_columns(area.width, participant_width);
    grid::draw(
        frame,
        mouse,
        area,
        participants,
        Presentation {
            title: format!(" {} ", relationship_label(operation)),
            context: String::new(),
            detail: None,
            empty: "No related retained thread activity for these objects.",
            columns: &columns,
            sort: sort_indices(view)[2],
            descending: view.participant_descending,
            selected: view.participant_selected,
            focused: view.focus == ThreadFocus::Participants,
            target: ListTarget::ThreadParticipants,
            style: |_, _| Style::default(),
        },
    );
    participants.selected(view.participant_selected).map(|row| row.id)
}

fn draw_objects(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    grid: &mut Grid<ObjectRow>,
    participant: &Participant,
    source: Source,
    view: ThreadViewState,
) -> Option<ObjectIdentity> {
    let objects = grid.load(
        source,
        sort_indices(view)[3],
        view.object_descending,
        || {
            participant
                .objects()
                .iter()
                .map(|object| {
                    let numeric = match object.identity() {
                        ObjectIdentity::Allocation(id) => id.get(),
                        ObjectIdentity::Address(id) => id.get(),
                    };
                    ObjectRow {
                        identity: object.identity().clone(),
                        numeric,
                        own: object.own_events(),
                        related: object.related_events(),
                        total: object.own_events().saturating_add(object.related_events()),
                    }
                })
                .collect()
        },
        |left, right| compare_objects(left, right, view),
        view.object_selected,
    );
    grid::draw(
        frame,
        mouse,
        area,
        &objects,
        Presentation {
            title: " Objects ".into(),
            context: String::new(),
            detail: None,
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "A participant row is created only when its shared retained object collection is nonempty.")]
            empty: "No shared retained objects.",
            columns: OBJECT_COLUMNS,
            sort: sort_indices(view)[3],
            descending: view.object_descending,
            selected: view.object_selected,
            focused: view.focus == ThreadFocus::Objects,
            target: ListTarget::ThreadObjects,
            style: |_, _| Style::default(),
        },
    );
    objects.selected(view.object_selected).map(|row| row.identity.clone())
}

fn draw_empty_dependents(frame: &mut ratatui::Frame<'_>, areas: &[Rect; 5], level: usize) {
    for dependent in level + 1..5 {
        let message = match dependent {
            1 => "No operations match this thread.",
            2 => "No related retained thread activity for these objects.",
            3 => "No shared retained objects.",
            _ => "Select retained activity to inspect its stack.",
        };
        let mut visible = [Rect::default(); 5];
        visible[dependent] = areas[dependent];
        messages(frame, &visible, dependent, message);
    }
}

fn top_stack(groups: &[seismograph_model::threads::StackGroup]) -> Option<(u64, Option<StackId>)> {
    let maximum = groups.iter().map(seismograph_model::threads::StackGroup::events).max()?;
    groups
        .iter()
        .filter(|group| group.events() == maximum)
        .min_by_key(|group| group.stack_id())
        .map(|group| (group.events(), group.stack_id()))
}

fn draw_selected_stacks(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    snapshot: &CapturedSnapshot,
    queries: &mut Queries,
    key: DetailKey,
    object: &seismograph_model::threads::RelatedObject,
    view: ThreadViewState,
) -> Result<(), String> {
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Reloading the same selected object's immutable stack details changes only cache work, not rendered content.")]
    if queries.detail.as_ref().is_none_or(|(cached, _)| cached != &key) {
        let allocation = matches!(key.object, ObjectIdentity::Allocation(_));
        let load = |group: Option<(u64, Option<StackId>)>| {
            group
                .map(|(events, stack)| primitive_ui::selected_frames(snapshot, stack.as_ref(), allocation).map(|detail| (events, detail)))
                .transpose()
        };
        queries.detail = Some((
            key,
            InteractionStacks {
                own: load(top_stack(object.own_stacks()))?,
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "After the selected-thread stack loaded from this snapshot's filter index, loading the related stack from the same immutable index cannot newly fail.")]
                related: load(top_stack(object.related_stacks()))?,
            },
        ));
    }
    let stacks = &queries.detail.as_ref().expect("selected objects initialize stack details").1;
    let numeric = match object.identity() {
        ObjectIdentity::Allocation(id) => id.get(),
        ObjectIdentity::Address(id) => id.get(),
    };
    draw_stacks(frame, area, stacks, numeric, view);
    Ok(())
}

fn draw_stacks(frame: &mut ratatui::Frame<'_>, area: Rect, stacks: &InteractionStacks, object: u64, view: ThreadViewState) {
    let mut lines = Vec::new();
    for (label, stack) in [
        ("Selected thread operation", &stacks.own),
        ("Related thread operation", &stacks.related),
    ] {
        if !lines.is_empty() {
            lines.push(Line::from(""));
        }
        let count = stack.as_ref().map_or(0, |(count, _)| *count);
        lines.push(Line::from(Span::styled(
            format!("{label} · {} event(s)", format_count(count)),
            Style::default().add_modifier(Modifier::BOLD),
        )));
        let frames = stack.as_ref().map_or(&[][..], |(_, detail)| detail.frames(view.stack_filter));
        if frames.is_empty() {
            lines.push(Line::from("  Backtraces were not captured."));
        } else {
            lines.extend(
                frames
                    .iter()
                    .enumerate()
                    .map(|(index, frame)| Line::from(format!("  {index:>3}  {frame}"))),
            );
        }
    }
    let visible = usize::from(area.height.saturating_sub(2));
    let scroll = view.stack_scroll.min(lines.len().saturating_sub(visible));
    frame.render_widget(
        Paragraph::new(lines.into_iter().skip(scroll).take(visible).collect::<Vec<_>>()).block(
            Block::default()
                .title(format!(" Stack Trace · object 0x{object:016x} "))
                .borders(Borders::ALL),
        ),
        area,
    );
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadLog;
    use seismograph::snapshot::{DecodedSnapshot, Symbol};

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
        let event = |thread, sequence, kind, object, stack| Event {
            thread_id: ThreadId::new(thread),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence),
            kind,
            payload: EventPayload::Object(ObjectId::new(object)),
            call_stack: vec![Address::new(stack)],
        };
        super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                total_events: 5,
                lost_events: 1,
                threads: vec![
                    ThreadLog {
                        thread_id: ThreadId::new(1),
                        total_events: 2,
                        name: "producer".into(),
                        ..ThreadLog::default()
                    },
                    ThreadLog {
                        thread_id: ThreadId::new(2),
                        total_events: 2,
                        name: "consumer".into(),
                        ..ThreadLog::default()
                    },
                    ThreadLog {
                        thread_id: ThreadId::new(3),
                        total_events: 1,
                        name: "seismograph-monitor-reader".into(),
                        ..ThreadLog::default()
                    },
                ],
                events: vec![
                    event(1, 1, EventKind::ArcClone, 7, 0x1000),
                    event(2, 2, EventKind::ArcDeref, 7, 0x2000),
                    event(1, 3, EventKind::ArcDrop, 7, 0x1000),
                    event(2, 4, EventKind::ArcDrop, 7, 0x2000),
                    event(3, 5, EventKind::MutexAccess, 8, 0x3000),
                ],
                ..Events::default()
            },
            symbols: vec![
                Symbol {
                    address: Address::new(0x1000),
                    name: Some("app::produce".into()),
                    filename: Some("src/producer.rs".into()),
                    line: Some(10),
                    column: None,
                },
                Symbol {
                    address: Address::new(0x2000),
                    name: Some("app::consume".into()),
                    filename: Some("src/consumer.rs".into()),
                    line: Some(20),
                    column: None,
                },
            ],
            ..DecodedSnapshot::default()
        })
        .unwrap()
    }

    fn empty_snapshot() -> Box<CapturedSnapshot> {
        super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap()
    }

    fn stack_snapshot() -> Box<CapturedSnapshot> {
        let event = |sequence, stack| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence),
            kind: EventKind::ArcClone,
            payload: EventPayload::Object(ObjectId::new(7)),
            call_stack: vec![Address::new(stack)],
        };
        super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                total_events: 3,
                threads: vec![ThreadLog {
                    thread_id: ThreadId::new(1),
                    total_events: 3,
                    name: "worker".into(),
                    ..ThreadLog::default()
                }],
                events: vec![event(1, 0x1000), event(2, 0x2000), event(3, 0x2000)],
                ..Events::default()
            },
            symbols: vec![
                Symbol {
                    address: Address::new(0x1000),
                    name: Some("app::less_frequent".into()),
                    filename: Some("src/worker.rs".into()),
                    line: Some(10),
                    column: None,
                },
                Symbol {
                    address: Address::new(0x2000),
                    name: Some("app::most_frequent".into()),
                    filename: Some("src/worker.rs".into()),
                    line: Some(20),
                    column: None,
                },
            ],
            ..DecodedSnapshot::default()
        })
        .unwrap()
    }

    fn navigation_snapshot() -> Box<CapturedSnapshot> {
        let event = |thread, sequence, kind, object, stack| Event {
            thread_id: ThreadId::new(thread),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence),
            kind,
            payload: EventPayload::Object(ObjectId::new(object)),
            call_stack: vec![Address::new(stack)],
        };
        super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                total_events: 8,
                threads: vec![
                    ThreadLog {
                        thread_id: ThreadId::new(1),
                        total_events: 5,
                        name: "zeta".into(),
                        ..ThreadLog::default()
                    },
                    ThreadLog {
                        thread_id: ThreadId::new(2),
                        total_events: 3,
                        name: "alpha".into(),
                        ..ThreadLog::default()
                    },
                ],
                events: vec![
                    event(1, 1, EventKind::ArcClone, 7, 0x1000),
                    event(1, 2, EventKind::ArcClone, 7, 0x1000),
                    event(1, 3, EventKind::ArcClone, 8, 0x2000),
                    event(1, 4, EventKind::ArcDrop, 7, 0x5000),
                    event(1, 5, EventKind::ArcDrop, 8, 0x6000),
                    event(2, 6, EventKind::ArcDeref, 7, 0x3000),
                    event(2, 7, EventKind::ArcDeref, 8, 0x4000),
                    event(2, 8, EventKind::ArcDeref, 8, 0x4000),
                ],
                ..Events::default()
            },
            symbols: [
                (0x1000, "app::clone_seven"),
                (0x2000, "app::clone_eight"),
                (0x3000, "app::consume_seven"),
                (0x4000, "app::consume_eight"),
                (0x5000, "app::drop_seven"),
                (0x6000, "app::drop_eight"),
            ]
            .into_iter()
            .map(|(address, name)| Symbol {
                address: Address::new(address),
                name: Some(name.into()),
                filename: Some("src/navigation.rs".into()),
                line: Some(u32::try_from(address / 0x1000).unwrap()),
                column: None,
            })
            .collect(),
            ..DecodedSnapshot::default()
        })
        .unwrap()
    }

    fn contention_snapshot() -> Box<CapturedSnapshot> {
        let event = |sequence, kind| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence),
            kind,
            payload: EventPayload::Object(ObjectId::new(9)),
            call_stack: vec![Address::new(0x9000)],
        };
        super::super::snapshot::prepare(DecodedSnapshot {
            events: Events {
                total_events: 2,
                threads: vec![ThreadLog {
                    thread_id: ThreadId::new(1),
                    total_events: 2,
                    name: "locker".into(),
                    ..ThreadLog::default()
                }],
                events: vec![event(1, EventKind::MutexAccess), event(2, EventKind::MutexContention)],
                ..Events::default()
            },
            ..DecodedSnapshot::default()
        })
        .unwrap()
    }

    fn output(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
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

    fn fingerprint(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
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
    fn sort_indices_cover_every_visible_column() {
        let mut state = view();
        let thread_sorts = [
            ThreadListSort::Id,
            ThreadListSort::Name,
            ThreadListSort::Retained,
            ThreadListSort::Overwritten,
        ];
        let operation_sorts = [
            ThreadOperationSort::Operation,
            ThreadOperationSort::Events,
            ThreadOperationSort::Objects,
            ThreadOperationSort::Threads,
        ];
        let participant_sorts = [
            ThreadParticipantSort::Id,
            ThreadParticipantSort::Name,
            ThreadParticipantSort::Objects,
            ThreadParticipantSort::Events,
        ];
        let object_sorts = [
            ThreadObjectSort::Object,
            ThreadObjectSort::Own,
            ThreadObjectSort::Related,
            ThreadObjectSort::Total,
        ];
        let mut observed = Vec::new();
        for index in 0..4 {
            state.thread_sort = thread_sorts[index];
            state.operation_sort = operation_sorts[index];
            state.participant_sort = participant_sorts[index];
            state.object_sort = object_sorts[index];
            observed.push(sort_indices(state));
        }
        assert_eq!(observed, [[0, 0, 0, 0], [1, 1, 1, 1], [2, 2, 2, 2], [3, 3, 3, 3]]);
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
    fn thread_and_participant_columns_preserve_labels_widths_targets_and_formatting() {
        let thread = ThreadRow {
            id: ThreadId::new(42),
            name: String::new(),
            retained: 12,
            lost: 3,
        };
        let columns = thread_columns(100, 10);
        assert_eq!(
            columns.iter().map(|column| column.heading).collect::<Vec<_>>(),
            ["ID", "Name", "Retained", "Overwritten"]
        );
        assert_eq!(columns.iter().map(|column| column.width).collect::<Vec<_>>(), [10, 65, 9, 11]);
        assert_eq!(thread_columns(0, 10)[1].width, 12);
        assert!(columns.iter().all(|column| column.sortable));
        assert_eq!(
            columns.iter().map(|column| (column.format)(&thread)).collect::<Vec<_>>(),
            ["#42", "-", "12", "3"]
        );
        assert!(matches!(columns[0].target, ListTarget::ThreadHeader(ThreadListSort::Id)));
        assert!(matches!(columns[1].target, ListTarget::ThreadHeader(ThreadListSort::Name)));
        assert!(matches!(columns[2].target, ListTarget::ThreadHeader(ThreadListSort::Retained)));
        assert!(matches!(columns[3].target, ListTarget::ThreadHeader(ThreadListSort::Overwritten)));

        let participant = ParticipantRow {
            id: ThreadId::new(7),
            name: "worker".into(),
            objects: 4,
            events: 9,
            is_self: true,
        };
        let columns = participant_columns(100, 10);
        assert_eq!(
            columns.iter().map(|column| column.heading).collect::<Vec<_>>(),
            ["ID", "Name", "Objects", "Events"]
        );
        assert_eq!(columns.iter().map(|column| column.width).collect::<Vec<_>>(), [10, 71, 7, 7]);
        assert_eq!(participant_columns(0, 10)[1].width, 12);
        assert!(columns.iter().all(|column| column.sortable));
        assert_eq!(
            columns.iter().map(|column| (column.format)(&participant)).collect::<Vec<_>>(),
            ["#7", "worker (self)", "4", "9"]
        );
        assert!(matches!(
            columns[0].target,
            ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Id)
        ));
        assert!(matches!(
            columns[1].target,
            ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Name)
        ));
        assert!(matches!(
            columns[2].target,
            ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Objects)
        ));
        assert!(matches!(
            columns[3].target,
            ListTarget::ThreadParticipantHeader(ThreadParticipantSort::Events)
        ));

        let unnamed = ParticipantRow {
            name: String::new(),
            is_self: false,
            ..participant
        };
        assert_eq!((columns[1].format)(&unnamed), "-");
        assert_eq!(thread_id_width([ThreadId::new(1), ThreadId::new(u64::MAX)].into_iter()), 21);
    }

    #[test]
    fn relationship_labels_cover_all_operation_families() {
        assert!(relationship_label(Operation::Allocation).contains("resized or deallocated"));
        assert!(relationship_label(Operation::Deallocation).contains("created or resized"));
        for (operation, family) in [
            (Operation::Reallocation, "allocation"),
            (Operation::ArcClone, "Arc"),
            (Operation::MutexAccess, "Mutex"),
            (Operation::RwLockReadAccess, "RwLock"),
            (Operation::BarrierAccess, "Barrier"),
            (Operation::CondvarAccess, "Condvar"),
            (Operation::NotifyAccess, "Notify"),
            (Operation::OnceAccess, "once-initialized"),
            (Operation::ChannelSend, "Channel"),
            (Operation::LockPoisoned, "Mutex or RwLock"),
        ] {
            assert!(relationship_label(operation).contains(family), "{operation:?}");
        }
    }

    #[test]
    fn thread_rendering_exposes_relationship_navigation_stacks_and_hidden_sources() {
        let snapshot = snapshot();
        let areas = areas(110);
        let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view()))
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(fingerprint(&rendered), 2_647_561_211_225_053_012);
        assert!(rendered.contains("Threads"));
        assert!(rendered.contains("1 telemetry sources hidden"));
        assert!(rendered.contains("producer"));
        assert!(rendered.contains("Arc clone"));
        assert!(rendered.contains("observed on the same Arc objects"));
        assert!(rendered.contains("consumer"));
        assert!(rendered.contains("0000000000000007"));
        assert!(rendered.contains("Selected thread operation"));
        assert!(rendered.contains("Related thread operation"));
        assert!(rendered.contains("app::produce"));
        assert_eq!(total(&snapshot, ThreadFocus::Threads), 2);
        assert!(total(&snapshot, ThreadFocus::Operations) > 0);

        let names = thread_names(&snapshot);
        assert_eq!(names.get(&ThreadId::new(1)).map(String::as_str), Some("producer"));
        assert!(!names.contains_key(&ThreadId::new(99)));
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
        let areas = areas(80);
        let mut terminal = Terminal::new(TestBackend::new(80, 28)).unwrap();
        terminal
            .draw(|frame| {
                assert_eq!(draw_capture(frame, &MouseRows::default(), areas, &snapshot, view()), Ok(()));
            })
            .unwrap();
        let rendered = output(&terminal);
        for message in [
            "No retained thread activity.",
            "No operations match this thread.",
            "No related retained thread activity for these objects.",
            "No shared retained objects.",
            "Select retained activity to inspect its stack.",
        ] {
            assert!(rendered.contains(message), "{message}");
        }

        let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [
                        Rect::new(0, 0, 80, 4),
                        Rect::default(),
                        Rect::default(),
                        Rect::default(),
                        Rect::default(),
                    ],
                    None,
                    None,
                    view(),
                );
            })
            .unwrap();
        assert!(output(&terminal).contains("Capture a snapshot to inspect thread activity."));
    }

    #[test]
    fn dependent_messages_start_at_the_requested_nonempty_panel_and_are_not_focused() {
        let areas = [
            Rect::new(0, 0, 80, 4),
            Rect::new(0, 4, 80, 4),
            Rect::default(),
            Rect::new(0, 8, 80, 4),
            Rect::new(0, 12, 80, 4),
        ];
        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal.draw(|frame| messages(frame, &areas, 2, "dependent unavailable")).unwrap();
        let rendered = output(&terminal);
        assert!(!rendered.contains("Threads"));
        assert!(!rendered.contains("Operations"));
        assert!(!rendered.contains("Related Threads"));
        assert!(rendered.contains("Objects"));
        assert!(rendered.contains("Stack Trace"));
        assert_eq!(rendered.matches("dependent unavailable").count(), 2);
        assert_eq!(terminal.backend().buffer()[(0, 8)].style().fg, Some(Color::DarkGray));
        assert_eq!(terminal.backend().buffer()[(0, 12)].style().fg, Some(Color::DarkGray));

        terminal.draw(|frame| draw_empty_dependents(frame, &areas, 2)).unwrap();
        let rendered = output(&terminal);
        assert!(!rendered.contains("No operations match this thread."));
        assert!(!rendered.contains("No related retained thread activity"));
        assert!(rendered.contains("No shared retained objects."));
        assert!(rendered.contains("Select retained activity to inspect its stack."));
    }

    #[test]
    fn cached_thread_and_operation_tables_refresh_when_sort_changes() {
        let snapshot = navigation_snapshot();
        let areas = areas(120);
        let mut terminal = Terminal::new(TestBackend::new(120, 28)).unwrap();

        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view()))
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("app::clone_seven"));
        assert!(rendered.contains("ID▲"));
        assert!(rendered.contains("Operation▲"));
        assert!(rendered.contains("Object▲"));

        let mut state = view();
        state.thread_sort = ThreadListSort::Name;
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("Arc deref"));
        assert!(rendered.contains("Name▲"));

        let thread = snapshot.model().threads().get(ThreadId::new(1)).unwrap();
        let mut operation_grid = Grid::default();
        terminal
            .draw(|frame| {
                assert_eq!(
                    draw_operations(
                        frame,
                        &MouseRows::default(),
                        Rect::new(0, 0, 120, 8),
                        &mut operation_grid,
                        thread,
                        view(),
                    ),
                    Some(Operation::ArcClone)
                );
            })
            .unwrap();
        state = view();
        state.operation_sort = ThreadOperationSort::Events;
        terminal
            .draw(|frame| {
                assert_eq!(
                    draw_operations(
                        frame,
                        &MouseRows::default(),
                        Rect::new(0, 0, 120, 8),
                        &mut operation_grid,
                        thread,
                        state,
                    ),
                    Some(Operation::ArcDrop)
                );
            })
            .unwrap();
        assert!(output(&terminal).contains("Events▲"));

        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        assert!(output(&terminal).contains("app::drop_seven"));
    }

    #[test]
    fn cached_participant_and_object_tables_refresh_when_sort_changes() {
        let snapshot = navigation_snapshot();
        let areas = areas(120);
        let mut terminal = Terminal::new(TestBackend::new(120, 28)).unwrap();

        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view()))
            .unwrap();
        let mut state = view();
        state.participant_sort = ThreadParticipantSort::Name;
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rendered = output(&terminal);
        assert!(rendered.contains("Name▲"));
        let participant_row = buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .nth(12)
            .unwrap()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(participant_row.contains("#2"));
        assert!(participant_row.contains("alpha"));

        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view()))
            .unwrap();
        state = view();
        state.object_sort = ThreadObjectSort::Own;
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("object 0x0000000000000008"));
        assert!(rendered.contains("app::clone_eight"));
        assert!(rendered.contains("Own▲"));

        let thread = snapshot.model().threads().get(ThreadId::new(1)).unwrap();
        let participant = operation_by_kind(thread, Operation::ArcClone)
            .participants()
            .iter()
            .find(|participant| participant.is_self())
            .unwrap();
        let mut object_grid = Grid::default();
        terminal
            .draw(|frame| {
                assert_eq!(
                    draw_objects(
                        frame,
                        &MouseRows::default(),
                        Rect::new(0, 0, 120, 8),
                        &mut object_grid,
                        participant,
                        Source::single(99),
                        view(),
                    ),
                    Some(ObjectIdentity::Address(ObjectId::new(7)))
                );
            })
            .unwrap();
        let mut objects_by_own = view();
        objects_by_own.object_sort = ThreadObjectSort::Own;
        terminal
            .draw(|frame| {
                assert_eq!(
                    draw_objects(
                        frame,
                        &MouseRows::default(),
                        Rect::new(0, 0, 120, 8),
                        &mut object_grid,
                        participant,
                        Source::single(99),
                        objects_by_own,
                    ),
                    Some(ObjectIdentity::Address(ObjectId::new(8)))
                );
            })
            .unwrap();
        assert!(output(&terminal).contains("Own▲"));
    }

    #[test]
    fn selected_operation_uses_its_matching_relationship_and_stack() {
        let snapshot = navigation_snapshot();
        let thread = snapshot.model().threads().get(ThreadId::new(1)).unwrap();
        let mut operations = thread
            .operations()
            .iter()
            .map(seismograph_model::threads::ThreadOperation::operation)
            .collect::<Vec<_>>();
        for operation in &operations {
            assert_eq!(operation_by_kind(thread, *operation).operation(), *operation);
        }
        operations.sort_unstable_by_key(|operation| operation_label(*operation));
        let operation_index = operations.iter().position(|operation| *operation == Operation::ArcDrop).unwrap();
        let mut state = view();
        state.operation_selected = operation_index;
        let areas = areas(120);
        let mut terminal = Terminal::new(TestBackend::new(120, 28)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let selected_stack_row = buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .nth(22)
            .unwrap()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(selected_stack_row.contains("app::drop_seven"));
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
        let colors = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .filter_map(|cell| cell.style().fg)
            .collect::<Vec<_>>();
        assert!(colors.contains(&Color::Yellow));
        assert!(colors.iter().any(|color| *color != Color::Yellow));
    }

    #[test]
    fn cache_failures_are_reported_instead_of_panicking() {
        let snapshot = empty_snapshot();
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = snapshot.ui.threads.lock().unwrap();
            panic!("poison thread query cache");
        }));
        let mut terminal = Terminal::new(TestBackend::new(80, 28)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas(80), Some(&snapshot), None, view()))
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("The thread cache is unavailable after a panic:"));
        assert_eq!(rendered.matches("The thread cache is unavailable").count(), 5);
        assert_eq!(total(&snapshot, ThreadFocus::Threads), 0);
    }

    #[test]
    fn missing_capture_index_reports_stack_loading_failure_in_every_panel() {
        let mut snapshot = snapshot();
        snapshot.filter_index = None;
        let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas(110), Some(&snapshot), None, view()))
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(rendered.matches("This snapshot has no capture model.").count(), 5);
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
        assert_eq!(top_stack(&[]), None);
        let (events, stack_id) = top_stack(object.own_stacks()).unwrap();
        assert_eq!(events, 2);
        let stack_id = stack_id.unwrap();
        assert_eq!(snapshot.model().capture().stack(&stack_id).unwrap(), [Address::new(0x2000)]);

        let detail = primitive_ui::selected_frames(&snapshot, Some(&stack_id), false).unwrap();
        let stacks = InteractionStacks {
            own: Some((events, detail)),
            related: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
        terminal
            .draw(|frame| draw_stacks(frame, Rect::new(0, 0, 80, 6), &stacks, 7, view()))
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("Selected thread operation · 2 event(s)"));
        assert!(rendered.contains("app::most_frequent"));
        assert!(rendered.contains("Related thread operation · 0 event(s)"));
        assert!(!rendered.contains("Backtraces were not captured."));

        let mut scrolled = view();
        scrolled.stack_scroll = usize::MAX;
        terminal
            .draw(|frame| draw_stacks(frame, Rect::new(0, 0, 80, 6), &stacks, 7, scrolled))
            .unwrap();
        let rendered = output(&terminal);
        assert!(!rendered.contains("Selected thread operation · 2 event(s)"));
        assert!(rendered.contains("app::most_frequent"));
        assert!(rendered.contains("Related thread operation · 0 event(s)"));
        assert!(rendered.contains("Backtraces were not captured."));
    }

    #[test]
    fn thread_unavailable_message_fills_all_panels() {
        let areas = [
            Rect::new(0, 0, 80, 4),
            Rect::new(0, 4, 80, 4),
            Rect::new(0, 8, 80, 4),
            Rect::new(0, 12, 80, 4),
            Rect::new(0, 16, 80, 4),
        ];
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, None, Some("capture failed"), view()))
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(fingerprint(&rendered), 17_894_151_916_141_393_564);
        assert_eq!(rendered.matches("capture failed").count(), 5);
    }
}
