// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;
use std::sync::Arc;

use duckdb::arrow::array::{ArrayBuilder, ArrayRef, BooleanBuilder, UInt8Builder, UInt32Builder, UInt64Builder};
use duckdb::arrow::record_batch::RecordBatch;
use duckdb::{Appender, Connection};
use seismograph::recorder::event::{Address, EventClass, EventPayload};
use seismograph::recorder::io::BufferId;
use seismograph::recorder::runtime::WorkerId;
use seismograph_model::{EventCollection, EventRef};

use crate::{Error, names};

const BATCH_SIZE: usize = 16_384;

pub(super) fn append<'a>(connection: &Connection, events: &'a EventCollection) -> Result<BTreeMap<u64, &'a [Address]>, Error> {
    let mut stacks = BTreeMap::new();
    let mut allocations = Writer::new(connection, "allocations", PayloadColumns::Allocation(Box::default()))?;
    let mut runtime = Writer::new(connection, "runtime", PayloadColumns::Runtime(Box::default()))?;
    let mut io = Writer::new(connection, "io", PayloadColumns::Io(Box::default()))?;
    let mut cache = Writer::new(connection, "cache", PayloadColumns::Object(ObjectColumns::default()))?;
    let mut general = Writer::new(connection, "general", PayloadColumns::Object(ObjectColumns::default()))?;
    for event in events.iter() {
        let writer = match event.kind().class() {
            EventClass::Allocation => &mut allocations,
            EventClass::RuntimeTask => &mut runtime,
            EventClass::Io => &mut io,
            EventClass::Cache => &mut cache,
            EventClass::General | EventClass::ArcDereference => &mut general,
            _ => return Err(Error::message("unsupported event class")),
        };
        let stack_id = event.stack_id().map(|id| id.get());
        if let (Some(stack_id), Some(stack)) = (stack_id, event.stack()) {
            stacks.entry(stack_id).or_insert(stack);
        }
        writer.push(event.id().get(), &event, stack_id)?;
    }
    for writer in [allocations, runtime, io, cache, general] {
        writer.finish()?;
    }
    Ok(stacks)
}

struct Writer<'a> {
    appender: Appender<'a>,
    table: &'static str,
    common: CommonColumns,
    payload: PayloadColumns,
}

impl<'a> Writer<'a> {
    fn new(connection: &'a Connection, table: &'static str, payload: PayloadColumns) -> Result<Self, Error> {
        Ok(Self {
            appender: connection.appender(table).map_err(Error::database)?,
            table,
            common: CommonColumns::default(),
            payload,
        })
    }

    fn push(&mut self, index: u64, event: &EventRef<'_>, stack_id: Option<u64>) -> Result<(), Error> {
        let payload_kind = self.payload.push(event.payload())?;
        self.common.event_index.append_value(index);
        self.common.thread_id.append_value(event.thread_id().get());
        self.common.sequence.append_value(event.sequence().get());
        self.common.timestamp_ticks.append_value(event.timestamp().ticks());
        self.common.class.append_value(names::class(event.kind().class())?);
        self.common.kind.append_value(names::kind(event.kind())?);
        self.common.payload_kind.append_value(payload_kind);
        self.common.stack_id.append_option(stack_id);
        if self.common.event_index.len() == BATCH_SIZE {
            self.append_batch()?;
        }
        Ok(())
    }

    fn append_batch(&mut self) -> Result<(), Error> {
        let len = self.common.event_index.len();
        if len == 0 {
            return Ok(());
        }
        let mut columns: Vec<(&str, ArrayRef)> = vec![
            ("event_index", Arc::new(self.common.event_index.finish())),
            ("thread_id", Arc::new(self.common.thread_id.finish())),
            ("sequence", Arc::new(self.common.sequence.finish())),
            ("timestamp_ticks", Arc::new(self.common.timestamp_ticks.finish())),
            ("class", Arc::new(self.common.class.finish())),
            ("kind", Arc::new(self.common.kind.finish())),
            ("payload_kind", Arc::new(self.common.payload_kind.finish())),
            ("stack_id", Arc::new(self.common.stack_id.finish())),
        ];
        self.payload.finish(&mut columns);
        let batch =
            RecordBatch::try_from_iter(columns).map_err(|source| Error::caused(format!("failed to build {} batch", self.table), source))?;
        self.appender.append_record_batch(batch).map_err(Error::database)
    }

    fn finish(mut self) -> Result<(), Error> {
        self.append_batch()?;
        self.appender
            .flush()
            .map_err(|source| Error::caused(format!("failed to flush {}", self.table), source))
    }
}

#[derive(Default)]
struct CommonColumns {
    event_index: UInt64Builder,
    thread_id: UInt64Builder,
    sequence: UInt64Builder,
    timestamp_ticks: UInt64Builder,
    class: UInt8Builder,
    kind: UInt8Builder,
    payload_kind: UInt8Builder,
    stack_id: UInt64Builder,
}

enum PayloadColumns {
    Object(ObjectColumns),
    Allocation(Box<AllocationColumns>),
    Runtime(Box<RuntimeColumns>),
    Io(Box<IoColumns>),
}

impl PayloadColumns {
    fn push(&mut self, payload: EventPayload) -> Result<u8, Error> {
        match (self, payload) {
            (Self::Object(columns), EventPayload::Object(object)) => {
                columns.object_id.append_value(object.get());
                columns.measurement.append_null();
                Ok(1)
            }
            (Self::Object(columns), EventPayload::Numeric(numeric)) => {
                columns.object_id.append_value(numeric.object_id.get());
                columns.measurement.append_value(numeric.value);
                Ok(2)
            }
            (Self::Allocation(columns), EventPayload::Allocation(allocation)) => {
                let heap_kind = names::heap(allocation.heap_kind)?;
                columns.allocation_id.append_value(allocation.allocation_id.get());
                columns.allocation_event_thread_id.append_value(allocation.event_thread_id.get());
                columns.heap_id.append_value(allocation.heap_id.get());
                columns.heap_kind.append_value(heap_kind);
                columns.freed_after_heap_release.append_value(allocation.freed_after_heap_release);
                columns.address.append_value(allocation.address.get());
                columns.size_bytes.append_value(allocation.size);
                columns.alignment_bytes.append_value(allocation.alignment);
                columns.old_address.append_null();
                columns.new_address.append_null();
                columns.old_size_bytes.append_null();
                columns.new_size_bytes.append_null();
                Ok(3)
            }
            (Self::Allocation(columns), EventPayload::Reallocation(resize)) => {
                let heap_kind = names::heap(resize.heap_kind)?;
                columns.allocation_id.append_value(resize.allocation_id.get());
                columns.allocation_event_thread_id.append_null();
                columns.heap_id.append_value(resize.heap_id.get());
                columns.heap_kind.append_value(heap_kind);
                columns.freed_after_heap_release.append_null();
                columns.address.append_null();
                columns.size_bytes.append_null();
                columns.alignment_bytes.append_value(resize.alignment);
                columns.old_address.append_value(resize.old_address.get());
                columns.new_address.append_value(resize.new_address.get());
                columns.old_size_bytes.append_value(resize.old_size);
                columns.new_size_bytes.append_value(resize.new_size);
                Ok(6)
            }
            (Self::Runtime(columns), EventPayload::Runtime(runtime)) => {
                columns.runtime_id.append_value(runtime.runtime_id.get());
                columns.worker_id.append_option(runtime.worker_id.map(WorkerId::get));
                columns.subject_id.append_value(runtime.subject_id);
                columns.related_id.append_value(runtime.related_id);
                columns.runtime_value_0.append_value(runtime.value_0);
                columns.runtime_value_1.append_value(runtime.value_1);
                Ok(4)
            }
            (Self::Io(columns), EventPayload::Io(io)) => {
                let resource_kind = names::resource(io.resource_kind)?;
                let outcome = names::outcome(io.outcome)?;
                columns.operation_id.append_value(io.operation_id.get());
                columns.resource_id.append_value(io.resource_id.get());
                columns.buffer_id.append_option(io.buffer_id.map(BufferId::get));
                columns.requested_bytes.append_value(io.requested_bytes);
                columns.completed_bytes.append_value(io.completed_bytes);
                columns.buffer_len.append_value(io.buffer_len);
                columns.buffer_span_count.append_value(io.buffer_span_count);
                columns.resource_kind.append_value(resource_kind);
                columns.outcome.append_value(outcome);
                Ok(5)
            }
            _ => Err(Error::message("event payload does not match its event area")),
        }
    }

    fn finish(&mut self, columns: &mut Vec<(&'static str, ArrayRef)>) {
        match self {
            Self::Object(payload) => {
                let fields: [(&str, ArrayRef); 2] = [
                    ("object_id", Arc::new(payload.object_id.finish())),
                    ("measurement", Arc::new(payload.measurement.finish())),
                ];
                columns.extend(fields);
            }
            Self::Allocation(payload) => {
                let fields: [(&str, ArrayRef); 12] = [
                    ("allocation_id", Arc::new(payload.allocation_id.finish())),
                    ("allocation_event_thread_id", Arc::new(payload.allocation_event_thread_id.finish())),
                    ("heap_id", Arc::new(payload.heap_id.finish())),
                    ("heap_kind", Arc::new(payload.heap_kind.finish())),
                    ("freed_after_heap_release", Arc::new(payload.freed_after_heap_release.finish())),
                    ("address", Arc::new(payload.address.finish())),
                    ("size_bytes", Arc::new(payload.size_bytes.finish())),
                    ("alignment_bytes", Arc::new(payload.alignment_bytes.finish())),
                    ("old_address", Arc::new(payload.old_address.finish())),
                    ("new_address", Arc::new(payload.new_address.finish())),
                    ("old_size_bytes", Arc::new(payload.old_size_bytes.finish())),
                    ("new_size_bytes", Arc::new(payload.new_size_bytes.finish())),
                ];
                columns.extend(fields);
            }
            Self::Runtime(payload) => {
                let fields: [(&str, ArrayRef); 6] = [
                    ("runtime_id", Arc::new(payload.runtime_id.finish())),
                    ("worker_id", Arc::new(payload.worker_id.finish())),
                    ("subject_id", Arc::new(payload.subject_id.finish())),
                    ("related_id", Arc::new(payload.related_id.finish())),
                    ("runtime_value_0", Arc::new(payload.runtime_value_0.finish())),
                    ("runtime_value_1", Arc::new(payload.runtime_value_1.finish())),
                ];
                columns.extend(fields);
            }
            Self::Io(payload) => {
                let fields: [(&str, ArrayRef); 9] = [
                    ("io_operation_id", Arc::new(payload.operation_id.finish())),
                    ("io_resource_id", Arc::new(payload.resource_id.finish())),
                    ("io_buffer_id", Arc::new(payload.buffer_id.finish())),
                    ("io_requested_bytes", Arc::new(payload.requested_bytes.finish())),
                    ("io_completed_bytes", Arc::new(payload.completed_bytes.finish())),
                    ("io_buffer_len", Arc::new(payload.buffer_len.finish())),
                    ("io_buffer_span_count", Arc::new(payload.buffer_span_count.finish())),
                    ("io_resource_kind", Arc::new(payload.resource_kind.finish())),
                    ("io_outcome", Arc::new(payload.outcome.finish())),
                ];
                columns.extend(fields);
            }
        }
    }
}

#[derive(Default)]
struct ObjectColumns {
    object_id: UInt64Builder,
    measurement: UInt64Builder,
}

#[derive(Default)]
struct AllocationColumns {
    allocation_id: UInt64Builder,
    allocation_event_thread_id: UInt64Builder,
    heap_id: UInt64Builder,
    heap_kind: UInt8Builder,
    freed_after_heap_release: BooleanBuilder,
    address: UInt64Builder,
    size_bytes: UInt64Builder,
    alignment_bytes: UInt64Builder,
    old_address: UInt64Builder,
    new_address: UInt64Builder,
    old_size_bytes: UInt64Builder,
    new_size_bytes: UInt64Builder,
}

#[derive(Default)]
struct RuntimeColumns {
    runtime_id: UInt64Builder,
    worker_id: UInt64Builder,
    subject_id: UInt64Builder,
    related_id: UInt64Builder,
    runtime_value_0: UInt64Builder,
    runtime_value_1: UInt64Builder,
}

#[derive(Default)]
struct IoColumns {
    operation_id: UInt64Builder,
    resource_id: UInt64Builder,
    buffer_id: UInt64Builder,
    requested_bytes: UInt64Builder,
    completed_bytes: UInt64Builder,
    buffer_len: UInt64Builder,
    buffer_span_count: UInt32Builder,
    resource_kind: UInt8Builder,
    outcome: UInt8Builder,
}
