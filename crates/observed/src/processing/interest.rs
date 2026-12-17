// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! How long the interest of a processor in an event type holds.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// How long the answer of [`EventProcessor::is_interested`] holds for one
/// event type.
///
/// [`EventProcessor::interest`] returns it, if the processor declares through
/// [`EventProcessor::answers_interest`] that it answers. Each
/// [`Sink`](crate::Sink) remembers the answers of its processors per
/// compile-time event type. A processor that answers
/// [`Never`](Self::Never) or [`Always`](Self::Always) for a type is then not
/// asked again for events of that type.
///
/// # Examples
///
/// A metric processor wants exactly the events that carry a metric. The
/// answer depends only on the description, so it never changes.
///
/// ```
/// use observed::FlushError;
/// use observed::metadata::EventDescription;
/// use observed::processing::{EventProcessor, EventView, Interest};
///
/// struct MetricRecorder;
///
/// impl EventProcessor for MetricRecorder {
///     fn is_interested(&self, description: &EventDescription) -> bool {
///         description.contains_metrics()
///     }
///
///     fn answers_interest(&self) -> bool {
///         true
///     }
///
///     fn interest(&self, description: &EventDescription) -> Interest {
///         if description.contains_metrics() {
///             Interest::Always
///         } else {
///             Interest::Never
///         }
///     }
///
///     fn process(&self, _event: &EventView<'_>) {}
///
///     fn flush(&self) -> Result<(), FlushError> {
///         Ok(())
///     }
/// }
/// ```
///
/// [`EventProcessor::answers_interest`]: crate::processing::EventProcessor::answers_interest
/// [`EventProcessor::interest`]: crate::processing::EventProcessor::interest
/// [`EventProcessor::is_interested`]: crate::processing::EventProcessor::is_interested
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Interest {
    /// The processor never wants events of this type.
    ///
    /// Sinks skip the processor for these events and do not call
    /// [`EventProcessor::is_interested`].
    ///
    /// [`EventProcessor::is_interested`]: crate::processing::EventProcessor::is_interested
    Never,
    /// The processor wants some events of this type, but not all.
    ///
    /// Sinks call [`EventProcessor::is_interested`] for each event, as for a
    /// processor that does not implement [`EventProcessor::interest`].
    ///
    /// [`EventProcessor::interest`]: crate::processing::EventProcessor::interest
    /// [`EventProcessor::is_interested`]: crate::processing::EventProcessor::is_interested
    Sometimes,
    /// The processor wants every event of this type.
    ///
    /// Sinks deliver these events to the processor and do not call
    /// [`EventProcessor::is_interested`].
    ///
    /// [`EventProcessor::is_interested`]: crate::processing::EventProcessor::is_interested
    Always,
}

/// A counter that a processor increments when its [`Interest`] answers change.
///
/// A processor whose answers can change, for example after it reloads its
/// level from configuration, owns one and returns a clone from
/// [`EventProcessor::interest_generation`]. Each [`Sink`](crate::Sink) that
/// holds the processor keeps that clone from the moment it is built. When the
/// counter changes, the Sink drops the answers that it remembers and asks the
/// processor again. All clones share one counter, so a clone is cheap.
///
/// # Examples
///
/// A processor whose answer depends on a switch invalidates its answers when
/// the switch changes.
///
/// ```
/// use std::sync::atomic::{AtomicBool, Ordering};
///
/// use observed::FlushError;
/// use observed::metadata::EventDescription;
/// use observed::processing::{EventProcessor, EventView, Interest, InterestGeneration};
///
/// struct AuditProcessor {
///     enabled: AtomicBool,
///     generation: InterestGeneration,
/// }
///
/// impl AuditProcessor {
///     fn set_enabled(&self, enabled: bool) {
///         self.enabled.store(enabled, Ordering::Relaxed);
///         // The answer of `interest` changed, so every Sink must ask again.
///         self.generation.invalidate();
///     }
/// }
///
/// impl EventProcessor for AuditProcessor {
///     fn is_interested(&self, _description: &EventDescription) -> bool {
///         self.enabled.load(Ordering::Relaxed)
///     }
///
///     fn answers_interest(&self) -> bool {
///         true
///     }
///
///     fn interest(&self, _description: &EventDescription) -> Interest {
///         if self.enabled.load(Ordering::Relaxed) {
///             Interest::Always
///         } else {
///             Interest::Never
///         }
///     }
///
///     fn interest_generation(&self) -> Option<InterestGeneration> {
///         Some(self.generation.clone())
///     }
///
///     fn process(&self, _event: &EventView<'_>) {}
///
///     fn flush(&self) -> Result<(), FlushError> {
///         Ok(())
///     }
/// }
///
/// let processor = AuditProcessor {
///     enabled: AtomicBool::new(false),
///     generation: InterestGeneration::new(),
/// };
/// processor.set_enabled(true);
/// ```
///
/// [`EventProcessor::interest_generation`]: crate::processing::EventProcessor::interest_generation
#[derive(Clone, Debug, Default)]
pub struct InterestGeneration(Arc<AtomicU64>);

impl InterestGeneration {
    /// Creates a counter.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "The constructor body is already exactly Self::default()")]
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes every Sink that holds the processor ask
    /// [`EventProcessor::interest`] again.
    ///
    /// Make the change first, then call this method. Until the call, Sinks
    /// skip or deliver events based on the old answer, and a Sink that asks
    /// before the change takes effect can remember the old answer.
    ///
    /// The call is one atomic increment. After it, each Sink asks the
    /// processor again for each event type, so do not call it per event.
    ///
    /// [`EventProcessor::interest`]: crate::processing::EventProcessor::interest
    pub fn invalidate(&self) {
        // Release: a Sink that loads the new value also sees the change that preceded the call.
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Any step changes the generation, and a change is all that invalidation needs.")]
        self.0.fetch_add(1, Ordering::Release);
    }

    /// Returns how often [`invalidate`](Self::invalidate) ran.
    #[inline]
    pub(crate) fn current(&self) -> u64 {
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Every read sees the same offset, so comparisons between generations keep their results.")]
        self.0.load(Ordering::Acquire)
    }
}
