// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Captured thread relationships backed by typed model collections.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use seismograph::recorder::thread::ThreadId;
use seismograph_model::operations::{Family, Operation};
use seismograph_model::threads::{self, Participant, Thread};
use seismograph_model::{CallSite, ObjectIdentity};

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
    own: Option<(u64, CallSite, StackDetail)>,
    related: Option<(u64, CallSite, StackDetail)>,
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
            Family::Semaphore => "Threads (including self) observed on the same Semaphore objects",
            Family::AtomicWaker => "Threads (including self) observed on the same AtomicWaker objects",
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

fn top_call_site(groups: &[seismograph_model::threads::StackGroup]) -> Option<(u64, CallSite)> {
    let maximum = groups.iter().map(seismograph_model::threads::StackGroup::events).max()?;
    groups
        .iter()
        .filter(|group| group.events() == maximum)
        .min_by_key(|group| (std::cmp::Reverse(group.call_site().kind()), group.call_site()))
        .map(|group| (group.events(), group.call_site().clone()))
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
        let load = |group: Option<(u64, CallSite)>| {
            group
                .map(|(events, call_site)| {
                    primitive_ui::selected_frames(snapshot, call_site.stack_id().as_ref(), allocation)
                        .map(|detail| (events, call_site, detail))
                })
                .transpose()
        };
        queries.detail = Some((
            key,
            InteractionStacks {
                own: load(top_call_site(object.own_stacks()))?,
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "After the selected-thread stack loaded from this snapshot's filter index, loading the related stack from the same immutable index cannot newly fail.")]
                related: load(top_call_site(object.related_stacks()))?,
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
    // #[gamma::skip(literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "The repeated Fill weight applies equally to both panes, so every uniform weight produces the same 50/50 split.")]
    let [own_area, related_area] = Layout::vertical([Constraint::Fill(1); 2]).areas(area);
    let draw_pane = |frame: &mut ratatui::Frame<'_>, pane: Rect, label: &str, stack: &Option<(u64, CallSite, StackDetail)>| {
        let count = stack.as_ref().map_or(0, |(count, _, _)| *count);
        let location = stack.as_ref().and_then(|(_, call_site, _)| call_site.location());
        let frames = stack.as_ref().map_or(&[][..], |(_, _, detail)| detail.frames(view.stack_filter));
        primitive_ui::draw_stack_trace(
            frame,
            pane,
            format!(" {label} · {} event(s) · 0x{object:x} ", format_count(count)),
            location,
            frames,
            "Backtraces were not captured.",
            view.stack_scroll,
        );
    };
    draw_pane(frame, own_area, "Selected thread", &stacks.own);
    draw_pane(frame, related_area, "Related thread", &stacks.related);
}

#[cfg(test)]
#[path = "thread_ui_tests.rs"]
mod tests;
