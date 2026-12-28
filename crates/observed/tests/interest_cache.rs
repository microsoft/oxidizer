// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! How Sinks remember the interest that processors declare per event type.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use observed::interop::{DynEvent, emit_dyn_event};
use observed::metadata::{EventDescription, SourceLocation};
use observed::processing::{EventProcessor, EventView, FieldVisitorFn, Interest, InterestGeneration};
use observed::typestates::Set;
use observed::{Event, EventSampler, EventSamplingContext, EventSamplingDecision, FlushError, Sink, SinkBuilder, VisitFields, emit, event};
use tick::SimpleClock;

#[event("interest_cache.first")]
struct First;

#[event("interest_cache.second")]
struct Second;

fn never(_: &EventDescription) -> Interest {
    Interest::Never
}

fn sometimes(_: &EventDescription) -> Interest {
    Interest::Sometimes
}

fn always(_: &EventDescription) -> Interest {
    Interest::Always
}

fn always_first(description: &EventDescription) -> Interest {
    if description.name() == First::DESCRIPTION.name() {
        Interest::Always
    } else {
        Interest::Never
    }
}

/// A processor whose answers a test chooses and whose calls it counts.
///
/// Some tests give answers that contradict `wants`, so the counts show which
/// answer a Sink used.
struct Scripted {
    interest: Mutex<fn(&EventDescription) -> Interest>,
    generation: InterestGeneration,
    wants: AtomicBool,
    interest_calls: AtomicUsize,
    asked: AtomicUsize,
    processed: AtomicUsize,
}

#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
impl Scripted {
    fn new(interest: fn(&EventDescription) -> Interest, wants: bool) -> Arc<Self> {
        Arc::new(Self {
            interest: Mutex::new(interest),
            generation: InterestGeneration::new(),
            wants: AtomicBool::new(wants),
            interest_calls: AtomicUsize::new(0),
            asked: AtomicUsize::new(0),
            processed: AtomicUsize::new(0),
        })
    }

    /// Changes the answer, but does not tell the Sinks.
    fn answer(&self, interest: fn(&EventDescription) -> Interest) {
        *self.interest.lock().unwrap() = interest;
    }

    /// Returns how often `interest`, `is_interested` and `process` ran.
    fn calls(&self) -> [usize; 3] {
        [&self.interest_calls, &self.asked, &self.processed].map(|count| count.load(Ordering::Relaxed))
    }
}

#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
impl EventProcessor for Scripted {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        self.asked.fetch_add(1, Ordering::Relaxed);
        self.wants.load(Ordering::Relaxed)
    }

    fn answers_interest(&self) -> bool {
        true
    }

    fn interest(&self, description: &EventDescription) -> Interest {
        self.interest_calls.fetch_add(1, Ordering::Relaxed);
        (self.interest.lock().unwrap())(description)
    }

    fn interest_generation(&self) -> Option<InterestGeneration> {
        Some(self.generation.clone())
    }

    fn process(&self, _event: &EventView<'_>) {
        self.processed.fetch_add(1, Ordering::Relaxed);
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

/// A processor that implements `interest` but does not declare that it
/// answers, and that declines every event when asked.
#[derive(Default)]
struct Undeclared {
    interest_calls: AtomicUsize,
    asked: AtomicUsize,
}

impl EventProcessor for Undeclared {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        self.asked.fetch_add(1, Ordering::Relaxed);
        false
    }

    fn interest(&self, _description: &EventDescription) -> Interest {
        self.interest_calls.fetch_add(1, Ordering::Relaxed);
        Interest::Never
    }

    fn process(&self, _event: &EventView<'_>) {
        unreachable!("the processor declines every event");
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

fn builder(processors: &[&Arc<Scripted>]) -> SinkBuilder<Set, Set> {
    Sink::builder("interest_cache").clock(SimpleClock::new_frozen()).processors(
        processors
            .iter()
            .map(|processor| Arc::clone(processor) as Arc<dyn EventProcessor>)
            .collect(),
    )
}

fn sink(processors: &[&Arc<Scripted>]) -> Sink {
    builder(processors).build()
}

/// Runs `operation` on a new thread.
fn on_new_thread(operation: impl FnOnce() + Send) {
    std::thread::scope(|scope| {
        scope.spawn(operation);
    });
}

#[test]
fn never_is_remembered_until_the_processor_invalidates_it() {
    let processor = Scripted::new(never, true);
    let sink = sink(&[&processor]);
    let built = Cell::new(0);

    for _ in 0..3 {
        emit!(sink, {
            built.set(built.get() + 1);
            First
        });
    }
    assert_eq!(processor.calls(), [1, 0, 0]);
    assert_eq!(built.get(), 0);

    processor.answer(always);
    emit!(sink, First);
    assert_eq!(processor.calls(), [1, 0, 0], "the Sink keeps the old answer until invalidation");

    processor.generation.invalidate();
    emit!(sink, First);
    assert_eq!(processor.calls(), [2, 0, 1]);
}

#[test]
fn an_invalidation_forgets_every_answer_of_the_sink() {
    let processor = Scripted::new(never, true);
    let sink = sink(&[&processor]);
    emit!(sink, First);
    emit!(sink, Second);
    assert_eq!(processor.calls(), [2, 0, 0]);

    processor.answer(always);
    processor.generation.invalidate();
    emit!(sink, First);
    emit!(sink, Second);

    assert_eq!(processor.calls(), [4, 0, 2]);
}

#[test]
fn always_is_delivered_without_asking() {
    let processor = Scripted::new(always, false);
    let sink = sink(&[&processor]);

    emit!(sink, First);
    emit!(sink, First);

    assert_eq!(processor.calls(), [1, 0, 2]);
}

#[test]
fn sometimes_is_asked_for_each_emission() {
    let wanting = Scripted::new(sometimes, true);
    let declining = Scripted::new(sometimes, false);
    let sink = sink(&[&wanting, &declining]);

    for _ in 0..3 {
        emit!(sink, First);
    }

    assert_eq!(wanting.calls(), [1, 3, 3]);
    assert_eq!(declining.calls(), [1, 3, 0]);
}

#[test]
fn processors_that_do_not_declare_answers_are_asked_for_each_emission() {
    let undeclared = Arc::new(Undeclared::default());
    let only_undeclared = Sink::builder("interest_cache")
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::clone(&undeclared) as Arc<dyn EventProcessor>])
        .build();
    let skipped = Scripted::new(never, true);
    let mixed = Sink::builder("interest_cache")
        .clock(SimpleClock::new_frozen())
        .processors(vec![
            Arc::clone(&skipped) as Arc<dyn EventProcessor>,
            Arc::clone(&undeclared) as Arc<dyn EventProcessor>,
        ])
        .build();

    for sink in [&only_undeclared, &mixed] {
        emit!(sink, First);
        emit!(sink, First);
    }

    assert_eq!(undeclared.interest_calls.load(Ordering::Relaxed), 0);
    assert_eq!(undeclared.asked.load(Ordering::Relaxed), 4);
    assert_eq!(skipped.calls(), [1, 0, 0]);
}

/// Declares that it answers, but keeps the default answer.
#[derive(Default)]
struct DefaultAnswer {
    asked: AtomicUsize,
}

impl EventProcessor for DefaultAnswer {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        self.asked.fetch_add(1, Ordering::Relaxed);
        false
    }

    fn answers_interest(&self) -> bool {
        true
    }

    fn process(&self, _event: &EventView<'_>) {
        unreachable!("the processor declines every event");
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

#[test]
fn the_default_answer_asks_for_each_emission() {
    let processor = Arc::new(DefaultAnswer::default());
    let sink = Sink::builder("interest_cache")
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::clone(&processor) as Arc<dyn EventProcessor>])
        .build();

    emit!(sink, First);
    emit!(sink, First);

    assert_eq!(processor.asked.load(Ordering::Relaxed), 2);
}

#[test]
fn answers_are_remembered_per_processor() {
    let skipped = Scripted::new(never, true);
    let delivered = Scripted::new(always, false);
    let asked = Scripted::new(sometimes, true);
    let sink = sink(&[&skipped, &delivered, &asked]);

    emit!(sink, First);
    emit!(sink, First);

    assert_eq!(skipped.calls(), [1, 0, 0]);
    assert_eq!(delivered.calls(), [1, 0, 2]);
    assert_eq!(asked.calls(), [1, 2, 2]);
}

#[test]
fn answers_are_remembered_per_event_type() {
    let processor = Scripted::new(always_first, false);
    let sink = sink(&[&processor]);

    for _ in 0..2 {
        emit!(sink, First);
        emit!(sink, Second);
    }

    assert_eq!(processor.calls(), [2, 0, 2]);
}

#[test]
fn answers_are_remembered_per_sink() {
    let skipped = Scripted::new(never, true);
    let delivered = Scripted::new(always, false);
    let first = sink(&[&skipped]);
    let first_clone = first.clone();
    let second = sink(&[&delivered]);

    emit!(first, First);
    emit!(second, First);
    emit!(first_clone, First);

    assert_eq!(skipped.calls(), [1, 0, 0]);
    assert_eq!(delivered.calls(), [1, 0, 1]);
}

#[test]
fn threads_share_the_answers_of_a_sink() {
    let processor = Scripted::new(never, true);
    let sink = sink(&[&processor]);

    emit!(sink, First);
    emit!(sink, First);
    on_new_thread(|| {
        emit!(sink, First);
        emit!(sink, First);
    });

    assert_eq!(processor.calls(), [1, 0, 0]);
}

/// Emits through its Sink when its thread drops it.
struct EmitsWhenDropped(Sink);

impl Drop for EmitsWhenDropped {
    fn drop(&mut self) {
        emit!(self.0, First);
    }
}

thread_local! {
    static EMITS_WHEN_DROPPED: RefCell<Option<EmitsWhenDropped>> = const { RefCell::new(None) };
}

#[test]
fn thread_local_destructors_can_emit_while_their_thread_exits() {
    let declining = Scripted::new(never, false);
    let wanting = Scripted::new(always, true);
    let sink = sink(&[&declining, &wanting]);

    // A thread joins only after it ran its thread-local destructors.
    std::thread::spawn(move || {
        // Set first, so that the thread drops it after any thread-local
        // state that the emission below creates.
        EMITS_WHEN_DROPPED.with(|slot| *slot.borrow_mut() = Some(EmitsWhenDropped(sink.clone())));
        emit!(sink, First);
    })
    .join()
    .unwrap();

    assert_eq!(declining.calls(), [1, 0, 0]);
    assert_eq!(wanting.calls(), [1, 0, 2]);
}

#[test]
fn a_processor_in_two_sinks_invalidates_both() {
    let processor = Scripted::new(never, true);
    let sinks = [sink(&[&processor]), sink(&[&processor])];
    for sink in &sinks {
        emit!(sink, First);
    }

    processor.answer(always);
    processor.generation.invalidate();
    for sink in &sinks {
        emit!(sink, First);
    }

    assert_eq!(processor.calls(), [4, 0, 2]);
}

#[test]
fn an_arc_around_a_processor_forwards_its_declarations() {
    let processor = Scripted::new(never, true);
    let undeclared = Arc::new(Undeclared::default());
    let sink = Sink::builder("interest_cache")
        .clock(SimpleClock::new_frozen())
        .processors(vec![
            Arc::new(Arc::clone(&processor)) as Arc<dyn EventProcessor>,
            Arc::new(Arc::clone(&undeclared)) as Arc<dyn EventProcessor>,
        ])
        .build();
    emit!(sink, First);
    emit!(sink, First);
    assert_eq!(processor.calls(), [1, 0, 0]);
    assert_eq!(undeclared.interest_calls.load(Ordering::Relaxed), 0);
    assert_eq!(undeclared.asked.load(Ordering::Relaxed), 2);

    processor.answer(always);
    processor.generation.invalidate();
    emit!(sink, First);

    assert_eq!(processor.calls(), [2, 0, 1]);
}

#[test]
fn composites_combine_the_answers_of_their_children() {
    let skipped = Scripted::new(never, true);
    let delivered = Scripted::new(always, false);
    let asked = Scripted::new(sometimes, true);
    let composite = Sink::composite([sink(&[&skipped]), sink(&[&delivered, &asked])]);

    emit!(composite, First);
    emit!(composite, First);

    assert_eq!(skipped.calls(), [1, 0, 0]);
    assert_eq!(delivered.calls(), [1, 0, 2]);
    assert_eq!(asked.calls(), [1, 2, 2]);
}

#[test]
fn a_composite_that_no_child_wants_skips_the_event() {
    let first = Scripted::new(never, true);
    let second = Scripted::new(never, true);
    let composite = Sink::composite([sink(&[&first]), sink(&[&second])]);
    let built = Cell::new(0);

    for _ in 0..2 {
        emit!(composite, {
            built.set(built.get() + 1);
            First
        });
    }

    assert_eq!(built.get(), 0);
    assert_eq!(first.calls(), [1, 0, 0]);
    assert_eq!(second.calls(), [1, 0, 0]);
}

#[test]
fn a_composite_delivers_past_a_child_without_processors() {
    let processor = Scripted::new(sometimes, true);
    let composite = Sink::composite([sink(&[]), sink(&[&processor])]);

    emit!(composite, First);

    assert_eq!(processor.calls(), [1, 1, 1]);
}

#[test]
fn a_composite_sees_when_a_processor_of_a_child_invalidates_its_answers() {
    let quiet = Scripted::new(never, true);
    let changing = Scripted::new(never, true);
    let composite = Sink::composite([sink(&[&quiet]), sink(&[&changing])]);
    emit!(composite, First);

    changing.answer(always);
    changing.generation.invalidate();
    emit!(composite, First);

    assert_eq!(quiet.calls(), [2, 0, 0]);
    assert_eq!(changing.calls(), [2, 0, 1]);
}

struct Bridged {
    type_id: Option<std::any::TypeId>,
}

impl DynEvent for Bridged {
    fn name(&self) -> &'static str {
        "interest_cache.bridged"
    }

    fn body(&self) -> Option<Cow<'static, str>> {
        None
    }

    fn source_file(&self) -> Option<Cow<'static, str>> {
        None
    }

    fn source_line(&self) -> Option<u32> {
        None
    }

    fn source_crate(&self) -> Option<Cow<'static, str>> {
        None
    }

    fn visit_fields(&self, _visitor: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    fn description(&self) -> EventDescription {
        EventDescription::new(self.name(), self.type_id, None, None, false, false)
    }
}

/// An event whose hand-written description carries no type id.
struct Untyped;

impl VisitFields for Untyped {
    const CONTAINS_METRICS: bool = false;

    fn visit_fields(&self, _visitor: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }
}

impl Event for Untyped {
    const DESCRIPTION: EventDescription = EventDescription::new("interest_cache.untyped", None, None, None, false, false);
}

#[test]
fn events_without_a_type_id_ask_for_each_emission() {
    let processor = Scripted::new(never, true);
    let sink = sink(&[&processor]);

    emit_dyn_event(&sink, &Bridged { type_id: None });
    emit!(sink, Untyped);

    assert_eq!(processor.calls(), [0, 2, 2]);
}

#[test]
fn dynamic_events_ask_for_each_emission() {
    let processor = Scripted::new(never, true);
    let sink = sink(&[&processor]);
    // Even a dynamic event that names a type does not use remembered answers.
    let event = Bridged {
        type_id: Some(std::any::TypeId::of::<First>()),
    };

    emit_dyn_event(&sink, &event);
    emit_dyn_event(&sink, &event);

    assert_eq!(processor.calls(), [0, 2, 2]);
}

#[derive(Clone, Default)]
struct CountingSampler {
    sampled: Arc<AtomicUsize>,
}

impl EventSampler for CountingSampler {
    fn sample(&self, _context: &EventSamplingContext<'_>) -> EventSamplingDecision {
        self.sampled.fetch_add(1, Ordering::Relaxed);
        EventSamplingDecision::Continue
    }
}

#[test]
fn sinks_with_a_sampler_ask_for_each_emission() {
    let processor = Scripted::new(never, true);
    let sampler = CountingSampler::default();
    let with_sampler = builder(&[&processor]).event_sampler(sampler.clone()).build();
    let delivered = Scripted::new(always, false);
    let composite = Sink::composite([with_sampler.clone(), sink(&[&delivered])]);

    emit!(with_sampler, First);
    emit!(composite, First);

    assert_eq!(sampler.sampled.load(Ordering::Relaxed), 2);
    assert_eq!(processor.calls(), [0, 2, 2]);
    assert_eq!(delivered.calls(), [1, 0, 1]);
}

#[test]
fn sink_interest_queries_ask_the_processors() {
    let processor = Scripted::new(never, true);
    let sink = sink(&[&processor]);
    emit!(sink, First);

    assert!(sink.is_interested(&First::DESCRIPTION));
    assert_eq!(processor.calls(), [1, 1, 0]);
}

#[test]
fn sink_emit_uses_the_answers_of_the_processors() {
    let skipped = Scripted::new(never, true);
    let delivered = Scripted::new(always, false);
    let sink = sink(&[&skipped, &delivered]);

    for _ in 0..2 {
        sink.emit(|| First, SourceLocation::new("observed", file!(), line!()));
    }

    assert_eq!(skipped.calls(), [1, 0, 0]);
    assert_eq!(delivered.calls(), [1, 0, 2]);
}

#[test]
fn sinks_without_processors_build_no_event() {
    let built = Cell::new(0);
    let make_first = || {
        built.set(built.get() + 1);
        First
    };

    for empty in [Sink::noop(), sink(&[])] {
        emit!(empty, make_first());
        empty.emit(make_first, SourceLocation::new("observed", file!(), line!()));
    }

    assert_eq!(built.get(), 0);
}

/// Emits through its own Sink from inside `interest`, which is not supported.
#[derive(Default)]
struct Reentrant {
    sink: Mutex<Option<Sink>>,
    generation: InterestGeneration,
    interest_calls: AtomicUsize,
    invalidate_once: bool,
    processed: AtomicUsize,
}

#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
impl EventProcessor for Reentrant {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        true
    }

    fn answers_interest(&self) -> bool {
        true
    }

    fn interest(&self, _description: &EventDescription) -> Interest {
        if self.interest_calls.fetch_add(1, Ordering::Relaxed) == 0 && self.invalidate_once {
            self.generation.invalidate();
        }
        let sink = self.sink.lock().unwrap().clone().unwrap();
        emit!(sink, Second);
        Interest::Always
    }

    fn interest_generation(&self) -> Option<InterestGeneration> {
        Some(self.generation.clone())
    }

    fn process(&self, _event: &EventView<'_>) {
        self.processed.fetch_add(1, Ordering::Relaxed);
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

/// Builds a Sink around `processor` and runs `emissions` emissions of `First`.
#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
fn emit_into_reentrant(processor: &Arc<Reentrant>, emissions: usize) {
    let sink = Sink::builder("interest_cache")
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::clone(processor) as Arc<dyn EventProcessor>])
        .build();
    *processor.sink.lock().unwrap() = Some(sink.clone());
    for _ in 0..emissions {
        emit!(sink, First);
    }
    // Breaks the cycle between the Sink and its processor.
    processor.sink.lock().unwrap().take();
}

#[test]
fn emissions_from_inside_interest_are_dropped() {
    let processor = Arc::new(Reentrant::default());

    emit_into_reentrant(&processor, 2);

    // The nested emissions of `Second` are dropped before they are classified,
    // so `interest` runs once, for `First`.
    assert_eq!(processor.interest_calls.load(Ordering::Relaxed), 1);
    assert_eq!(processor.processed.load(Ordering::Relaxed), 2);
}

#[test]
fn an_answer_given_while_the_processor_invalidates_it_is_not_kept() {
    let processor = Arc::new(Reentrant {
        invalidate_once: true,
        ..Reentrant::default()
    });

    emit_into_reentrant(&processor, 3);

    // The first answer came while the processor invalidated its answers, so
    // the second emission asks again and the third one uses the answer.
    assert_eq!(processor.interest_calls.load(Ordering::Relaxed), 2);
    assert_eq!(processor.processed.load(Ordering::Relaxed), 3);
}

/// A processor that emits `Second` into `target` while it processes an event.
struct Forwarding {
    target: Sink,
}

impl EventProcessor for Forwarding {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        true
    }

    fn process(&self, _event: &EventView<'_>) {
        emit!(self.target, Second);
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

fn forwarding_into(target: Sink) -> Sink {
    Sink::builder("interest_cache")
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::new(Forwarding { target }) as Arc<dyn EventProcessor>])
        .build()
}

#[test]
fn a_nested_emission_is_dropped_before_it_is_classified() {
    let processor = Scripted::new(sometimes, true);
    let target = sink(&[&processor]);

    emit!(forwarding_into(target.clone()), First);
    assert_eq!(processor.calls(), [0, 0, 0], "the nested emission was dropped");

    emit!(target, Second);
    assert_eq!(processor.calls(), [1, 1, 1]);
}

#[test]
fn a_nested_emission_is_dropped_even_with_remembered_answers() {
    let processor = Scripted::new(sometimes, true);
    let target = sink(&[&processor]);
    emit!(target, Second);

    emit!(forwarding_into(target), First);

    assert_eq!(processor.calls(), [1, 1, 1], "the nested emission was dropped");
}
