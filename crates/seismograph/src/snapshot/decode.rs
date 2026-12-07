// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Snapshot wire decoding and malformed-input validation.

use std::collections::HashSet;
use std::time::Duration;

use super::{
    DecodedSnapshot, EVENT_MIN_LEN, FORMAT_VERSION, MAGIC, SOURCE_HEADER_LEN, STACK_MIN_LEN, SourceId, SourceSnapshot, THREAD_FIXED_LEN,
    symbols,
};
use crate::Error;
use crate::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use crate::recorder::event::{
    Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use crate::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use crate::recorder::runtime::{RuntimeEvent, RuntimeId, TypeDescriptorId};
use crate::recorder::thread::{ThreadId, ThreadLog};
use crate::recorder::{EventSampling, MAX_STACK_FRAMES, Policies, Policy};

/// Decodes a seismograph snapshot.
///
/// # Errors
///
/// Returns an error when the bytes are malformed or use an unsupported format.
pub fn decode(bytes: &[u8]) -> Result<DecodedSnapshot, Error> {
    decode_reader(&mut Reader::new(bytes))
}

pub(super) fn decode_reader(reader: &mut Reader<'_>) -> Result<DecodedSnapshot, Error> {
    if reader.read(8)? != MAGIC {
        return Err(Error::invalid_format());
    }
    let format_version = reader.u16()?;
    if format_version != FORMAT_VERSION || reader.u16()? != 0 {
        return Err(Error::invalid_format());
    }
    let capture_duration = Duration::from_nanos(reader.u64()?);
    let thread_count = reader.u32()? as usize;
    let event_count = reader.u32()? as usize;
    let source_count = reader.u32()? as usize;
    let stack_count = reader.u32()? as usize;
    let recording = decode_recording_policies(reader)?;
    let clock = decode_clock(reader)?;

    // This bounds allocation; fixed-field reads also reject truncated rows.
    // #[gamma::skip(expr.decrement)]
    validate_count_fits(thread_count, reader.remaining().len(), THREAD_FIXED_LEN)?;
    let threads = decode_threads(reader, thread_count)?;

    // Every encoded stack is nonempty and contains at least one address.
    // #[gamma::skip(expr.decrement)]
    validate_count_fits(stack_count, reader.remaining().len(), STACK_MIN_LEN)?;
    let stacks = decode_stacks(reader, stack_count)?;

    // This bounds allocation; fixed-field reads also reject truncated rows.
    // #[gamma::skip(expr.decrement)]
    validate_count_fits(event_count, reader.remaining().len(), EVENT_MIN_LEN)?;
    let mut events = Vec::with_capacity(event_count);
    for _ in 0..event_count {
        let thread_id = ThreadId::new(reader.u64()?);
        let sequence = EventSequence::new(reader.u64()?);
        let (timestamp, kind, payload, stack_index) = decode_event(reader, stacks.len())?;
        let call_stack = stack_index.map_or_else(Vec::new, |index| stacks[index].clone());
        events.push(Event {
            thread_id,
            sequence,
            timestamp,
            kind,
            payload,
            call_stack,
        });
    }

    validate_count_fits(source_count, reader.remaining().len(), SOURCE_HEADER_LEN)?;
    let mut sources = Vec::with_capacity(source_count);
    let mut source_ids = HashSet::with_capacity(source_count);
    for _ in 0..source_count {
        let id = SourceId::from_raw(reader.u64()?).ok_or_else(Error::invalid_format)?;
        if !source_ids.insert(id) {
            return Err(Error::invalid_format());
        }
        let schema_version = reader.u16()?;
        let name_len = reader.u16()? as usize;
        let data_len = snapshot_usize(reader.u64()?, reader.remaining().len())?;
        if reader.u32()? != 0 {
            return Err(Error::invalid_format());
        }
        let name = std::str::from_utf8(reader.read(name_len)?)
            .map_err(|_error| Error::invalid_format())?
            .to_owned();
        let data = reader.read(data_len)?.to_vec();
        sources.push(SourceSnapshot {
            id,
            name,
            schema_version,
            data,
        });
    }
    let symbols = symbols::decode(reader)?;
    if !reader.remaining().is_empty() {
        return Err(Error::invalid_format());
    }

    let total_events = threads.iter().try_fold(0_u64, |total, thread| {
        total.checked_add(thread.total_events).ok_or_else(Error::invalid_format)
    })?;
    let lost_events = threads.iter().try_fold(0_u64, |total, thread| {
        total.checked_add(thread.lost_events).ok_or_else(Error::invalid_format)
    })?;
    Ok(DecodedSnapshot {
        capture_duration,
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

// #[gamma::skip(fn_value.ok, parameter.default_shadow, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
pub(super) fn validate_count_fits(count: usize, remaining_bytes: usize, minimum_item_bytes: usize) -> Result<(), Error> {
    debug_assert!(minimum_item_bytes != 0);
    if
    // #[gamma::skip(cond.always_false, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
    count > remaining_bytes / minimum_item_bytes {
        return
        // #[gamma::skip(result.err_to_ok, tag = "outofmem", reason = "November 4 campaign: this mutation exceeded the memory limit")]
        Err(Error::invalid_format());
    }
    Ok(())
}

pub(super) fn decode_recording_policies(reader: &mut Reader<'_>) -> Result<Policies, Error> {
    Ok(Policies {
        allocations: decode_recording_policy(reader)?,
        general_events: decode_recording_policy(reader)?,
        arc_dereferences: decode_recording_policy(reader)?,
        runtime_tasks: decode_recording_policy(reader)?,
        io: decode_recording_policy(reader)?,
        cache: decode_recording_policy(reader)?,
    })
}

pub(super) fn decode_recording_policy(reader: &mut Reader<'_>) -> Result<Policy, Error> {
    let enabled = reader.u8()?;
    let capture_backtraces = reader.u8()?;
    if enabled > 1 || capture_backtraces > 1 || reader.u16()? != 0 {
        return Err(Error::invalid_format());
    }
    let sampling = reader.u32()?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "u32 fits usize on the supported 32/64-bit targets; raw sampling-policy validation remains outside the guard")]
    let sampling = usize::try_from(sampling).map_err(|_error| Error::invalid_format())?;
    let event_sampling = EventSampling::one_in(sampling).ok_or_else(Error::invalid_format)?;
    Ok(Policy {
        enabled: enabled != 0,
        capture_backtraces: capture_backtraces != 0,
        event_sampling,
    })
}

pub(super) fn decode_clock(reader: &mut Reader<'_>) -> Result<EventClock, Error> {
    let clock = EventClock::from_wire_value(reader.u16()?).ok_or_else(Error::invalid_format)?;
    if reader.u16()? != 0 || clock != EventClock::ProcessMonotonic || reader.u64()? != 1_000_000_000 {
        return Err(Error::invalid_format());
    }
    Ok(clock)
}

pub(super) fn decode_stacks(reader: &mut Reader<'_>, count: usize) -> Result<Vec<Vec<Address>>, Error> {
    let mut stacks = Vec::with_capacity(count);
    for _ in 0..count {
        let frame_count = usize::from(reader.u8()?);
        if frame_count == 0 || frame_count > MAX_STACK_FRAMES {
            return Err(Error::invalid_format());
        }
        let mut stack = Vec::with_capacity(frame_count);
        for _ in 0..frame_count {
            stack.push(Address::new(reader.u64()?));
        }
        stacks.push(stack);
    }
    Ok(stacks)
}

pub(super) fn decode_event(
    reader: &mut Reader<'_>,
    stack_count: usize,
) -> Result<(EventTimestamp, EventKind, EventPayload, Option<usize>), Error> {
    let timestamp = EventTimestamp::from_ticks(reader.u64()?);
    let kind = EventKind::from_wire_value(reader.u8()?).ok_or_else(Error::invalid_format)?;
    let payload_tag = reader.u8()?;
    let stack_id = reader.u32()? as usize;
    let stack_index = match stack_id {
        0 => None,
        id if id <= stack_count => Some(id - 1),
        _ => return Err(Error::invalid_format()),
    };
    let payload = decode_payload(payload_tag, reader)?;
    validate_payload(kind, payload)?;
    Ok((timestamp, kind, payload, stack_index))
}

pub(super) fn decode_payload(tag: u8, reader: &mut Reader<'_>) -> Result<EventPayload, Error> {
    match tag {
        1 => Ok(EventPayload::Object(ObjectId::new(reader.u64()?))),
        2 => Ok(EventPayload::Numeric(NumericEvent {
            object_id: ObjectId::new(reader.u64()?),
            value: reader.u64()?,
        })),
        3 => {
            let allocation_id = AllocationId::new(reader.u64()?);
            let event_thread_id = EventThreadId::new(reader.u64()?);
            let heap_id = HeapId::new(reader.u64()?);
            let address = Address::new(reader.u64()?);
            let size = reader.u64()?;
            let alignment = reader.u64()?;
            let metadata = reader.u8()?;
            Ok(EventPayload::Allocation(Allocation {
                allocation_id,
                event_thread_id,
                heap_id,
                heap_kind: decode_heap_kind(metadata & 0x7f)?,
                freed_after_heap_release: metadata & 0x80 != 0,
                address,
                size,
                alignment,
            }))
        }
        4 => {
            let runtime_id = RuntimeId::from_raw(reader.u64()?).ok_or_else(Error::invalid_format)?;
            let type_id = TypeDescriptorId::from_raw(reader.u64()?);
            Ok(EventPayload::Runtime(RuntimeEvent {
                runtime_id,
                type_id,
                subject_id: reader.u64()?,
                related_id: reader.u64()?,
                value_0: reader.u64()?,
                value_1: reader.u64()?,
            }))
        }
        5 => {
            let operation_id = IoOperationId::from_raw(reader.u64()?).ok_or_else(Error::invalid_format)?;
            let resource_id = IoResourceId::from_raw(reader.u64()?).ok_or_else(Error::invalid_format)?;
            let buffer_id = match reader.u64()? {
                0 => None,
                // #[gamma::skip(try.propagate_to_unwrap, reason = "the zero arm was excluded and BufferId::from_raw accepts every nonzero u64")]
                value => Some(BufferId::from_raw(value).ok_or_else(Error::invalid_format)?),
            };
            let requested_bytes = reader.u64()?;
            let completed_bytes = reader.u64()?;
            let buffer_len = reader.u64()?;
            let buffer_span_count = reader.u32()?;
            let resource_kind = IoResourceKind::from_wire_value(reader.u8()?).ok_or_else(Error::invalid_format)?;
            let outcome = IoOutcome::from_wire_value(reader.u8()?).ok_or_else(Error::invalid_format)?;
            Ok(EventPayload::Io(IoEvent {
                operation_id,
                resource_id,
                buffer_id,
                requested_bytes,
                completed_bytes,
                buffer_len,
                buffer_span_count,
                resource_kind,
                outcome,
            }))
        }
        6 => Ok(EventPayload::Reallocation(Reallocation {
            allocation_id: AllocationId::new(reader.u64()?),
            heap_id: HeapId::new(reader.u64()?),
            old_address: Address::new(reader.u64()?),
            new_address: Address::new(reader.u64()?),
            old_size: reader.u64()?,
            new_size: reader.u64()?,
            alignment: reader.u64()?,
            heap_kind: decode_heap_kind(reader.u8()?)?,
        })),
        _ => Err(Error::invalid_format()),
    }
}

pub(super) fn validate_payload(kind: EventKind, payload: EventPayload) -> Result<(), Error> {
    if payload.is_valid_for(kind) {
        Ok(())
    } else {
        Err(Error::invalid_format())
    }
}

pub(super) fn snapshot_usize(value: u64, maximum: usize) -> Result<usize, Error> {
    if value > maximum as u64 {
        return Err(Error::invalid_format());
    }
    usize::try_from(value).map_err(|_error| Error::invalid_format())
}

pub(super) fn decode_threads(reader: &mut Reader<'_>, count: usize) -> Result<Vec<ThreadLog>, Error> {
    let mut threads = Vec::with_capacity(count);
    for _ in 0..count {
        threads.push(ThreadLog {
            thread_id: ThreadId::new(reader.u64()?),
            total_events: reader.u64()?,
            lost_events: reader.u64()?,
            name: {
                let len = usize::from(reader.u16()?);
                String::from_utf8(reader.read(len)?.to_vec()).map_err(|_error| Error::invalid_format())?
            },
        });
    }
    Ok(threads)
}

pub(super) fn decode_heap_kind(value: u8) -> Result<HeapKind, Error> {
    match value {
        1 => Ok(HeapKind::General),
        2 => Ok(HeapKind::Bump),
        3 => Ok(HeapKind::Thread),
        _ => Err(Error::invalid_format()),
    }
}

pub(super) struct Reader<'a> {
    remaining: &'a [u8],
    #[cfg(test)]
    pub(super) requested_bytes: usize,
}

impl<'a> Reader<'a> {
    pub(super) const fn new(bytes: &'a [u8]) -> Self {
        Self {
            remaining: bytes,
            #[cfg(test)]
            requested_bytes: 0,
        }
    }

    pub(super) const fn remaining(&self) -> &'a [u8] {
        self.remaining
    }

    pub(super) fn read(&mut self, len: usize) -> Result<&'a [u8], Error> {
        #[cfg(test)]
        {
            self.requested_bytes = self.requested_bytes.saturating_add(len);
        }
        let Some((value, remaining)) = self.remaining.split_at_checked(len) else {
            return Err(Error::invalid_format());
        };
        self.remaining = remaining;
        Ok(value)
    }

    pub(super) fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.read(1)?[0])
    }

    pub(super) fn u16(&mut self) -> Result<u16, Error> {
        let bytes = self.read(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    pub(super) fn u32(&mut self) -> Result<u32, Error> {
        let bytes = self.read(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub(super) fn u64(&mut self) -> Result<u64, Error> {
        let bytes = self.read(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }
}
