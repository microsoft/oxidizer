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
    Capture, CaptureSummary, Diagnostics, Error, EventCollection, EventSummary, Filter, ModelData, StackId, allocations, cache, filter,
    heaps, io, primitives, runtime, source, task_history, threads,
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

    dispatch(events.events, &mut context, &mut builders)?;

    let retained = u64::try_from(context.events.len()).unwrap_or(u64::MAX);
    let events_summary = EventSummary {
        reported: Some(context.total_events),
        retained,
        lost: Some(context.lost_events),
        selected: retained,
    };
    let storage = Arc::new(context.finish()?);
    let event_indices = (0..storage.events.len()).collect::<Vec<_>>();
    let capture_events = EventCollection::new(Arc::clone(&storage), event_indices, events_summary.clone());
    let capture = Capture::new(Arc::clone(&storage), capture_events);
    let allocations = builders.allocations.finish(&storage);
    let cache = builders.cache.finish(&storage)?;
    let io = builders.io.finish(&storage)?;
    let heaps = Arc::new(heaps::Model::new(source_metadata.snmalloc, source_metadata.mimalloc));
    let primitives = builders.primitives.finish(&storage);
    let threads = builders.threads.finish(&storage, events_summary, &allocations, &primitives);
    let runtime = builders.runtime.finish(&storage, storage.events.len());
    let task_history = task_history::Model::new(capture.events(), &runtime, &allocations);
    let diagnostics = Diagnostics::new(runtime.diagnostics().clone());
    let summary = CaptureSummary {
        reported: storage.total_events,
        retained,
        lost: storage.lost_events,
        selected: retained,
        threads: threads.summary().threads,
        stacks: u64::try_from(storage.stacks.len()).unwrap_or(u64::MAX),
        sources: u64::try_from(storage.sources.len()).unwrap_or(u64::MAX),
        symbols: u64::try_from(storage.symbols.len()).unwrap_or(u64::MAX),
    };
    let filter = Arc::new(filter::Index::new(&storage, runtime_source, &runtime));
    let selection = filter.full_summary(&storage);
    Ok(ModelData {
        summary,
        capture,
        allocations,
        cache,
        heaps,
        io,
        primitives,
        threads,
        runtime,
        task_history,
        diagnostics,
        selection,
        filter,
    })
}

pub(crate) fn view(full: &ModelData, requested: &Filter) -> Result<ModelData, Error> {
    debug_assert!(requested.is_active());
    let storage = &full.capture.storage;
    let selected = full.filter.select(storage, requested);
    let runtime_source = full.filter.selected_runtime_source(storage, &selected.events);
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

    let selected_count = u64::try_from(selected.events.len()).unwrap_or(u64::MAX);
    let retained = u64::try_from(storage.events.len()).unwrap_or(u64::MAX);
    let event_summary = EventSummary {
        reported: Some(storage.total_events),
        retained,
        lost: Some(storage.lost_events),
        selected: selected_count,
    };
    let capture = Capture::new(
        Arc::clone(storage),
        EventCollection::new(Arc::clone(storage), selected.events.clone(), event_summary.clone()),
    );
    let allocations = builders.allocations.finish_selected(storage, &full.allocations);
    let cache = builders.cache.finish(storage)?;
    let io = builders.io.finish(storage)?;
    let primitives = builders.primitives.finish(storage);
    let threads = builders.threads.finish(storage, event_summary, &allocations, &primitives);
    let runtime = builders.runtime.finish(storage, selected.events.len());
    let task_history = task_history::Model::new(capture.events(), &runtime, &allocations);
    let diagnostics = Diagnostics::new(runtime.diagnostics().clone());
    let summary = CaptureSummary {
        reported: storage.total_events,
        retained,
        lost: storage.lost_events,
        selected: selected_count,
        threads: threads.summary().threads,
        stacks: full.summary.stacks,
        sources: full.summary.sources,
        symbols: full.summary.symbols,
    };
    Ok(ModelData {
        summary,
        capture,
        allocations,
        cache,
        heaps: Arc::clone(&full.heaps),
        io,
        primitives,
        threads,
        runtime,
        task_history,
        diagnostics,
        selection: selected.summary,
        filter: Arc::clone(&full.filter),
    })
}

fn dispatch(events: Vec<Event>, context: &mut BuildContext, observers: &mut impl EventObserver) -> Result<(), Error> {
    for event in events {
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
        let _id = crate::EventId::from_index(index)?;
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
        let timing = self
            .source_timestamp_anchor
            .zip(self.clock.ticks_per_second())
            .map(|(source_anchor, ticks_per_second)| {
                let maximum_elapsed = self
                    .events
                    .iter()
                    .map(|event| ticks_to_duration(event.timestamp.ticks() - source_anchor.ticks(), ticks_per_second))
                    .max()
                    .unwrap_or_default();
                normalized_anchor(maximum_elapsed).map(|anchor| (source_anchor, ticks_per_second, anchor))
            })
            .transpose()?;
        let instant_anchor = timing.map(|(_, _, anchor)| anchor);
        if let Some((source_anchor, ticks_per_second, anchor)) = timing {
            for event in &mut self.events {
                let elapsed = ticks_to_duration(event.timestamp.ticks() - source_anchor.ticks(), ticks_per_second);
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

fn ticks_to_duration(ticks: u64, ticks_per_second: u64) -> Duration {
    let seconds = ticks / ticks_per_second;
    let fractional_ticks = ticks % ticks_per_second;
    let nanos = u32::try_from(u128::from(fractional_ticks) * 1_000_000_000_u128 / u128::from(ticks_per_second))
        .expect("a fractional second is always less than one billion nanoseconds");
    Duration::new(seconds, nanos)
}

fn normalized_anchor(span: Duration) -> Result<Instant, Error> {
    let now = Instant::now();
    if now.checked_add(span).is_some() {
        return Ok(now);
    }
    let maximum_subtraction = u64::try_from(span.as_nanos()).map_err(|_overflow| Error::instant_out_of_range())?;
    let mut supported = 0_u64;
    let mut unsupported = maximum_subtraction;
    while supported < unsupported {
        let difference = unsupported - supported;
        let candidate = supported + difference / 2 + difference % 2;
        if now.checked_sub(Duration::from_nanos(candidate)).is_some() {
            supported = candidate;
        } else {
            unsupported = candidate - 1;
        }
    }
    let anchor = now
        .checked_sub(Duration::from_nanos(supported))
        .ok_or_else(Error::instant_out_of_range)?;
    anchor.checked_add(span).ok_or_else(Error::instant_out_of_range).map(|_| anchor)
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
        assert_eq!(counter.runtime.observation_counts(), (5, 0));
        assert_eq!(context.events.len(), 5);
    }
}
