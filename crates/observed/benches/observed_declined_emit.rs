// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compares emissions that no processor wants with emissions that one
//! processor receives, depending on whether and how the processor answers
//! `interest`.
//!
//! Run with `cargo bench -p observed --bench observed_declined_emit`.

#![allow(missing_docs, reason = "Benchmarks don't require documentation")]

use std::hint::black_box;
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView, Interest};
use observed::{FlushError, Sink, emit, event};

/// Shaped like the rejection event of a pipeline stage: three captured values.
#[event("observed_declined_emit.event_dropped")]
#[debug("event dropped")]
struct EventDropped {
    #[unredacted]
    pipeline: u64,
    #[unredacted]
    stage: u32,
    #[unredacted]
    sequence: u64,
}

/// Answers `interest` with a fixed value, or not at all, and `is_interested`
/// with `wants`.
struct Fixed {
    interest: Option<Interest>,
    wants: bool,
}

impl EventProcessor for Fixed {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        self.wants
    }

    fn answers_interest(&self) -> bool {
        self.interest.is_some()
    }

    fn interest(&self, _description: &EventDescription) -> Interest {
        self.interest.unwrap_or(Interest::Sometimes)
    }

    fn process(&self, event: &EventView<'_>) {
        black_box(event);
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

fn sink(interest: Option<Interest>, wants: bool) -> Sink {
    Sink::builder("observed_declined_emit")
        .processors(vec![Arc::new(Fixed { interest, wants })])
        .build()
}

#[inline(never)]
fn emit_dropped(sink: &Sink, pipeline: u64, stage: u32, sequence: u64) {
    emit!(sink, EventDropped { pipeline, stage, sequence });
}

fn entry(c: &mut Criterion) {
    let mut group = c.benchmark_group("observed_declined_emit/emit");
    let (pipeline, stage, sequence) = (black_box(7_u64), black_box(3_u32), black_box(11_u64));

    let cases = [
        ("noop", Sink::noop()),
        // The processor does not answer, so the Sink asks it without a lookup.
        ("plain_declined", sink(None, false)),
        ("plain_wanted", sink(None, true)),
        // The processor answers, so the Sink looks up the answer first.
        ("asked", sink(Some(Interest::Sometimes), false)),
        ("cached", sink(Some(Interest::Never), false)),
        ("wanted", sink(Some(Interest::Sometimes), true)),
        ("wanted_always", sink(Some(Interest::Always), true)),
    ];
    for (name, sink) in &cases {
        group.bench_function(*name, |b| {
            b.iter(|| emit_dropped(black_box(sink), pipeline, stage, sequence));
        });
    }

    group.finish();
}

criterion_group!(benches, entry);
criterion_main!(benches);
