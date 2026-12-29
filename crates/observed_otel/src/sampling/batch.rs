// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::cell::Cell;
use std::fmt;
use std::sync::OnceLock;

use opentelemetry::Context;
use performables::arc::Arc;
use smallvec::{SmallVec, smallvec};

use crate::sampling::EventSamplingContext;
use crate::sampling::captured_event::CapturedEvent;

/// Events that an [`EventSampler`](crate::sampling::EventSampler) sends now, or
/// holds to send later, in order.
///
/// To send the events, return the batch from the sampler. To hold the events,
/// store the batch in the sampler. To drop the events, drop the batch.
///
/// For the rules and an example, see
/// [Holding events](crate::sampling::EventSampler#holding-events).
#[derive(Default)]
pub struct SamplingBatch {
    pub(super) events: SmallVec<[Arc<BatchedEvent>; 1]>,
}

impl SamplingBatch {
    /// Creates a batch without events.
    #[must_use]
    #[inline]
    // #[gamma::skip(fn_value.default, reason = "Both the original and the mutation call SamplingBatch::default()")]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Creates a batch with one event.
    #[must_use]
    #[inline]
    pub fn one(context: EventSamplingContext<'_>) -> Self {
        Self {
            events: smallvec![context.into_batched_event()],
        }
    }

    /// Adds an event to the end of the batch.
    #[inline]
    pub fn push(&mut self, context: EventSamplingContext<'_>) {
        self.events.push(context.into_batched_event());
    }

    /// Returns the number of events in the batch.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Returns `true` if the batch has no events.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

/// Adds the events of other batches to the end of the batch.
impl Extend<Self> for SamplingBatch {
    fn extend<I: IntoIterator<Item = Self>>(&mut self, iter: I) {
        self.events.extend(iter.into_iter().flat_map(|batch| batch.events));
    }
}

/// Creates a batch with the events of other batches.
impl FromIterator<Self> for SamplingBatch {
    fn from_iter<I: IntoIterator<Item = Self>>(iter: I) -> Self {
        let mut batch = Self::empty();
        batch.extend(iter);
        batch
    }
}

impl fmt::Debug for SamplingBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

/// One event of a [`SamplingBatch`].
pub(super) struct BatchedEvent {
    // Set at most once: to the copy of the event when the sampler holds it, or
    // to `None` when another call returns the event before it has a copy.
    held: OnceLock<Option<HeldEvent>>,
}

/// A copy of an event that a sampler holds.
pub(super) struct HeldEvent {
    // One copy for each redaction engine of the sampling processor.
    pub(super) redacted_copies: Box<[CapturedEvent]>,
    pub(super) otel_context: Context,
    // The `id` of the sampling processor whose sampler holds the event.
    pub(super) held_by: u64,
}

thread_local! {
    /// An event that no batch refers to. The thread uses it again for its next
    /// event, so that only held events allocate.
    static UNUSED: Cell<Option<Arc<BatchedEvent>>> = const { Cell::new(None) };
}

impl BatchedEvent {
    /// Returns an event that no batch refers to.
    pub(super) fn take_unused() -> Arc<Self> {
        // `try_with` fails while the thread ends. Events can be emitted then.
        UNUSED
            .try_with(Cell::take)
            .ok()
            .flatten()
            .unwrap_or_else(|| Arc::new(Self { held: OnceLock::new() }))
    }

    /// Keeps an event that no batch refers to for the next
    /// [`take_unused`](Self::take_unused).
    pub(super) fn reuse(event: Arc<Self>) {
        // `try_with` fails while the thread ends. The event is then dropped.
        let _ = UNUSED.try_with(|unused| unused.set(Some(event)));
    }

    /// Sets the copy of an event that the sampler stored. Returns `false` if
    /// another call already returned the event.
    pub(super) fn hold(&self, held: HeldEvent) -> bool {
        self.held.set(Some(held)).is_ok()
    }

    /// Returns the copy of the event, to send it. Returns `None` if the event
    /// has no copy yet, and marks the event as returned, so that the thread
    /// that emits the event sends it.
    pub(super) fn held_or_mark_returned(&self) -> Option<&HeldEvent> {
        self.held.get_or_init(|| None).as_ref()
    }

    /// Clears the event for [`reuse`](Self::reuse). Returns `true` if another
    /// call already returned the event.
    pub(super) fn clear(&mut self) -> bool {
        self.held.take().is_some()
    }
}
