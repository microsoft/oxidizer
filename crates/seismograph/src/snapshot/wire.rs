// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Private Postcard data transfer objects and semantic validation.

use std::borrow::Cow;
use std::collections::HashSet;
use std::collections::hash_map::Entry;
use std::time::Duration;

use foldhash::{HashMap, HashMapExt};
use serde::{Deserialize, Serialize};

use super::{DecodedSnapshot, SourceId, SourceSnapshot, Symbol};
use crate::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use crate::recorder::event::{
    Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use crate::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use crate::recorder::runtime::{RuntimeEvent, RuntimeId};
use crate::recorder::thread::{ThreadId, ThreadLog};
use crate::recorder::{EventSampling, MAX_STACK_FRAMES, Policies, Policy};
use crate::{Error, Location};

#[derive(Deserialize, Serialize)]
pub(super) struct WireSnapshot<'a> {
    capture_duration_nanos: u64,
    clock: u16,
    recording: [WirePolicy; 6],
    #[serde(borrow)]
    threads: Vec<WireThread<'a>>,
    stacks: Vec<Vec<u64>>,
    #[serde(borrow)]
    locations: Vec<WireLocation<'a>>,
    events: Vec<WireEvent>,
    #[serde(borrow)]
    sources: Vec<WireSource<'a>>,
    #[serde(borrow)]
    symbols: Vec<WireSymbol<'a>>,
}

#[derive(Deserialize, Serialize)]
struct WireLocation<'a> {
    #[serde(borrow)]
    file: Cow<'a, str>,
    line: u32,
    column: u32,
}

#[derive(Deserialize, Serialize)]
struct WirePolicy {
    enabled: bool,
    capture_backtraces: bool,
    sampling: u32,
}

#[derive(Deserialize, Serialize)]
struct WireThread<'a> {
    id: u64,
    total_events: u64,
    lost_events: u64,
    #[serde(borrow)]
    name: Cow<'a, str>,
}

#[derive(Deserialize, Serialize)]
struct WireEvent {
    thread_id: u64,
    sequence: u64,
    timestamp: u64,
    kind: u8,
    stack_id: u32,
    location_id: u32,
    payload: WirePayload,
}

#[derive(Deserialize, Serialize)]
enum WirePayload {
    Object(u64),
    Numeric {
        object_id: u64,
        value: u64,
    },
    Allocation {
        allocation_id: u64,
        event_thread_id: u64,
        heap_id: u64,
        heap_kind: u8,
        freed_after_heap_release: bool,
        address: u64,
        size: u64,
        alignment: u64,
    },
    Runtime {
        runtime_id: u64,
        subject_id: u64,
        related_id: u64,
        value_0: u64,
        value_1: u64,
    },
    Io {
        operation_id: u64,
        resource_id: u64,
        buffer_id: Option<u64>,
        requested_bytes: u64,
        completed_bytes: u64,
        buffer_len: u64,
        buffer_span_count: u32,
        resource_kind: u8,
        outcome: u8,
    },
    Reallocation {
        allocation_id: u64,
        heap_id: u64,
        heap_kind: u8,
        old_address: u64,
        new_address: u64,
        old_size: u64,
        new_size: u64,
        alignment: u64,
    },
}

#[derive(Deserialize, Serialize)]
struct WireSource<'a> {
    id: u64,
    #[serde(borrow)]
    name: Cow<'a, str>,
    schema_version: u16,
    #[serde(borrow)]
    data: Cow<'a, [u8]>,
}

#[derive(Deserialize, Serialize)]
struct WireSymbol<'a> {
    address: u64,
    #[serde(borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow)]
    filename: Option<Cow<'a, str>>,
    line: Option<u32>,
    column: Option<u32>,
}

pub(super) fn from_snapshot(snapshot: &DecodedSnapshot) -> Result<WireSnapshot<'_>, Error> {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; constructing more than u32::MAX threads requires prohibitive memory.")]
    validate_count(snapshot.events.threads.len())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; constructing more than u32::MAX events requires prohibitive memory.")]
    validate_count(snapshot.events.events.len())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; constructing more than u32::MAX sources requires prohibitive memory.")]
    validate_count(snapshot.sources.len())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; constructing more than u32::MAX symbols requires prohibitive memory.")]
    validate_count(snapshot.symbols.len())?;
    if snapshot.events.clock != EventClock::CURRENT {
        return Err(Error::invalid_format());
    }

    let mut stacks = Vec::new();
    let mut stack_ids = HashMap::new();
    let mut locations = Vec::new();
    let mut location_by_ptr = HashMap::<usize, u32>::new();
    let mut location_by_key = HashMap::<(&str, u32, u32), u32>::new();
    let mut events = Vec::with_capacity(snapshot.events.events.len());
    for event in &snapshot.events.events {
        if !event.payload.is_valid_for(event.kind) || event.call_stack.len() > MAX_STACK_FRAMES {
            return Err(Error::invalid_format());
        }
        let stack_id = if event.call_stack.is_empty() {
            0
        } else {
            match stack_ids.entry(event.call_stack.as_slice()) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    // #[gamma::skip(try.propagate_to_unwrap, reason = "A Vec cannot contain enough unique stacks to reach either overflow without first exhausting memory.")]
                    let id = wire_count(stacks.len().checked_add(1).ok_or_else(Error::allocation_failed)?)?;
                    stacks.push(event.call_stack.iter().map(|frame| frame.get()).collect());
                    entry.insert(id);
                    id
                }
            }
        };
        let location_id = match &event.location {
            None => 0,
            Some(location) => intern_location(location, &mut locations, &mut location_by_ptr, &mut location_by_key)?,
        };
        events.push(WireEvent {
            thread_id: event.thread_id.get(),
            sequence: event.sequence.get(),
            timestamp: event.timestamp.ticks(),
            kind: event.kind.wire_value(),
            stack_id,
            location_id,
            payload: WirePayload::from(event.payload),
        });
    }
    let mut source_ids = HashSet::with_capacity(snapshot.sources.len());
    let mut sources = Vec::with_capacity(snapshot.sources.len());
    for source in &snapshot.sources {
        if !source_ids.insert(source.id) {
            return Err(Error::invalid_format());
        }
        sources.push(WireSource {
            id: source.id.get(),
            name: Cow::Borrowed(&source.name),
            schema_version: source.schema_version,
            data: Cow::Borrowed(&source.data),
        });
    }

    let mut previous_address = 0;
    let mut symbols = Vec::with_capacity(snapshot.symbols.len());
    for symbol in &snapshot.symbols {
        if symbol.address.get() <= previous_address {
            return Err(Error::invalid_format());
        }
        previous_address = symbol.address.get();
        symbols.push(WireSymbol {
            address: symbol.address.get(),
            name: symbol.name.as_deref().map(Cow::Borrowed),
            filename: symbol.filename.as_deref().map(Cow::Borrowed),
            line: symbol.line,
            column: symbol.column,
        });
    }

    Ok(WireSnapshot {
        capture_duration_nanos: u64::try_from(snapshot.capture_duration.as_nanos()).unwrap_or(u64::MAX),
        clock: snapshot.events.clock.wire_value(),
        recording: [
            WirePolicy::from(snapshot.events.recording.allocations),
            WirePolicy::from(snapshot.events.recording.general_events),
            WirePolicy::from(snapshot.events.recording.arc_dereferences),
            WirePolicy::from(snapshot.events.recording.runtime_tasks),
            WirePolicy::from(snapshot.events.recording.io),
            WirePolicy::from(snapshot.events.recording.cache),
        ],
        threads: snapshot
            .events
            .threads
            .iter()
            .map(|thread| WireThread {
                id: thread.thread_id.get(),
                total_events: thread.total_events,
                lost_events: thread.lost_events,
                name: Cow::Borrowed(&thread.name),
            })
            .collect(),
        stacks,
        locations,
        events,
        sources,
        symbols,
    })
}

fn intern_location<'a>(
    location: &'a Location,
    locations: &mut Vec<WireLocation<'a>>,
    by_ptr: &mut HashMap<usize, u32>,
    by_key: &mut HashMap<(&'a str, u32, u32), u32>,
) -> Result<u32, Error> {
    if let Some(addr) = location.static_addr() {
        if let Some(&id) = by_ptr.get(&addr) {
            return Ok(id);
        }
        let id = intern_location_by_key(location, locations, by_key)?;
        // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "by_ptr is a pointer-identity memoization cache over by_key; skipping insertion falls back to by_key and yields the exact same deduplicated IDs.")]
        by_ptr.insert(addr, id);
        return Ok(id);
    }
    intern_location_by_key(location, locations, by_key)
}

fn intern_location_by_key<'a>(
    location: &'a Location,
    locations: &mut Vec<WireLocation<'a>>,
    by_key: &mut HashMap<(&'a str, u32, u32), u32>,
) -> Result<u32, Error> {
    let key = (location.file(), location.line(), location.column());
    match by_key.entry(key) {
        Entry::Occupied(entry) => Ok(*entry.get()),
        Entry::Vacant(entry) => {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "A Vec cannot contain enough unique locations to reach either overflow without first exhausting memory.")]
            let id = wire_count(locations.len().checked_add(1).ok_or_else(Error::allocation_failed)?)?;
            locations.push(WireLocation {
                file: Cow::Borrowed(key.0),
                line: key.1,
                column: key.2,
            });
            entry.insert(id);
            Ok(id)
        }
    }
}

pub(super) fn into_snapshot(wire: WireSnapshot<'_>) -> Result<DecodedSnapshot, Error> {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; decoding more than u32::MAX threads requires prohibitive memory.")]
    validate_count(wire.threads.len())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; decoding more than u32::MAX stacks requires prohibitive memory.")]
    validate_count(wire.stacks.len())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; decoding more than u32::MAX locations requires prohibitive memory.")]
    validate_count(wire.locations.len())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; decoding more than u32::MAX events requires prohibitive memory.")]
    validate_count(wire.events.len())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; decoding more than u32::MAX sources requires prohibitive memory.")]
    validate_count(wire.sources.len())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The count validator has direct u32 boundary tests; decoding more than u32::MAX symbols requires prohibitive memory.")]
    validate_count(wire.symbols.len())?;

    let clock = EventClock::from_wire_value(wire.clock).ok_or_else(Error::invalid_format)?;
    if clock != EventClock::CURRENT {
        return Err(Error::invalid_format());
    }
    let [allocations, general_events, arc_dereferences, runtime_tasks, io, cache] = wire.recording;
    let recording = Policies {
        allocations: allocations.try_into()?,
        general_events: general_events.try_into()?,
        arc_dereferences: arc_dereferences.try_into()?,
        runtime_tasks: runtime_tasks.try_into()?,
        io: io.try_into()?,
        cache: cache.try_into()?,
    };

    let stacks = decode_stacks(wire.stacks)?;
    let locations = decode_locations(wire.locations);
    let events = decode_events(wire.events, &stacks, &locations)?;
    let sources = decode_sources(wire.sources)?;
    let symbols = decode_symbols(wire.symbols)?;
    let (threads, total_events, lost_events) = decode_threads(wire.threads)?;

    Ok(DecodedSnapshot {
        capture_duration: Duration::from_nanos(wire.capture_duration_nanos),
        events: Events {
            clock,
            total_events,
            lost_events,
            recording,
            threads,
            events,
        },
        sources,
        symbols,
    })
}

fn decode_stacks(stacks: Vec<Vec<u64>>) -> Result<Vec<Vec<Address>>, Error> {
    stacks
        .into_iter()
        .map(|stack| {
            if stack.is_empty() || stack.len() > MAX_STACK_FRAMES {
                return Err(Error::invalid_format());
            }
            Ok(stack.into_iter().map(Address::new).collect())
        })
        .collect()
}

fn decode_locations(locations: Vec<WireLocation<'_>>) -> Vec<Location> {
    locations
        .into_iter()
        .map(|location| Location::new(location.file.as_ref(), location.line, location.column))
        .collect()
}

fn decode_events(events: Vec<WireEvent>, stacks: &[Vec<Address>], locations: &[Location]) -> Result<Vec<Event>, Error> {
    events
        .into_iter()
        .map(|event| {
            let kind = EventKind::from_wire_value(event.kind).ok_or_else(Error::invalid_format)?;
            let payload: EventPayload = event.payload.try_into()?;
            if !payload.is_valid_for(kind) {
                return Err(Error::invalid_format());
            }
            let call_stack = match event.stack_id {
                0 => Vec::new(),
                id => stacks
                    // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "A nonzero u32 stack ID always converts to usize on every supported 32-bit and 64-bit target.")]
                    .get(usize::try_from(id - 1).map_err(|_error| Error::invalid_format())?)
                    .ok_or_else(Error::invalid_format)?
                    .clone(),
            };
            let location = match event.location_id {
                0 => None,
                id => Some(
                    locations
                        // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "A nonzero u32 location ID always converts to usize on every supported 32-bit and 64-bit target.")]
                        .get(usize::try_from(id - 1).map_err(|_error| Error::invalid_format())?)
                        .ok_or_else(Error::invalid_format)?
                        .clone(),
                ),
            };
            Ok(Event {
                thread_id: ThreadId::new(event.thread_id),
                sequence: EventSequence::new(event.sequence),
                timestamp: EventTimestamp::from_ticks(event.timestamp),
                kind,
                payload,
                call_stack,
                location,
            })
        })
        .collect()
}

fn decode_sources(sources: Vec<WireSource<'_>>) -> Result<Vec<SourceSnapshot>, Error> {
    let mut source_ids = HashSet::with_capacity(sources.len());
    sources
        .into_iter()
        .map(|source| {
            let id = SourceId::from_raw(source.id).ok_or_else(Error::invalid_format)?;
            if !source_ids.insert(id) {
                return Err(Error::invalid_format());
            }
            Ok(SourceSnapshot {
                id,
                name: source.name.into_owned(),
                schema_version: source.schema_version,
                data: source.data.into_owned(),
            })
        })
        .collect()
}

fn decode_symbols(symbols: Vec<WireSymbol<'_>>) -> Result<Vec<Symbol>, Error> {
    let mut previous_address = 0;
    symbols
        .into_iter()
        .map(|symbol| {
            if symbol.address <= previous_address {
                return Err(Error::invalid_format());
            }
            previous_address = symbol.address;
            Ok(Symbol {
                address: Address::new(symbol.address),
                name: symbol.name.map(Cow::into_owned),
                filename: symbol.filename.map(Cow::into_owned),
                line: symbol.line,
                column: symbol.column,
            })
        })
        .collect()
}

fn decode_threads(threads: Vec<WireThread<'_>>) -> Result<(Vec<ThreadLog>, u64, u64), Error> {
    let threads = threads
        .into_iter()
        .map(|thread| ThreadLog {
            thread_id: ThreadId::new(thread.id),
            total_events: thread.total_events,
            lost_events: thread.lost_events,
            name: thread.name.into_owned(),
        })
        .collect::<Vec<_>>();
    let total_events = threads.iter().try_fold(0_u64, |total, thread| {
        total.checked_add(thread.total_events).ok_or_else(Error::invalid_format)
    })?;
    let lost_events = threads.iter().try_fold(0_u64, |total, thread| {
        total.checked_add(thread.lost_events).ok_or_else(Error::invalid_format)
    })?;
    Ok((threads, total_events, lost_events))
}

impl From<Policy> for WirePolicy {
    fn from(value: Policy) -> Self {
        Self {
            enabled: value.enabled,
            capture_backtraces: value.capture_backtraces,
            sampling: u32::try_from(value.event_sampling.get()).expect("EventSampling always fits its documented 20-bit wire range"),
        }
    }
}

impl TryFrom<WirePolicy> for Policy {
    type Error = Error;

    fn try_from(value: WirePolicy) -> Result<Self, Self::Error> {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "A u32 sampling value always converts to usize on every supported 32-bit and 64-bit target.")]
        let sampling = usize::try_from(value.sampling).map_err(|_error| Error::invalid_format())?;
        Ok(Self {
            enabled: value.enabled,
            capture_backtraces: value.capture_backtraces,
            event_sampling: EventSampling::one_in(sampling).ok_or_else(Error::invalid_format)?,
        })
    }
}

impl From<EventPayload> for WirePayload {
    fn from(value: EventPayload) -> Self {
        match value {
            EventPayload::Object(id) => Self::Object(id.get()),
            EventPayload::Numeric(value) => Self::Numeric {
                object_id: value.object_id.get(),
                value: value.value,
            },
            EventPayload::Allocation(value) => Self::Allocation {
                allocation_id: value.allocation_id.get(),
                event_thread_id: value.event_thread_id.get(),
                heap_id: value.heap_id.get(),
                heap_kind: heap_kind(value.heap_kind),
                freed_after_heap_release: value.freed_after_heap_release,
                address: value.address.get(),
                size: value.size,
                alignment: value.alignment,
            },
            EventPayload::Runtime(value) => Self::Runtime {
                runtime_id: value.runtime_id.get(),
                subject_id: value.subject_id,
                related_id: value.related_id,
                value_0: value.value_0,
                value_1: value.value_1,
            },
            EventPayload::Io(value) => Self::Io {
                operation_id: value.operation_id.get(),
                resource_id: value.resource_id.get(),
                buffer_id: value.buffer_id.map(BufferId::get),
                requested_bytes: value.requested_bytes,
                completed_bytes: value.completed_bytes,
                buffer_len: value.buffer_len,
                buffer_span_count: value.buffer_span_count,
                resource_kind: value.resource_kind.wire_value(),
                outcome: value.outcome.wire_value(),
            },
            EventPayload::Reallocation(value) => Self::Reallocation {
                allocation_id: value.allocation_id.get(),
                heap_id: value.heap_id.get(),
                heap_kind: heap_kind(value.heap_kind),
                old_address: value.old_address.get(),
                new_address: value.new_address.get(),
                old_size: value.old_size,
                new_size: value.new_size,
                alignment: value.alignment,
            },
        }
    }
}

impl TryFrom<WirePayload> for EventPayload {
    type Error = Error;

    fn try_from(value: WirePayload) -> Result<Self, Self::Error> {
        match value {
            WirePayload::Object(id) => Ok(Self::Object(ObjectId::new(id))),
            WirePayload::Numeric { object_id, value } => Ok(Self::Numeric(NumericEvent {
                object_id: ObjectId::new(object_id),
                value,
            })),
            WirePayload::Allocation {
                allocation_id,
                event_thread_id,
                heap_id,
                heap_kind,
                freed_after_heap_release,
                address,
                size,
                alignment,
            } => Ok(Self::Allocation(Allocation {
                allocation_id: AllocationId::new(allocation_id),
                event_thread_id: EventThreadId::new(event_thread_id),
                heap_id: HeapId::new(heap_id),
                heap_kind: decode_heap_kind(heap_kind)?,
                freed_after_heap_release,
                address: Address::new(address),
                size,
                alignment,
            })),
            WirePayload::Runtime {
                runtime_id,
                subject_id,
                related_id,
                value_0,
                value_1,
            } => Ok(Self::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(runtime_id).ok_or_else(Error::invalid_format)?,
                subject_id,
                related_id,
                value_0,
                value_1,
            })),
            WirePayload::Io {
                operation_id,
                resource_id,
                buffer_id,
                requested_bytes,
                completed_bytes,
                buffer_len,
                buffer_span_count,
                resource_kind,
                outcome,
            } => Ok(Self::Io(IoEvent {
                operation_id: IoOperationId::from_raw(operation_id).ok_or_else(Error::invalid_format)?,
                resource_id: IoResourceId::from_raw(resource_id).ok_or_else(Error::invalid_format)?,
                buffer_id: match buffer_id {
                    Some(buffer_id) => Some(BufferId::from_raw(buffer_id).ok_or_else(Error::invalid_format)?),
                    None => None,
                },
                requested_bytes,
                completed_bytes,
                buffer_len,
                buffer_span_count,
                resource_kind: IoResourceKind::from_wire_value(resource_kind).ok_or_else(Error::invalid_format)?,
                outcome: IoOutcome::from_wire_value(outcome).ok_or_else(Error::invalid_format)?,
            })),
            WirePayload::Reallocation {
                allocation_id,
                heap_id,
                heap_kind,
                old_address,
                new_address,
                old_size,
                new_size,
                alignment,
            } => Ok(Self::Reallocation(Reallocation {
                allocation_id: AllocationId::new(allocation_id),
                heap_id: HeapId::new(heap_id),
                heap_kind: decode_heap_kind(heap_kind)?,
                old_address: Address::new(old_address),
                new_address: Address::new(new_address),
                old_size,
                new_size,
                alignment,
            })),
        }
    }
}

fn validate_count(value: usize) -> Result<(), Error> {
    let _ = wire_count(value)?;
    Ok(())
}

fn wire_count(value: usize) -> Result<u32, Error> {
    u32::try_from(value).map_err(|_error| Error::invalid_format())
}

const fn heap_kind(value: HeapKind) -> u8 {
    match value {
        HeapKind::General => 1,
        HeapKind::Bump => 2,
        HeapKind::Thread => 3,
    }
}

fn decode_heap_kind(value: u8) -> Result<HeapKind, Error> {
    match value {
        1 => Ok(HeapKind::General),
        2 => Ok(HeapKind::Bump),
        3 => Ok(HeapKind::Thread),
        _ => Err(Error::invalid_format()),
    }
}

#[cfg(test)]
impl WireSnapshot<'_> {
    pub(super) fn stack_count(&self) -> usize {
        self.stacks.len()
    }

    pub(super) fn event_stack_ids(&self) -> Vec<u32> {
        self.events.iter().map(|event| event.stack_id).collect()
    }

    pub(super) fn location_count(&self) -> usize {
        self.locations.len()
    }

    pub(super) fn event_location_ids(&self) -> Vec<u32> {
        self.events.iter().map(|event| event.location_id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot_with_event(payload: EventPayload, kind: EventKind) -> DecodedSnapshot {
        DecodedSnapshot {
            events: Events {
                clock: EventClock::CURRENT,
                events: vec![Event {
                    thread_id: ThreadId::new(1),
                    sequence: EventSequence::new(1),
                    timestamp: EventTimestamp::from_ticks(1),
                    kind,
                    payload,
                    call_stack: vec![Address::new(17)],
                    location: None,
                }],
                ..Events::default()
            },
            ..DecodedSnapshot::default()
        }
    }

    #[test]
    fn semantic_validation_rejects_bad_stacks_sources_and_symbols() {
        let snapshot = snapshot_with_event(EventPayload::Object(ObjectId::new(1)), EventKind::MutexAccess);

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.stacks[0].clear();
        into_snapshot(wire).unwrap_err();

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.stacks[0] = vec![1; MAX_STACK_FRAMES + 1];
        into_snapshot(wire).unwrap_err();

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.events[0].stack_id = 2;
        into_snapshot(wire).unwrap_err();

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.events[0].location_id = 1;
        into_snapshot(wire).unwrap_err();

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.events[0].kind = u8::MAX;
        into_snapshot(wire).unwrap_err();

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.sources = vec![
            WireSource {
                id: 1,
                name: Cow::Borrowed("first"),
                schema_version: 1,
                data: Cow::Borrowed(&[]),
            },
            WireSource {
                id: 1,
                name: Cow::Borrowed("duplicate"),
                schema_version: 1,
                data: Cow::Borrowed(&[]),
            },
        ];
        into_snapshot(wire).unwrap_err();

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.sources = vec![WireSource {
            id: 0,
            name: Cow::Borrowed("invalid"),
            schema_version: 1,
            data: Cow::Borrowed(&[]),
        }];
        into_snapshot(wire).unwrap_err();

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.symbols = vec![
            WireSymbol {
                address: 2,
                name: None,
                filename: None,
                line: None,
                column: None,
            },
            WireSymbol {
                address: 1,
                name: None,
                filename: None,
                line: None,
                column: None,
            },
        ];
        into_snapshot(wire).unwrap_err();

        let mut wire = from_snapshot(&snapshot).unwrap();
        wire.symbols = vec![
            WireSymbol {
                address: 1,
                name: None,
                filename: None,
                line: None,
                column: None,
            },
            WireSymbol {
                address: 1,
                name: None,
                filename: None,
                line: None,
                column: None,
            },
        ];
        into_snapshot(wire).unwrap_err();
    }

    #[test]
    fn boundary_values_round_trip() {
        let mut event = snapshot_with_event(EventPayload::Object(ObjectId::new(1)), EventKind::MutexAccess)
            .events
            .events
            .into_iter()
            .next()
            .unwrap();
        event.call_stack = vec![Address::new(1); MAX_STACK_FRAMES];
        let snapshot = DecodedSnapshot {
            events: Events {
                clock: EventClock::CURRENT,
                events: vec![event],
                ..Events::default()
            },
            symbols: vec![Symbol::new(Address::new(1))],
            ..DecodedSnapshot::default()
        };

        assert_eq!(into_snapshot(from_snapshot(&snapshot).unwrap()).unwrap(), snapshot);
    }

    #[test]
    fn invalid_clock_policies_and_thread_totals_are_rejected() {
        let snapshot = snapshot_with_event(EventPayload::Object(ObjectId::new(1)), EventKind::MutexAccess);

        for clock in [0, u16::MAX] {
            let mut wire = from_snapshot(&snapshot).unwrap();
            wire.clock = clock;
            into_snapshot(wire).unwrap_err();
        }

        for index in 0..6 {
            let mut wire = from_snapshot(&snapshot).unwrap();
            wire.recording[index].sampling = 0;
            into_snapshot(wire).unwrap_err();
        }

        for (total_events, lost_events) in [(u64::MAX, 0), (0, u64::MAX)] {
            let mut wire = from_snapshot(&snapshot).unwrap();
            wire.threads = vec![
                WireThread {
                    id: 1,
                    total_events,
                    lost_events,
                    name: Cow::Borrowed("first"),
                },
                WireThread {
                    id: 2,
                    total_events: u64::from(total_events != 0),
                    lost_events: u64::from(lost_events != 0),
                    name: Cow::Borrowed("second"),
                },
            ];
            into_snapshot(wire).unwrap_err();
        }
    }

    #[test]
    fn invalid_payload_identifiers_and_enums_are_rejected() {
        let allocation = Allocation {
            allocation_id: AllocationId::new(1),
            event_thread_id: EventThreadId::new(2),
            heap_id: HeapId::new(3),
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: Address::new(4),
            size: 5,
            alignment: 8,
        };
        let allocation_snapshot = snapshot_with_event(EventPayload::Allocation(allocation), EventKind::Allocation);
        let mut allocation_wire = from_snapshot(&allocation_snapshot).unwrap();
        let WirePayload::Allocation { heap_kind, .. } = &mut allocation_wire.events[0].payload else {
            panic!("allocation event must retain its payload");
        };
        *heap_kind = 0;
        into_snapshot(allocation_wire).unwrap_err();

        let reallocation_snapshot = snapshot_with_event(
            EventPayload::Reallocation(Reallocation::from_allocation(allocation, Address::new(6))),
            EventKind::Reallocation,
        );
        let mut reallocation_wire = from_snapshot(&reallocation_snapshot).unwrap();
        let WirePayload::Reallocation { heap_kind, .. } = &mut reallocation_wire.events[0].payload else {
            panic!("reallocation event must retain its payload");
        };
        *heap_kind = 0;
        into_snapshot(reallocation_wire).unwrap_err();

        let runtime = snapshot_with_event(
            EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                subject_id: 2,
                related_id: 3,
                value_0: 4,
                value_1: 5,
            }),
            EventKind::TaskSpawned,
        );
        let mut runtime_wire = from_snapshot(&runtime).unwrap();
        let WirePayload::Runtime { runtime_id, .. } = &mut runtime_wire.events[0].payload else {
            panic!("runtime event must retain its payload");
        };
        *runtime_id = 0;
        into_snapshot(runtime_wire).unwrap_err();

        let io = snapshot_with_event(
            EventPayload::Io(IoEvent {
                operation_id: IoOperationId::from_raw(1).unwrap(),
                resource_id: IoResourceId::from_raw(2).unwrap(),
                buffer_id: None,
                requested_bytes: 3,
                completed_bytes: 4,
                buffer_len: 5,
                buffer_span_count: 6,
                resource_kind: IoResourceKind::File,
                outcome: IoOutcome::Success,
            }),
            EventKind::IoReadFinished,
        );
        for mutate in 0..4 {
            let mut wire = from_snapshot(&io).unwrap();
            let WirePayload::Io {
                operation_id,
                resource_id,
                resource_kind,
                outcome,
                ..
            } = &mut wire.events[0].payload
            else {
                panic!("I/O event must retain its payload");
            };
            match mutate {
                0 => *operation_id = 0,
                1 => *resource_id = 0,
                2 => *resource_kind = u8::MAX,
                3 => *outcome = u8::MAX,
                _ => unreachable!(),
            }
            into_snapshot(wire).unwrap_err();
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn wire_count_boundaries_are_validated() {
        validate_count(u32::MAX as usize).unwrap();
        validate_count(u32::MAX as usize + 1).unwrap_err();
    }

    #[test]
    fn optional_identifiers_reject_explicit_zero_values() {
        let io = snapshot_with_event(
            EventPayload::Io(IoEvent {
                operation_id: IoOperationId::from_raw(1).unwrap(),
                resource_id: IoResourceId::from_raw(2).unwrap(),
                buffer_id: None,
                requested_bytes: 3,
                completed_bytes: 4,
                buffer_len: 5,
                buffer_span_count: 6,
                resource_kind: IoResourceKind::File,
                outcome: IoOutcome::Success,
            }),
            EventKind::IoReadFinished,
        );
        let mut wire = from_snapshot(&io).unwrap();
        let WirePayload::Io { buffer_id, .. } = &mut wire.events[0].payload else {
            panic!("I/O event must retain its payload");
        };
        *buffer_id = Some(0);
        into_snapshot(wire).unwrap_err();
    }
}
