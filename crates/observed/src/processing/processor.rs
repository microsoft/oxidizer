// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Event processor trait - the abstract dispatch contract.
//!
//! `observed` defines this trait but does not provide concrete log/metric
//! processors itself. Concrete processors that target `OTel` providers live
//! in separate destination crates; raw third-party processors implement
//! this trait directly.

use std::sync::Arc;

use super::{EventView, Interest, InterestGeneration};
use crate::FlushError;
use crate::metadata::EventDescription;

/// A processor that receives lazy event views.
///
/// One processor typically represents one target (e.g. one log destination or
/// one metric destination). Each processor owns its own redactor
/// (typically a [`data_privacy::RedactionEngine`]) privately.
///
/// The emission infrastructure builds an [`EventView`] and passes it to
/// [`process()`](EventProcessor::process). The processor pulls only the
/// fields it needs - skipped fields never invoke their redaction closure.
///
/// Processors that only care about a subset of events (e.g. logs-only or
/// metrics-only) select them through
/// [`is_interested()`](EventProcessor::is_interested). A processor whose answer
/// is the same for every event of a type can declare it through
/// [`answers_interest()`](EventProcessor::answers_interest) and
/// [`interest()`](EventProcessor::interest), so Sinks stop asking for that type.
pub trait EventProcessor: Send + Sync {
    /// Decides whether this processor wants the event.
    ///
    /// Called at most once per emission for each Sink the processor belongs
    /// to, and not at all when that Sink's
    /// [`EventSampler`](crate::EventSampler) drops the event without asking,
    /// or when [`interest()`](Self::interest) answered [`Interest::Never`] or
    /// [`Interest::Always`] for the event type. Keep it cheap.
    ///
    /// [`Sink::is_interested`](crate::Sink::is_interested) can also call this
    /// independently of emission. Those probes do not reserve recipients or
    /// replace the checks performed for a later emission.
    ///
    /// It is both the lazy-construction gate and the per-processor routing
    /// decision: the event closure runs only when at least one processor
    /// returns `true` or answered [`Interest::Always`], and a processor that
    /// returns `false` never receives the event even when a peer is interested.
    ///
    /// # Nested telemetry is not supported
    ///
    /// Do not emit from inside `is_interested()`, including to a different
    /// [`Sink`](crate::Sink). Report processor-internal failures through a
    /// non-`observed` channel instead.
    fn is_interested(&self, description: &EventDescription) -> bool;

    /// Declares whether this processor answers [`interest()`](Self::interest).
    ///
    /// A [`Sink`](crate::Sink) reads this once, when it is built. A Sink in
    /// which no processor answers never calls `interest()` and does no lookup
    /// per emission. The default returns `false`.
    ///
    /// Return `true` if you implement `interest()`. Otherwise the Sink treats
    /// the processor as if it answered [`Interest::Sometimes`] for every event
    /// type.
    fn answers_interest(&self) -> bool {
        false
    }

    /// Declares how long the answer of [`is_interested()`](Self::is_interested)
    /// holds for an event type.
    ///
    /// A Sink calls this only if [`answers_interest()`](Self::answers_interest)
    /// returned `true`. It calls it when it meets a compile-time event type for
    /// the first time, and remembers the answer. Threads that meet the type at
    /// the same time can each call it. The Sink uses the answer as follows:
    ///
    /// - [`Interest::Never`]: the Sink skips this processor for events of this
    ///   type and does not call `is_interested()`.
    /// - [`Interest::Always`]: the Sink delivers every event of this type to
    ///   this processor and does not call `is_interested()`.
    /// - [`Interest::Sometimes`]: the Sink calls `is_interested()` for each
    ///   event.
    ///
    /// The default answers `Sometimes`, which is correct for every processor.
    /// Answer `Never` only if `is_interested()` returns `false` for every event
    /// with this description, and `Always` only if it returns `true` for every
    /// such event.
    ///
    /// Sinks use the answer only for [`Event`](crate::Event) types whose
    /// description has a [type id](EventDescription::type_id). For dynamic
    /// events, in Sinks with an [`EventSampler`](crate::EventSampler), and in
    /// [`Sink::is_interested`](crate::Sink::is_interested), they call
    /// `is_interested()` instead. A Sink also has room for a fixed number of
    /// event types. For a type without room, it calls `is_interested()` for
    /// each event.
    ///
    /// A processor that forwards events to inner processors combines their
    /// answers. It answers `Never` only if no inner processor can want the
    /// event, and `Always` only if it wants every event of the type itself.
    ///
    /// # Changing answers
    ///
    /// A `Never` or `Always` answer must hold until the processor calls
    /// [`InterestGeneration::invalidate`] on the generation that it returns
    /// from [`interest_generation()`](Self::interest_generation). If the
    /// answer can change, for example after a configuration reload, make the
    /// change first and then call `invalidate`. A processor without a
    /// generation must never change a `Never` or `Always` answer.
    ///
    /// # Nested telemetry is not supported
    ///
    /// Do not emit from inside `interest()`. Sinks drop such events.
    fn interest(&self, _description: &EventDescription) -> Interest {
        Interest::Sometimes
    }

    /// Returns the counter that this processor increments when its
    /// [`interest()`](Self::interest) answers change.
    ///
    /// A Sink reads this once, when it is built, and only if
    /// [`answers_interest()`](Self::answers_interest) returned `true`. The
    /// default returns `None`, which declares that the answers never change.
    // #[gamma::skip(fn_value.some_default, option.none_to_some, tag = "equivalent", reason = "Inside observed, a generation that never changes behaves like no generation; the tests of observed_delayed cover the difference.")]
    fn interest_generation(&self) -> Option<InterestGeneration> {
        None
    }

    /// Processes an event by pulling fields and enrichments from the view.
    ///
    /// The processor owns its own redaction engine and passes it to getter
    /// closures when extracting field values.
    ///
    /// # Nested telemetry is not supported
    ///
    /// Do not emit from inside `process()`, including to a different
    /// [`Sink`](crate::Sink). Report processor-internal failures through a
    /// non-`observed` channel instead.
    fn process(&self, event: &EventView<'_>);

    /// Forces any buffered telemetry produced by this processor out to its
    /// final destination, surfacing errors. Idempotent and non-terminating -
    /// the processor remains usable after `flush()` returns. Implementors
    /// with nothing to flush should return `Ok(())`.
    ///
    /// [`Sink::flush`](crate::Sink::flush) iterates all registered
    /// processors and calls this; it reports every failure, not just the first.
    ///
    /// Build the error with `FlushError::new("my-processor", source)`: a sink
    /// only ever holds `dyn EventProcessor`, so the processor's identity has to
    /// be named here, at the implementation site.
    ///
    /// # Errors
    ///
    /// Returns a [`FlushError`] if flushing buffered telemetry to the final
    /// destination fails.
    fn flush(&self) -> Result<(), FlushError>;
}

impl<T: EventProcessor + ?Sized> EventProcessor for Arc<T> {
    fn is_interested(&self, description: &EventDescription) -> bool {
        (**self).is_interested(description)
    }

    fn answers_interest(&self) -> bool {
        (**self).answers_interest()
    }

    fn interest(&self, description: &EventDescription) -> Interest {
        (**self).interest(description)
    }

    fn interest_generation(&self) -> Option<InterestGeneration> {
        (**self).interest_generation()
    }

    fn process(&self, event: &EventView<'_>) {
        (**self).process(event);
    }

    fn flush(&self) -> Result<(), FlushError> {
        (**self).flush()
    }
}
