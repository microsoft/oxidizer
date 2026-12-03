// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use seismograph::recorder::event::{Address, Event, EventKind, EventTimestamp};
use seismograph::recorder::thread::ThreadId;
use seismograph::snapshot::DecodedSnapshot;

use crate::capture::{CompactEvent, Storage};
use crate::{
    Capture, Error, EventCollection, EventSummary, Filter, ModelData, StackId, allocations, cache, filter, heaps, io, primitives, runtime,
    source, task_history, threads,
};

#[derive(Clone, Copy)]
pub(crate) struct EventObservation {
    pub(crate) index: usize,
    pub(crate) thread_id: ThreadId,
    pub(crate) kind: EventKind,
    pub(crate) is_runtime: bool,
}

pub(crate) trait EventObserver {
    fn observe(&mut self, event: EventObservation);
}

struct Builders {
    allocations: allocations::Builder,
    cache: cache::Builder,
    io: io::Builder,
    primitives: primitives::Builder,
    threads: threads::Builder,
    runtime: runtime::Builder,
}

impl Builders {
    fn new(
        thread_logs: &[seismograph::recorder::thread::ThreadLog],
        runtime_source: Option<&seismograph_runtime::snapshot::Snapshot>,
        recording: seismograph::recorder::Policies,
        selected: bool,
    ) -> Self {
        Self {
            allocations: allocations::Builder::new(),
            cache: cache::Builder::new(),
            io: io::Builder::new(),
            primitives: primitives::Builder::new(),
            threads: if selected {
                threads::Builder::new_selected(thread_logs)
            } else {
                threads::Builder::new(thread_logs)
            },
            runtime: runtime::Builder::new(runtime_source, recording),
        }
    }
}

struct BuildContext {
    capture_duration_nanos: u64,
    clock: seismograph::recorder::event::EventClock,
    total_events: u64,
    lost_events: u64,
    recording: seismograph::recorder::Policies,
    source_timestamp_anchor: Option<EventTimestamp>,
    thread_logs: Box<[seismograph::recorder::thread::ThreadLog]>,
    sources: Box<[seismograph::snapshot::SourceSnapshot]>,
    symbols: Box<[seismograph::snapshot::Symbol]>,
    events: Vec<CompactEvent>,
    stacks: Vec<Arc<[Address]>>,
    interned_stacks: HashMap<Arc<[Address]>, StackId>,
}

pub(crate) fn model(snapshot: DecodedSnapshot) -> Result<ModelData, Error> {
    let DecodedSnapshot {
        capture_duration_nanos,
        events,
        sources,
        symbols,
    } = snapshot;
    // #[gamma::skip(try.propagate_to_unwrap, literal.str_to_empty, literal.str_to_xyzzy, reason = "This error needs more than u32::MAX retained events, which cannot fit in a valid snapshot on supported targets.")]
    u32::try_from(events.events.len()).map_err(|source| Error::source("retained event count exceeds 32 bits", source))?;
    let source_metadata = source::decode(&sources)?;
    let runtime_source = source_metadata.runtime.clone();
    let mut builders = Builders::new(&events.threads, runtime_source.as_ref(), events.recording, false);
    let mut context = BuildContext {
        capture_duration_nanos,
        clock: events.clock,
        total_events: events.total_events,
        lost_events: events.lost_events,
        recording: events.recording,
        source_timestamp_anchor: None,
        thread_logs: events.threads.into_boxed_slice(),
        sources: sources.into_boxed_slice(),
        symbols: symbols.into_boxed_slice(),
        events: Vec::with_capacity(events.events.len()),
        stacks: Vec::new(),
        interned_stacks: HashMap::new(),
    };

    // #[gamma::skip(try.propagate_to_unwrap, reason = "Dispatch can fail only when an event or stack index exceeds its integer representation, which cannot fit in memory on supported targets.")]
    dispatch(events.events, &mut context, &mut builders)?;

    // #[gamma::skip(expr.decrement, reason = "A usize event count always fits in u64 on supported Rust targets.")]
    let retained = u64::try_from(context.events.len()).unwrap_or(u64::MAX);
    let events_summary = EventSummary {
        reported: Some(context.total_events),
        retained,
        lost: Some(context.lost_events),
        selected: retained,
    };
    // #[gamma::skip(try.propagate_to_unwrap, reason = "A snapshot timestamp span is at most u64 nanoseconds and the normalized anchor keeps that span in the platform Instant range.")]
    let storage = Arc::new(context.finish()?);
    let capture_events = EventCollection::all(Arc::clone(&storage), events_summary.clone());
    let capture = Capture::new(Arc::clone(&storage), capture_events);
    let allocations = Arc::new(builders.allocations.finish(&storage));
    let cache = builders.cache.finish(&storage)?;
    let io = builders.io.finish(&storage)?;
    let heaps = Arc::new(heaps::Model::new(source_metadata.snmalloc, source_metadata.mimalloc));
    let primitives = builders.primitives.finish(&storage);
    let threads = builders.threads.finish(&storage, events_summary, &allocations, &primitives);
    let runtime = builders.runtime.finish(&storage, storage.events.len());
    let task_history = Arc::new(task_history::Model::new(capture.events(), &runtime, &allocations));
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Filter index errors need more than u32::MAX stacks, tasks, or provenances, which cannot fit in memory on supported targets.")]
    let filter = Arc::new(filter::Index::new(
        &storage,
        Arc::clone(&allocations),
        Arc::clone(&task_history),
        runtime_source,
        &runtime,
    )?);
    let selection = filter.full_summary(&storage);
    Ok(ModelData {
        capture,
        allocations,
        cache,
        heaps,
        io,
        primitives,
        threads,
        runtime,
        task_history,
        selection,
        filter,
    })
}

pub(crate) fn filtered_model(base: &ModelData, requested: &Filter) -> Result<ModelData, Error> {
    debug_assert!(requested.is_active());
    let storage = &base.capture.storage;
    let selected = base.filter.select(storage, requested);
    let runtime_source = base.filter.selected_runtime_source(storage, &selected.events);
    let mut builders = Builders::new(&storage.thread_logs, runtime_source.as_ref(), storage.recording, true);
    for &index in &selected.events {
        let event = &storage.events[index];
        builders.observe(EventObservation {
            index,
            thread_id: event.thread_id,
            kind: event.kind,
            is_runtime: matches!(event.payload, seismograph::recorder::event::EventPayload::Runtime(_)),
        });
    }

    // #[gamma::skip(expr.decrement, reason = "A usize event count always fits in u64 on supported Rust targets.")]
    let selected_count = u64::try_from(selected.events.len()).unwrap_or(u64::MAX);
    // #[gamma::skip(expr.decrement, reason = "A usize event count always fits in u64 on supported Rust targets.")]
    let retained = u64::try_from(storage.events.len()).unwrap_or(u64::MAX);
    let event_summary = EventSummary {
        reported: Some(storage.total_events),
        retained,
        lost: Some(storage.lost_events),
        selected: selected_count,
    };
    let allocations = Arc::new(builders.allocations.finish_selected(storage, &base.filter.capture_allocations));
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The cache builder observes only cache event kinds that its finish step supports.")]
    let cache = builders.cache.finish(storage)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The I/O builder observes only I/O event kinds that its finish step supports.")]
    let io = builders.io.finish(storage)?;
    let primitives = builders.primitives.finish(storage);
    let threads = builders.threads.finish(storage, event_summary.clone(), &allocations, &primitives);
    let runtime = builders.runtime.finish(storage, selected.events.len());
    let capture = Capture::new(
        Arc::clone(storage),
        EventCollection::new(Arc::clone(storage), selected.events, event_summary),
    );
    let task_history = Arc::new(task_history::Model::project(capture.events(), &base.filter.capture_task_history));
    Ok(ModelData {
        capture,
        allocations,
        cache,
        heaps: Arc::clone(&base.heaps),
        io,
        primitives,
        threads,
        runtime,
        task_history,
        selection: selected.summary,
        filter: Arc::clone(&base.filter),
    })
}

fn dispatch(events: Vec<Event>, context: &mut BuildContext, observers: &mut impl EventObserver) -> Result<(), Error> {
    for event in events {
        // #[gamma::skip(try.propagate_to_unwrap, reason = "record can fail only when an event or stack index exceeds its integer representation, which cannot fit in memory on supported targets.")]
        let observation = context.record(event)?;
        observers.observe(observation);
    }
    Ok(())
}

impl EventObserver for Builders {
    fn observe(&mut self, event: EventObservation) {
        self.allocations.observe(event);
        self.cache.observe(event);
        self.io.observe(event);
        self.primitives.observe(event);
        self.threads.observe(event);
        self.runtime.observe(event);
    }
}

impl BuildContext {
    fn record(&mut self, event: Event) -> Result<EventObservation, Error> {
        let index = self.events.len();
        // #[gamma::skip(try.propagate_to_unwrap, expr.increment, reason = "The event vector length always fits the EventId u64 representation on supported targets.")]
        let _id = crate::EventId::from_index(index)?;
        // #[gamma::skip(cond.always_true, reason = "The source anchor is ignored when the clock has no tick rate, so recording it cannot change the finished model.")]
        if self.clock.ticks_per_second().is_some() {
            self.source_timestamp_anchor = Some(
                self.source_timestamp_anchor
                    .map_or(event.timestamp, |anchor| anchor.min(event.timestamp)),
            );
        }
        let stack = if event.call_stack.is_empty() {
            None
        } else if let Some(id) = self.interned_stacks.get(event.call_stack.as_slice()) {
            Some(id.clone())
        } else {
            let addresses: Arc<[Address]> = event.call_stack.into();
            // #[gamma::skip(try.propagate_to_unwrap, reason = "The stack vector length always fits the StackId u64 representation on supported targets.")]
            let id = StackId::from_index(self.stacks.len())?;
            self.stacks.push(Arc::clone(&addresses));
            self.interned_stacks.insert(addresses, id.clone());
            Some(id)
        };
        let observation = EventObservation {
            index,
            thread_id: event.thread_id,
            kind: event.kind,
            is_runtime: matches!(event.payload, seismograph::recorder::event::EventPayload::Runtime(_)),
        };
        self.events.push(CompactEvent {
            thread_id: event.thread_id,
            sequence: event.sequence,
            timestamp: event.timestamp,
            instant: None,
            kind: event.kind,
            payload: event.payload,
            stack,
        });
        Ok(observation)
    }

    fn finish(mut self) -> Result<Storage, Error> {
        let timing = if let Some((source_anchor, ticks_per_second)) = self.source_timestamp_anchor.zip(self.clock.ticks_per_second()) {
            // #[gamma::skip(iter.max_to_min, reason = "Every snapshot span is at most u64 nanoseconds, which fits after the current Instant on supported targets. Both anchors are therefore the current Instant.")]
            let maximum_elapsed = self
                .events
                .iter()
                .map(|event| ticks_to_duration(event.timestamp.ticks() - source_anchor.ticks(), ticks_per_second))
                .max()
                .unwrap_or_default();
            // #[gamma::skip(try.propagate_to_unwrap, reason = "A snapshot span is at most u64 nanoseconds and fits in the supported platform Instant range.")]
            Some((source_anchor, ticks_per_second, normalized_anchor(maximum_elapsed)?))
        } else {
            None
        };
        let instant_anchor = timing.map(|(_, _, anchor)| anchor);
        if let Some((source_anchor, ticks_per_second, anchor)) = timing {
            for event in &mut self.events {
                let elapsed = ticks_to_duration(event.timestamp.ticks() - source_anchor.ticks(), ticks_per_second);
                // #[gamma::skip(try.propagate_to_unwrap, reason = "normalized_anchor selects an anchor that can represent the complete snapshot span.")]
                event.instant = Some(anchor.checked_add(elapsed).ok_or_else(Error::instant_out_of_range)?);
            }
        }
        Ok(Storage {
            capture_duration_nanos: self.capture_duration_nanos,
            clock: self.clock,
            total_events: self.total_events,
            lost_events: self.lost_events,
            instant_anchor,
            recording: self.recording,
            thread_logs: self.thread_logs,
            events: self.events.into_boxed_slice(),
            stacks: self.stacks.into_boxed_slice(),
            sources: self.sources,
            symbols: self.symbols,
        })
    }
}

pub(crate) fn ticks_to_duration(ticks: u64, ticks_per_second: u64) -> Duration {
    let seconds = ticks / ticks_per_second;
    let fractional_ticks = ticks % ticks_per_second;
    let nanos = u32::try_from(u128::from(fractional_ticks) * 1_000_000_000_u128 / u128::from(ticks_per_second))
        .expect("a fractional second is always less than one billion nanoseconds");
    Duration::new(seconds, nanos)
}

fn normalized_anchor(span: Duration) -> Result<Instant, Error> {
    let now = Instant::now();
    normalized_anchor_with(span, now, |instant, duration| instant.checked_add(duration), instant_checked_sub)
}

fn instant_checked_sub(instant: Instant, duration: Duration) -> Option<Instant> {
    instant.checked_sub(duration)
}

fn normalized_anchor_with<T: Copy>(
    span: Duration,
    now: T,
    mut checked_add: impl FnMut(T, Duration) -> Option<T>,
    mut checked_sub: impl FnMut(T, Duration) -> Option<T>,
) -> Result<T, Error> {
    if checked_add(now, span).is_some() {
        return Ok(now);
    }
    let maximum_subtraction = u64::try_from(span.as_nanos()).map_err(|_overflow| Error::instant_out_of_range())?;
    let supported = maximum_supported_subtraction(maximum_subtraction, |candidate| {
        checked_sub(now, Duration::from_nanos(candidate)).is_some()
    });
    let anchor = checked_sub(now, Duration::from_nanos(supported))
        .expect("subtracting zero is supported and the search retains only supported durations");
    checked_add(anchor, span).ok_or_else(Error::instant_out_of_range).map(|_| anchor)
}

fn maximum_supported_subtraction(maximum: u64, mut is_supported: impl FnMut(u64) -> bool) -> u64 {
    let mut supported = 0_u64;
    let mut upper = maximum;
    // #[gamma::skip(cond.negate, relational.lt_to_le, reason = "These conditions either skip the search or repeat the final equal bounds, so they cannot provide a finite mutant result.")]
    while supported < upper {
        // #[gamma::skip(arith.sub_to_add, reason = "Adding the bounds can increase the upper search bound and prevent convergence.")]
        let difference = upper - supported;
        // #[gamma::skip(arith.add_to_mul, arith.div_to_rem, arith.rem_to_div, reason = "These midpoint mutations can repeat one bound forever instead of reducing the search interval.")]
        // #[gamma::skip(literal.int_decrement, literal.int_increment, arith.rem_to_mul, reason = "These midpoint mutations either keep the same result with a linear search or prevent progress at adjacent bounds.")]
        let candidate = supported + difference / 2 + difference % 2;
        if is_supported(candidate) {
            // #[gamma::skip(stmt.delete_assign, reason = "Deleting this update repeats a supported candidate forever.")]
            supported = candidate;
        } else {
            // #[gamma::skip(stmt.delete_assign, reason = "Deleting this update repeats an unsupported candidate forever.")]
            // #[gamma::skip(arith.sub_to_add, arith.sub_to_div, literal.int_decrement, reason = "These mutations do not move the upper bound below an unsupported candidate, so the loop cannot converge.")]
            upper = candidate - 1;
        }
    }
    supported
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::{EventPayload, EventSequence, NumericEvent, ObjectId};

    use super::*;

    struct Counter {
        observations: usize,
        runtime: crate::runtime::Builder,
    }

    impl EventObserver for Counter {
        fn observe(&mut self, event: EventObservation) {
            self.observations += 1;
            self.runtime.observe(event);
        }
    }

    #[test]
    fn dispatch_observes_each_source_event_once() {
        let events = (0..5)
            .map(|index| Event {
                thread_id: ThreadId::new(1),
                sequence: EventSequence::new(index),
                timestamp: EventTimestamp::from_ticks(index),
                kind: EventKind::CacheHit,
                payload: EventPayload::Numeric(NumericEvent {
                    object_id: ObjectId::new(index),
                    value: index,
                }),
                call_stack: Vec::new(),
            })
            .collect();
        let mut context = BuildContext {
            capture_duration_nanos: 0,
            clock: seismograph::recorder::event::EventClock::ProcessMonotonic,
            total_events: 5,
            lost_events: 0,
            recording: seismograph::recorder::Policies::default(),
            source_timestamp_anchor: None,
            thread_logs: Box::default(),
            sources: Box::default(),
            symbols: Box::default(),
            events: Vec::new(),
            stacks: Vec::new(),
            interned_stacks: HashMap::new(),
        };
        let mut counter = Counter {
            observations: 0,
            runtime: crate::runtime::Builder::new(None, seismograph::recorder::Policies::default()),
        };

        dispatch(events, &mut context, &mut counter).unwrap();

        assert_eq!(counter.observations, 5);
        assert_eq!(context.events.len(), 5);
    }

    #[test]
    fn time_normalization_searches_the_supported_platform_range() {
        for maximum in 0..=100 {
            for threshold in 0..=maximum {
                assert_eq!(
                    maximum_supported_subtraction(maximum, |candidate| candidate <= threshold),
                    threshold
                );
            }
        }
        assert_eq!(maximum_supported_subtraction(0, |_| false), 0);
        assert_eq!(ticks_to_duration(1, 3), Duration::from_nanos(333_333_333));
        assert_eq!(ticks_to_duration(2, 3), Duration::from_nanos(666_666_666));
        assert_eq!(ticks_to_duration(1_000_000_001, 1_000_000_000), Duration::new(1, 1));
        assert_eq!(
            normalized_anchor_with(
                Duration::from_nanos(3),
                5_u64,
                |instant, span| instant.checked_add(u64::try_from(span.as_nanos()).unwrap()),
                |_, _| panic!("the fast path must not subtract"),
            )
            .unwrap(),
            5
        );
        assert_eq!(
            normalized_anchor_with(
                Duration::from_nanos(10),
                20_u64,
                |instant, span| instant
                    .checked_add(u64::try_from(span.as_nanos()).unwrap())
                    .filter(|value| *value <= 20),
                |instant, span| instant.checked_sub(u64::try_from(span.as_nanos()).unwrap()),
            )
            .unwrap(),
            10
        );
        assert!(instant_checked_sub(Instant::now(), Duration::ZERO).is_some());
        assert!(
            normalized_anchor(Duration::MAX)
                .unwrap_err()
                .to_string()
                .contains("platform instant")
        );
        assert_eq!(
            normalized_anchor_with(
                Duration::from_nanos(10),
                5_u64,
                |instant, span| instant
                    .checked_add(u64::try_from(span.as_nanos()).unwrap())
                    .filter(|value| *value <= 8),
                |instant, span| instant.checked_sub(u64::try_from(span.as_nanos()).unwrap()),
            )
            .unwrap_err()
            .to_string(),
            "event timestamp cannot be represented as a platform instant"
        );
        assert_eq!(
            normalized_anchor_with(
                Duration::from_nanos(10),
                10_u64,
                |instant, span| instant
                    .checked_add(u64::try_from(span.as_nanos()).unwrap())
                    .filter(|value| *value <= 10),
                |instant, span| instant.checked_sub(u64::try_from(span.as_nanos()).unwrap()),
            )
            .unwrap(),
            0
        );
    }
}
