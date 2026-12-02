// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocator pane adapters for the typed allocation model.

use std::collections::{BTreeMap, HashMap};

#[cfg(test)]
use seismograph::recorder::event::EventKind as RecorderKind;
use seismograph_model::allocations;
use seismograph_model::operations::Operation;
use seismograph_rallocator::callers::{
    Callers, CallersFields, Event, EventFields, EventKind, HeapKind, Resize, ThreadLog, ThreadLogFields, ThreadName, ThreadNameFields,
};

pub(crate) type Identities = HashMap<(u64, u64), u64>;

/// Projects pure model records into allocator pane source data.
pub(crate) fn callers(model: &seismograph_model::Model) -> Callers {
    let allocation_model = model.allocations();
    let logs = model
        .capture()
        .thread_logs()
        .iter()
        .map(|log| (log.thread_id, log))
        .collect::<HashMap<_, _>>();
    let threads = allocation_model
        .owners()
        .iter()
        .map(|owner| {
            let source = logs.get(&owner.thread_id());
            ThreadLog::from_fields(ThreadLogFields {
                thread_log_id: owner.thread_id().get(),
                total_events: source.map_or(0, |log| log.total_events),
                lost_events: source.map_or(0, |log| log.lost_events),
                allocated_histogram: owner.allocated_histogram().to_vec(),
                live_histogram: owner.live_histogram().to_vec(),
            })
        })
        .collect();
    let events = allocation_model
        .records()
        .map(|record| legacy_event(model, allocation_model, record))
        .collect();
    let thread_names = allocation_model
        .records()
        .filter_map(|record| record.actor_name().map(|name| (record.actor_thread_id().get(), name)))
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .map(|(thread_id, name)| {
            ThreadName::from_fields(ThreadNameFields {
                thread_id,
                name: name.to_owned(),
            })
        })
        .collect();
    Callers::from_fields(CallersFields {
        session_id: 0,
        total_events: model.capture().events().summary().reported.unwrap_or(0),
        lost_events: model.capture().events().summary().lost.unwrap_or(0),
        threads,
        events,
        thread_names,
    })
}

#[cfg(test)]
pub(crate) fn from_callers(callers: &Callers) -> Option<Identities> {
    if !callers.events.iter().any(|event| event.kind == EventKind::Reallocated) {
        return None;
    }
    Some(
        callers
            .events
            .iter()
            .map(|event| ((event.recorder_thread_id, event.sequence), event.allocation_id))
            .collect(),
    )
}

#[cfg(test)]
pub(crate) fn for_capture(events: &seismograph::recorder::event::Events) -> Option<Identities> {
    if !events.events.iter().any(|event| event.kind == RecorderKind::Reallocation) {
        return None;
    }
    from_callers(&seismograph_rallocator::events::callers(events))
}

fn legacy_event(model: &seismograph_model::Model, allocations: &allocations::Model, record: &allocations::Record) -> Event {
    let lifetime = allocations
        .lifetime(&record.lifetime_id())
        .expect("every allocation record references a finalized lifetime");
    let stack = record
        .stack_id()
        .and_then(|stack| model.capture().stack(&stack))
        .map_or_else(Vec::new, |stack| stack.iter().map(|address| address.get()).collect());
    let mut event = Event::from_fields(EventFields {
        thread_log_id: lifetime.origin_thread_id().get(),
        event_thread_id: record.actor_thread_id().get(),
        sequence: record.sequence().get(),
        allocation_id: record.lifetime_id().get(),
        kind: legacy_kind(record.operation()),
        heap_id: record.heap_id().get(),
        heap_kind: legacy_heap(record.heap_kind()),
        freed_after_heap_release: record.freed_after_heap_release(),
        address: record.address().get(),
        size: record.size(),
        align: record.alignment(),
        call_stack: stack,
    });
    event.allocation_recorded = record.allocation_recorded();
    event.recorder_thread_id = record.recorder_thread_id().get();
    event.reallocation = record
        .previous_address()
        .zip(record.previous_size())
        .map(|(old_address, old_size)| Resize {
            old_address: old_address.get(),
            old_size,
        });
    event.resized_size = lifetime
        .records()
        .any(|record| record.operation() == Operation::Reallocation)
        .then_some(lifetime.final_size());
    event
}

fn legacy_kind(operation: Operation) -> EventKind {
    match operation {
        Operation::Allocation => EventKind::Allocated,
        Operation::Reallocation => EventKind::Reallocated,
        Operation::Deallocation => EventKind::Deallocated,
        _ => unreachable!("only allocation operations are projected"),
    }
}

const fn legacy_heap(kind: seismograph::recorder::alloc::HeapKind) -> HeapKind {
    match kind {
        seismograph::recorder::alloc::HeapKind::General => HeapKind::General,
        seismograph::recorder::alloc::HeapKind::Bump => HeapKind::Bump,
        seismograph::recorder::alloc::HeapKind::Thread => HeapKind::Thread,
        _ => HeapKind::General,
    }
}
