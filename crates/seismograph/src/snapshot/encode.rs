// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Snapshot sizing, stack interning, and wire encoding.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::Duration;

use super::{DecodedSnapshot, EVENT_PREFIX_LEN, FORMAT_VERSION, HEADER_LEN, MAGIC, SOURCE_HEADER_LEN, Snapshot, symbols};
use crate::Error;
use crate::recorder::alloc::HeapKind;
use crate::recorder::event::{Address, Event, EventClock, EventPayload};
use crate::recorder::io::BufferId;
use crate::recorder::runtime::TypeDescriptorId;
use crate::recorder::{EventSampling, MAX_EVENT_SAMPLING_ONE_IN, MAX_STACK_FRAMES, Policy};

pub(super) struct EncodedStacks<'a> {
    stacks: Vec<&'a [Address]>,
    ids: HashMap<&'a [Address], u32>,
}

impl<'a> EncodedStacks<'a> {
    fn new(events: &'a [Event]) -> Result<Self, Error> {
        let mut stacks = Vec::new();
        let mut ids = HashMap::new();
        for event in events {
            let stack = event.call_stack.as_slice();
            if stack.len() > MAX_STACK_FRAMES {
                return Err(Error::invalid_format());
            }
            if stack.is_empty() {
                continue;
            }
            if let Entry::Vacant(entry) = ids.entry(stack) {
                let id = snapshot_wire_count(stacks.len().checked_add(1).ok_or_else(Error::allocation_failed)?)?;
                stacks.push(stack);
                entry.insert(id);
            }
        }
        Ok(Self { stacks, ids })
    }

    fn id(&self, stack: &[Address]) -> u32 {
        if stack.is_empty() {
            0
        } else {
            *self
                .ids
                .get(stack)
                .expect("every nonempty event stack was interned while preparing this snapshot")
        }
    }
}

pub(super) fn snapshot_encoded_len(
    event_payload_lengths: impl IntoIterator<Item = usize>,
    stack_frame_counts: impl IntoIterator<Item = usize>,
    source_sizes: impl IntoIterator<Item = (usize, usize)>,
    thread_name_lengths: impl IntoIterator<Item = usize>,
    symbol_bytes: usize,
) -> Result<usize, Error> {
    let events_len = event_payload_lengths.into_iter().try_fold(0usize, |total, payload_len| {
        EVENT_PREFIX_LEN.checked_add(payload_len).and_then(|len| total.checked_add(len))
    });
    let stacks_len = stack_frame_counts.into_iter().try_fold(0usize, |total, frame_count| {
        1_usize
            .checked_add(frame_count.checked_mul(8)?)
            .and_then(|len| total.checked_add(len))
    });
    let sources_len = source_sizes.into_iter().try_fold(0usize, |total, (name_len, data_len)| {
        let len = SOURCE_HEADER_LEN.checked_add(name_len)?.checked_add(data_len)?;
        total.checked_add(len)
    });
    let threads_len = thread_name_lengths
        .into_iter()
        .try_fold(0usize, |total, name_len| total.checked_add(26)?.checked_add(name_len));
    HEADER_LEN
        .checked_add(threads_len.ok_or_else(Error::allocation_failed)?)
        .and_then(|len| len.checked_add(stacks_len?))
        .and_then(|len| len.checked_add(events_len?))
        .and_then(|len| len.checked_add(sources_len?))
        .and_then(|len| len.checked_add(symbol_bytes))
        .ok_or_else(Error::allocation_failed)
}

pub(super) fn snapshot_wire_count(value: usize) -> Result<u32, Error> {
    u32::try_from(value).map_err(|_error| Error::invalid_format())
}

pub(super) fn encode_snapshot(snapshot: &DecodedSnapshot) -> Result<Snapshot, Error> {
    encode_snapshot_with(
        snapshot,
        |snapshot, stacks| {
            // Owned symbol rows and strings already fit the address space.
            // #[gamma::skip(try.propagate_to_unwrap)]
            let symbol_bytes = symbols::encoded_len(&snapshot.symbols).ok_or_else(Error::allocation_failed)?;
            snapshot_encoded_len(
                snapshot.events.events.iter().map(|event| payload_encoded_len(event.payload)),
                stacks.stacks.iter().map(|stack| stack.len()),
                snapshot.sources.iter().map(|source| (source.name.len(), source.data.len())),
                snapshot.events.threads.iter().map(|thread| thread.name.len()),
                symbol_bytes,
            )
        },
        Snapshot::zeroed,
    )
}

pub(super) fn encode_snapshot_with(
    snapshot: &DecodedSnapshot,
    length: impl FnOnce(&DecodedSnapshot, &EncodedStacks<'_>) -> Result<usize, Error>,
    allocate: impl FnOnce(usize) -> Result<Snapshot, Error>,
) -> Result<Snapshot, Error> {
    encode_snapshot_with_counts(snapshot, length, allocate, |writer, count| {
        write_snapshot_count(count, |count| writer.u32(count))
    })
}

pub(super) fn encode_snapshot_with_counts(
    snapshot: &DecodedSnapshot,
    length: impl FnOnce(&DecodedSnapshot, &EncodedStacks<'_>) -> Result<usize, Error>,
    allocate: impl FnOnce(usize) -> Result<Snapshot, Error>,
    mut write_count: impl FnMut(&mut Writer<'_>, usize) -> Result<(), Error>,
) -> Result<Snapshot, Error> {
    let stacks = EncodedStacks::new(&snapshot.events.events)?;
    let len = length(snapshot, &stacks)?;
    let mut encoded = allocate(len)?;
    let mut writer = Writer::new(&mut encoded.bytes);
    // #[gamma::skip(try.propagate_to_unwrap, reason = "snapshot_encoded_len and zeroed provide the complete exact output buffer before this fixed-size write")]
    writer.write(&MAGIC)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "the exact encoded length includes this fixed version field")]
    writer.u16(FORMAT_VERSION)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "the exact encoded length includes this fixed reserved field")]
    writer.u16(0)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "the exact encoded length includes this fixed duration field")]
    writer.u64(snapshot_duration_nanos(snapshot.capture_duration))?;
    write_count(&mut writer, snapshot.events.threads.len())?;
    write_count(&mut writer, snapshot.events.events.len())?;
    write_count(&mut writer, snapshot.sources.len())?;
    write_count(&mut writer, stacks.stacks.len())?;
    encode_recording_policy(&mut writer, snapshot.events.recording.allocations)?;
    encode_recording_policy(&mut writer, snapshot.events.recording.general_events)?;
    encode_recording_policy(&mut writer, snapshot.events.recording.arc_dereferences)?;
    encode_recording_policy(&mut writer, snapshot.events.recording.runtime_tasks)?;
    encode_recording_policy(&mut writer, snapshot.events.recording.io)?;
    encode_recording_policy(&mut writer, snapshot.events.recording.cache)?;
    if snapshot.events.clock != EventClock::CURRENT {
        return Err(Error::invalid_format());
    }
    writer.u16(snapshot.events.clock.wire_value())?;
    writer.u16(0)?;
    writer.u64(snapshot.events.clock.ticks_per_second().ok_or_else(Error::invalid_format)?)?;
    for thread in &snapshot.events.threads {
        writer.u64(thread.thread_id.get())?;
        writer.u64(thread.total_events)?;
        writer.u64(thread.lost_events)?;
        let name_len = u16::try_from(thread.name.len()).map_err(|_error| Error::invalid_format())?;
        writer.u16(name_len)?;
        writer.write(thread.name.as_bytes())?;
    }
    for stack in &stacks.stacks {
        let frame_count = u8::try_from(stack.len()).map_err(|_error| Error::invalid_format())?;
        writer.u8(frame_count)?;
        for &frame in *stack {
            writer.u64(frame.get())?;
        }
    }
    for event in &snapshot.events.events {
        if !event.payload.is_valid_for(event.kind) {
            return Err(Error::invalid_format());
        }
        writer.u64(event.thread_id.get())?;
        writer.u64(event.sequence.get())?;
        writer.u64(event.timestamp.ticks())?;
        writer.u8(event.kind.wire_value())?;
        writer.u8(payload_tag(event.payload))?;
        writer.u32(stacks.id(&event.call_stack))?;
        encode_payload(event.payload, &mut writer)?;
    }
    for source in &snapshot.sources {
        writer.u64(source.id.get())?;
        writer.u16(source.schema_version)?;
        let name_len = u16::try_from(source.name.len()).map_err(|_error| Error::invalid_format())?;
        writer.u16(name_len)?;
        writer.u64(u64::try_from(source.data.len()).map_err(|_error| Error::invalid_format())?)?;
        writer.u32(0)?;
        writer.write(source.name.as_bytes())?;
        writer.write(&source.data)?;
    }
    symbols::encode(&snapshot.symbols, &mut writer)?;
    debug_assert!(writer.remaining().is_empty(), "encoded length accounts for every written field");
    Ok(encoded)
}

pub(super) fn encode_recording_policy(writer: &mut Writer<'_>, policy: Policy) -> Result<(), Error> {
    writer.u8(u8::from(policy.enabled))?;
    writer.u8(u8::from(policy.capture_backtraces))?;
    writer.u16(0)?;
    let sampling = u64::try_from(policy.event_sampling.get()).unwrap_or(
        // #[gamma::skip(expr.decrement, reason = "EventSampling::one_in caps this private-field type at 1048576, which always fits u64")]
        u64::MAX,
    );
    writer.u32(validated_sampling(sampling)?)
}

const fn payload_tag(payload: EventPayload) -> u8 {
    match payload {
        EventPayload::Object(_) => 1,
        EventPayload::Numeric(_) => 2,
        EventPayload::Allocation(_) => 3,
        EventPayload::Runtime(_) => 4,
        EventPayload::Io(_) => 5,
        EventPayload::Reallocation(_) => 6,
    }
}

pub(super) const fn payload_encoded_len(payload: EventPayload) -> usize {
    match payload {
        EventPayload::Object(_) => 8,
        EventPayload::Numeric(_) => 16,
        EventPayload::Allocation(_) => 49,
        EventPayload::Runtime(_) => 48,
        EventPayload::Io(_) => 54,
        EventPayload::Reallocation(_) => 57,
    }
}

pub(super) fn encode_payload(payload: EventPayload, writer: &mut Writer<'_>) -> Result<(), Error> {
    match payload {
        EventPayload::Object(object_id) => writer.u64(object_id.get())?,
        EventPayload::Numeric(payload) => {
            writer.u64(payload.object_id.get())?;
            writer.u64(payload.value)?;
        }
        EventPayload::Allocation(allocation) => {
            writer.u64(allocation.allocation_id.get())?;
            writer.u64(allocation.event_thread_id.get())?;
            writer.u64(allocation.heap_id.get())?;
            writer.u64(allocation.address.get())?;
            writer.u64(allocation.size)?;
            writer.u64(allocation.alignment)?;
            writer.u8(encode_heap_kind(allocation.heap_kind) | if allocation.freed_after_heap_release { 0x80 } else { 0 })?;
        }
        EventPayload::Runtime(runtime) => {
            writer.u64(runtime.runtime_id.get())?;
            writer.u64(runtime.type_id.map_or(0, TypeDescriptorId::get))?;
            writer.u64(runtime.subject_id)?;
            writer.u64(runtime.related_id)?;
            writer.u64(runtime.value_0)?;
            writer.u64(runtime.value_1)?;
        }
        EventPayload::Io(io) => {
            writer.u64(io.operation_id.get())?;
            writer.u64(io.resource_id.get())?;
            writer.u64(io.buffer_id.map_or(0, BufferId::get))?;
            writer.u64(io.requested_bytes)?;
            writer.u64(io.completed_bytes)?;
            writer.u64(io.buffer_len)?;
            writer.u32(io.buffer_span_count)?;
            writer.u8(io.resource_kind.wire_value())?;
            writer.u8(io.outcome.wire_value())?;
        }
        EventPayload::Reallocation(resize) => {
            writer.u64(resize.allocation_id.get())?;
            writer.u64(resize.heap_id.get())?;
            writer.u64(resize.old_address.get())?;
            writer.u64(resize.new_address.get())?;
            writer.u64(resize.old_size)?;
            writer.u64(resize.new_size)?;
            writer.u64(resize.alignment)?;
            writer.u8(encode_heap_kind(resize.heap_kind))?;
        }
    }
    Ok(())
}

const fn encode_heap_kind(kind: HeapKind) -> u8 {
    match kind {
        HeapKind::General => 1,
        HeapKind::Bump => 2,
        HeapKind::Thread => 3,
    }
}

pub(super) fn validated_sampling(value: u64) -> Result<u32, Error> {
    let value = snapshot_usize(value, MAX_EVENT_SAMPLING_ONE_IN)?;
    let sampling = EventSampling::one_in(value).ok_or_else(Error::invalid_format)?;
    u32::try_from(sampling.get()).map_err(|_error| Error::invalid_format())
}

fn snapshot_usize(value: u64, maximum: usize) -> Result<usize, Error> {
    if value > maximum as u64 {
        return Err(Error::invalid_format());
    }
    usize::try_from(value).map_err(|_error| Error::invalid_format())
}

pub(super) fn snapshot_duration_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

pub(super) fn write_snapshot_count(value: usize, write: impl FnOnce(u32) -> Result<(), Error>) -> Result<(), Error> {
    write(snapshot_wire_count(value)?)
}

pub(super) struct Writer<'a> {
    remaining: &'a mut [u8],
}

impl<'a> Writer<'a> {
    pub(super) fn new(bytes: &'a mut [u8]) -> Self {
        Self { remaining: bytes }
    }

    pub(super) fn remaining(&self) -> &[u8] {
        self.remaining
    }

    pub(super) fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let remaining = std::mem::take(&mut self.remaining);
        let Some((destination, tail)) = remaining.split_at_mut_checked(bytes.len()) else {
            return Err(Error::invalid_format());
        };
        destination.copy_from_slice(bytes);
        self.remaining = tail;
        Ok(())
    }

    pub(super) fn u8(&mut self, value: u8) -> Result<(), Error> {
        self.write(&[value])
    }

    pub(super) fn u16(&mut self, value: u16) -> Result<(), Error> {
        self.write(&value.to_le_bytes())
    }

    pub(super) fn u32(&mut self, value: u32) -> Result<(), Error> {
        self.write(&value.to_le_bytes())
    }

    pub(super) fn u64(&mut self, value: u64) -> Result<(), Error> {
        self.write(&value.to_le_bytes())
    }
}
