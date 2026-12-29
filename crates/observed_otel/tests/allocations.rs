// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Verifies that a sampler allocates only for the events that it holds.

#![cfg(not(miri))]
#![allow(
    clippy::unwrap_used,
    reason = "Non-production code uses unwrap to fail immediately when a test or demonstration cannot proceed"
)]

use std::alloc::System;

use alloc_tracker::{Allocator, Session};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{FlushError, emit, event};
use observed_otel::sampling::{EventSampler, EventSamplingContext, SamplingBatch};
use observed_otel::{builder, processor_builder};
use performables::sync::mutex::Mutex;
use tick::SimpleClock;

#[global_allocator]
static ALLOCATOR: Allocator<System> = Allocator::system();

const EVENTS: u64 = 100;
/// The shared part of the event, the list of its copies, and the values of the copy.
const ALLOCATIONS_PER_HELD_EVENT: u64 = 3;

#[event("sampling.message")]
#[info("Message")]
struct Message {
    #[unredacted]
    first: i64,
    #[unredacted]
    second: i64,
}

struct NoopProcessor;

impl EventProcessor for NoopProcessor {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        true
    }

    fn process(&self, _event: &EventView<'_>) {}

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

struct SendAll;

impl EventSampler for SendAll {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        SamplingBatch::one(context)
    }
}

struct DropAll;

impl EventSampler for DropAll {
    fn should_sample(&self, _context: EventSamplingContext<'_>) -> SamplingBatch {
        SamplingBatch::empty()
    }
}

/// Drops each event after it put the event into a batch.
struct DropBatch;

impl EventSampler for DropBatch {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        drop(SamplingBatch::one(context));
        SamplingBatch::empty()
    }
}

/// Holds only the last event.
#[derive(Default)]
struct HoldLast(Mutex<SamplingBatch>);

impl EventSampler for HoldLast {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        *self.0.lock() = SamplingBatch::one(context);
        SamplingBatch::empty()
    }
}

/// Emits `EVENTS` events after a first one, and returns the number of allocations.
fn allocations(sampler: impl EventSampler) -> u64 {
    let sink = builder()
        .sampled(sampler, processor_builder().processor(NoopProcessor))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();
    let emit_message = || emit!(sink, Message { first: 1, second: 2 });
    emit_message();

    let session = Session::new().no_stdout().no_file();
    let operation = session.operation("emit");
    {
        let _span = operation.measure_thread().iterations(EVENTS);
        for _ in 0..EVENTS {
            emit_message();
        }
    }

    let report = session.to_report();
    let (_, operation) = report.operations().next().unwrap();
    operation.total_allocations_count()
}

#[test]
fn sampler_allocates_only_for_events_that_it_holds() {
    assert_eq!(
        [
            allocations(SendAll),
            allocations(DropAll),
            allocations(DropBatch),
            allocations(HoldLast::default()),
        ],
        [0, 0, 0, ALLOCATIONS_PER_HELD_EVENT * EVENTS]
    );
}
