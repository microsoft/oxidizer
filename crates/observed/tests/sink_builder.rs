// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public contracts for constructing sinks with `SinkBuilder`.

use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use observed::enrichment::{EnrichFnExt, Enrichment, EnrichmentEntry};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{EventSampler, EventSamplingContext, EventSamplingDecision, FlushError, Sink, SinkId, emit, event};
use tick::SimpleClock;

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

#[event("sink_builder.settings")]
struct BuilderEvent;

struct GlobalEnrichment;

impl Enrichment for GlobalEnrichment {
    fn into_entries(self) -> Vec<EnrichmentEntry> {
        vec![EnrichmentEntry::unclassified("global", 1_i64)]
    }
}

#[derive(Default)]
struct Observation {
    samples: usize,
    events: usize,
    enrichments: usize,
    timestamp: Option<SystemTime>,
}

struct CountingSampler {
    observation: Arc<Mutex<Observation>>,
}

impl EventSampler for CountingSampler {
    fn sample(&self, _context: &EventSamplingContext<'_>) -> EventSamplingDecision {
        self.observation
            .lock()
            .expect("the observation mutex is only held during infallible test updates")
            .samples += 1;
        EventSamplingDecision::Continue
    }
}

struct ObservingProcessor {
    observation: Arc<Mutex<Observation>>,
}

impl EventProcessor for ObservingProcessor {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        true
    }

    fn process(&self, event: &EventView<'_>) {
        let mut enrichments = 0;
        let result = event.visit_enrichments(&mut |_descriptor, _getter| {
            enrichments += 1;
            ControlFlow::Continue(())
        });
        assert_eq!(result, ControlFlow::Continue(()));

        let mut observation = self
            .observation
            .lock()
            .expect("the observation mutex is only held during infallible test updates");
        observation.events += 1;
        observation.enrichments += enrichments;
        observation.timestamp = Some(event.timestamp());
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

#[test]
fn build_without_optional_settings_has_no_processors() {
    let sink = Sink::builder("plain").build();

    assert_eq!(sink.id(), SinkId::new("plain"));
    assert!(sink.is_noop());
}

#[test]
fn build_keeps_the_configured_processors() {
    let sink = Sink::builder("processing").processors(vec![Arc::new(NoopProcessor)]).build();

    assert!(!sink.is_noop());
}

#[test]
fn settings_before_processors_are_kept() {
    let observation = Arc::new(Mutex::new(Observation::default()));
    let sampler = CountingSampler {
        observation: Arc::clone(&observation),
    };
    let processor = ObservingProcessor {
        observation: Arc::clone(&observation),
    };
    let clock = SimpleClock::new_frozen();
    let expected_timestamp = clock.system_time();
    let sink = Sink::builder("ordered")
        .clock(clock)
        .isolated_enrichment()
        .event_sampler(sampler)
        .processors(vec![Arc::new(processor)])
        .build();

    (|| emit!(sink, BuilderEvent)).enrich(&sink, GlobalEnrichment)();

    let observation = observation.lock().unwrap();
    assert_eq!(observation.samples, 1);
    assert_eq!(observation.events, 1);
    assert_eq!(observation.enrichments, 0);
    assert_eq!(observation.timestamp, Some(expected_timestamp));
}
