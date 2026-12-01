// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::alloc::HeapKind;
use seismograph::recorder::event::{EventClass, EventClock, EventKind};
use seismograph::recorder::io::{IoOutcome, IoResourceKind};

use crate::{Column, EnumExt, Error};

pub(crate) fn column(name: &str) -> Column {
    const NAMES: &[&str] = &[
        "capture_duration_nanos",
        "clock",
        "ticks_per_second",
        "total_events",
        "lost_events",
        "enabled",
        "capture_backtraces",
        "event_sampling",
        "class",
        "thread_id",
        "name",
        "event_index",
        "stack_id",
        "sequence",
        "timestamp_ticks",
        "kind",
        "payload_kind",
        "object_id",
        "measurement",
        "allocation_id",
        "allocation_event_thread_id",
        "heap_id",
        "heap_kind",
        "freed_after_heap_release",
        "address",
        "size_bytes",
        "alignment_bytes",
        "old_address",
        "new_address",
        "old_size_bytes",
        "new_size_bytes",
        "runtime_id",
        "worker_id",
        "subject_id",
        "related_id",
        "runtime_value_0",
        "runtime_value_1",
        "io_operation_id",
        "io_resource_id",
        "io_buffer_id",
        "io_requested_bytes",
        "io_completed_bytes",
        "io_buffer_len",
        "io_buffer_span_count",
        "io_resource_kind",
        "io_outcome",
        "frame_index",
        "filename",
        "line",
        "column",
        "source_id",
        "schema_version",
        "data",
    ];
    NAMES
        .iter()
        .find(|&&known| known == name)
        .map_or_else(|| Column::new(name.to_owned()), |&known| Column::new(known))
}

pub(crate) fn clock(value: EventClock) -> Result<u8, Error> {
    Ok(value.code()?)
}

pub(crate) fn class(value: EventClass) -> Result<u8, Error> {
    Ok(value.code()?)
}

pub(crate) fn heap(value: HeapKind) -> Result<u8, Error> {
    Ok(value.code()?)
}

pub(crate) fn resource(value: IoResourceKind) -> Result<u8, Error> {
    Ok(value.code()?)
}

pub(crate) fn outcome(value: IoOutcome) -> Result<u8, Error> {
    Ok(value.code()?)
}

pub(crate) fn kind(value: EventKind) -> Result<u8, Error> {
    Ok(value.code()?)
}
