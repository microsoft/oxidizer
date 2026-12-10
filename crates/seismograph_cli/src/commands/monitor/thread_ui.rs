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
mod tests {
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
                    ThreadLog::new(ThreadId::new(2)).total_events(3).name("alpha"),
                ];
                value.events = vec![
                    event(1, 1, EventKind::ArcClone, 7, 0x1000),
                    event(1, 2, EventKind::ArcClone, 7, 0x1000),
                    event(1, 3, EventKind::ArcClone, 8, 0x2000),
                    event(1, 4, EventKind::ArcDrop, 7, 0x5000),
                    event(1, 5, EventKind::ArcDrop, 8, 0x6000),
                    event(2, 6, EventKind::ArcDeref, 7, 0x3000),
                    event(2, 7, EventKind::ArcDeref, 8, 0x4000),
                    event(2, 8, EventKind::ArcDeref, 8, 0x4000),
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
}
