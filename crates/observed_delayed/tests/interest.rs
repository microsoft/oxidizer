// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The interest that a [`DelayedEventProcessor`] declares before and after
//! initialization.

use std::sync::atomic::{AtomicUsize, Ordering};

use data_privacy::RedactionEngine;
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView, Interest, InterestGeneration};
use observed::{Event, FlushError, Sink, SinkId, emit, event};
use observed_delayed::{DelayedEventProcessor, DelayedInitSender};
use performables::arc::Arc;

#[event("delayed.interest")]
#[info]
struct Probe;

/// An inner processor with a fixed answer that counts its calls.
struct Inner {
    interest: Interest,
    answers: bool,
    generation: Option<InterestGeneration>,
    asked: AtomicUsize,
    processed: AtomicUsize,
}

fn inner(interest: Interest, answers: bool, generation: Option<InterestGeneration>) -> Arc<Inner> {
    Arc::new(Inner {
        interest,
        answers,
        generation,
        asked: AtomicUsize::new(0),
        processed: AtomicUsize::new(0),
    })
}

/// An inner processor that declares a fixed answer that never changes.
fn answering(interest: Interest) -> Arc<Inner> {
    inner(interest, true, None)
}

impl EventProcessor for Inner {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        self.asked.fetch_add(1, Ordering::Relaxed);
        self.interest != Interest::Never
    }

    fn answers_interest(&self) -> bool {
        self.answers
    }

    fn interest(&self, _description: &EventDescription) -> Interest {
        self.interest
    }

    fn interest_generation(&self) -> Option<InterestGeneration> {
        self.generation.clone()
    }

    fn process(&self, _event: &EventView<'_>) {
        self.processed.fetch_add(1, Ordering::Relaxed);
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

fn delayed() -> (DelayedEventProcessor, DelayedInitSender) {
    DelayedEventProcessor::new(4, RedactionEngine::builder().build())
}

fn initialized(processors: impl IntoIterator<Item = Arc<Inner>>) -> DelayedEventProcessor {
    let (processor, init) = delayed();
    init.initialize(
        processors
            .into_iter()
            .map(|processor| processor.coerce::<dyn EventProcessor>(|arc| arc)),
    );
    processor
}

fn sink_of(processor: DelayedEventProcessor) -> Sink {
    Sink::builder(SinkId::new("delayed-interest"))
        .processors(vec![Arc::into_std_arc(Arc::new(processor).coerce::<dyn EventProcessor>(|arc| arc))])
        .clock(tick::SimpleClock::new_frozen())
        .build()
}

#[test]
fn the_processor_answers_sometimes_before_initialization() {
    let (processor, _init) = delayed();

    assert!(processor.answers_interest());
    assert!(processor.interest_generation().is_some());
    assert_eq!(processor.interest(&Probe::DESCRIPTION), Interest::Sometimes);
}

#[test]
fn interest_combines_the_inner_processors_after_initialization() {
    for (answers, expected) in [
        (&[][..], Interest::Never),
        (&[Interest::Never, Interest::Never][..], Interest::Never),
        (&[Interest::Never, Interest::Sometimes][..], Interest::Sometimes),
        (&[Interest::Sometimes, Interest::Never][..], Interest::Sometimes),
        (&[Interest::Sometimes, Interest::Always][..], Interest::Always),
        (&[Interest::Always, Interest::Never][..], Interest::Always),
    ] {
        let processor = initialized(answers.iter().map(|&interest| answering(interest)));
        assert_eq!(processor.interest(&Probe::DESCRIPTION), expected, "{answers:?}");
    }
}

#[test]
fn inner_processors_that_do_not_answer_or_can_change_count_as_sometimes() {
    let undeclared = inner(Interest::Never, false, None);
    let changing = inner(Interest::Never, true, Some(InterestGeneration::new()));

    for processor in [undeclared, changing] {
        assert_eq!(initialized([processor]).interest(&Probe::DESCRIPTION), Interest::Sometimes);
    }
}

#[test]
fn initialization_makes_sinks_ask_for_interest_again() {
    let (processor, init) = delayed();
    let sink = sink_of(processor);
    emit!(sink, Probe);

    let inner = answering(Interest::Never);
    let report = init.initialize([Arc::clone(&inner).coerce::<dyn EventProcessor>(|arc| arc)]);
    assert_eq!(report.replayed, 1);
    assert_eq!(inner.asked.load(Ordering::Relaxed), 1, "the replay asks once");

    emit!(sink, Probe);

    // The Sink asked the delayed processor again and learned that no inner
    // processor can want the event, so nobody asked the inner processor.
    assert_eq!(inner.asked.load(Ordering::Relaxed), 1);
    assert_eq!(inner.processed.load(Ordering::Relaxed), 0);
}

#[test]
fn an_always_inner_processor_receives_events_without_being_asked_by_the_sink() {
    let inner = answering(Interest::Always);
    let sink = sink_of(initialized([Arc::clone(&inner)]));

    emit!(sink, Probe);
    emit!(sink, Probe);

    // The delayed processor still asks while it forwards an event.
    assert_eq!(inner.asked.load(Ordering::Relaxed), 2);
    assert_eq!(inner.processed.load(Ordering::Relaxed), 2);
}
