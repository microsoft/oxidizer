// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Core functionality for the delayed event processor.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use data_privacy::RedactionEngine;
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{FlushError, SinkFlushError};
use performables::Error;
use performables::arc::Arc;
use performables::sync::mutex::{Mutex, MutexGuard};
use performables::sync::once::OnceLock;

use crate::capture::CapturedEvent;

/// Suggested buffer capacity to pass to [`DelayedEventProcessor::new`], as a number of events.
pub const DEFAULT_BUFFER_CAPACITY: usize = 1024;

struct SharedState {
    engine: RedactionEngine,
    inner: OnceLock<Box<[Arc<dyn EventProcessor>]>>,
    buffer: Mutex<VecDeque<CapturedEvent>>,
    // `initialize` holds this lock until its replay ends, so that `flush` can wait for the replay.
    replay: Mutex<()>,
    capacity: usize,
    dropped: AtomicU64,
}

/// The processor half of a delayed event channel.
///
/// Before initialization, it buffers events in memory; after the paired
/// [`DelayedInitSender`] calls [`initialize`](DelayedInitSender::initialize)
/// it forwards directly.
///
/// Before initialization, [`flush`](EventProcessor::flush) returns an error
/// while events are buffered, because they have no destination yet.
///
/// Created via [`DelayedEventProcessor::new`].
pub struct DelayedEventProcessor {
    shared: Arc<SharedState>,
}

impl DelayedEventProcessor {
    /// Creates a delayed processor with the given buffer capacity and
    /// redaction engine.
    ///
    /// `capacity` is the maximum number of events in the buffer.
    ///
    /// Classified field values are redacted at capture time using
    /// `engine`; on replay they are emitted as plain unredacted values.
    ///
    /// Returns a `(processor, sender)` pair. Pass the processor to
    /// [`observed::Sink::builder`], configure it with
    /// [`observed::SinkBuilder::processors`], and call
    /// [`DelayedInitSender::initialize`] once the real processors are ready.
    #[must_use]
    pub fn new(capacity: usize, engine: RedactionEngine) -> (Self, DelayedInitSender) {
        // Pre-allocate up to a modest amount; otherwise grow on demand.
        // #[gamma::skip(iter.min_to_max, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "Initial allocation size is an internal optimization; overflow and retention contracts are tested independently.")]
        let initial = capacity.min(64);
        let shared = Arc::new(SharedState {
            engine,
            inner: OnceLock::new(),
            buffer: Mutex::new(VecDeque::with_capacity(initial)),
            replay: Mutex::new(()),
            capacity,
            dropped: AtomicU64::new(0),
        });
        (
            Self {
                shared: Arc::clone(&shared),
            },
            DelayedInitSender { shared },
        )
    }
}

impl EventProcessor for DelayedEventProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        match self.shared.inner.get() {
            Some(inner) => inner.iter().any(|p| p.is_interested(description)),
            // Pre-init we don't know what the real processors care about;
            // accept everything so nothing is lost.
            None => true,
        }
    }

    fn process(&self, event: &EventView<'_>) {
        // Fast path — lock-free once initialized.
        if let Some(inner) = self.shared.inner.get() {
            forward(inner, event);
            return;
        }

        // Capture eagerly before taking the buffer lock so we
        // hold the lock for the minimum window.
        let captured = (self.shared.capacity > 0).then(|| CapturedEvent::capture(event, &self.shared.engine));
        let mut buf = lock_or_recover(&self.shared.buffer);

        // Re-check under the lock — initialization may have completed
        // between the `get()` above and acquiring the buffer mutex.
        if let Some(inner) = self.shared.inner.get() {
            drop(buf);
            // Forward the live event, as the fast path does, so each destination applies its own redaction.
            forward(inner, event);
            return;
        }

        // Without a buffer, count the drop under the lock, so the report of `initialize` includes it.
        let Some(captured) = captured else {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };

        if buf.len() >= self.shared.capacity {
            buf.pop_front();
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
        }

        buf.push_back(captured);
    }

    fn flush(&self) -> Result<(), FlushError> {
        self.flush_with_replay_lock(lock_or_recover)
    }
}

impl DelayedEventProcessor {
    /// Runs a flush and acquires replay synchronization through `acquire_replay`.
    ///
    /// `initialize` holds the replay lock across replay. Unit tests inject
    /// `acquire_replay` to observe contention before blocking on that lock.
    fn flush_with_replay_lock(&self, acquire_replay: impl FnOnce(&Mutex<()>) -> MutexGuard<'_, ()>) -> Result<(), FlushError> {
        let inner = {
            let buffer = lock_or_recover(&self.shared.buffer);
            match self.shared.inner.get() {
                Some(inner) => inner,
                None if buffer.is_empty() => return Ok(()),
                // Buffered events have no destination until `initialize` runs.
                None => {
                    return Err(FlushError::new(
                        "delayed",
                        format!("buffered events waiting for initialization: {}", buffer.len()),
                    ));
                }
            }
        };

        // `initialize` holds the replay lock from before it publishes the processors
        // until its replay ends, so this waits until the buffered events reach them.
        drop(acquire_replay(&self.shared.replay));

        // Flush every inner processor, then report all failures at once: the
        // aggregate becomes this processor's cause, so nothing is discarded.
        let failures: Vec<_> = inner.iter().filter_map(|p| p.flush().err()).collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(FlushError::new("delayed", SinkFlushError::from_failures(failures)))
        }
    }
}

impl std::fmt::Debug for DelayedEventProcessor {
    // Diagnostic formatting is not part of event buffering or delivery.
    // #[gamma::skip(reason = "Debug formatting is not an event buffering or delivery contract.")]
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let buffered = self.shared.buffer.lock_result().map_or(0, |buffer| buffer.len());

        f.debug_struct(std::any::type_name::<Self>())
            .field("initialized", &self.shared.inner.get().is_some())
            .field("buffered", &buffered)
            .field("capacity", &self.shared.capacity)
            .field("dropped", &self.shared.dropped.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// The initialization half of a delayed event channel.
///
/// Holds the ability to promote the paired [`DelayedEventProcessor`]
/// by calling [`initialize`](Self::initialize), which drains the buffer
/// and switches the processor to direct forwarding.
///
/// If the sender is dropped before `initialize` runs, the processor discards
/// its buffered events, counts them as dropped, and stops accepting events.
///
/// Created via [`DelayedEventProcessor::new`].
#[derive(thread_aware::ThreadAware)]
pub struct DelayedInitSender {
    // Deliberately shared with the paired `DelayedEventProcessor`, not re-homed
    // per worker: both halves are built from one `SharedState` in
    // `DelayedEventProcessor::new`. The processor fills `shared.buffer`; the
    // one-shot `initialize` (which consumes `self`) must drain *that same* buffer
    // and publish the inner processors through `shared.inner`. A per-worker copy
    // would split the channel and lose buffered events, so the `ThreadAware`
    // derive skips this field rather than re-homing it.
    #[thread_aware(skip)]
    shared: Arc<SharedState>,
}

impl DelayedInitSender {
    /// Promotes the processor: installs the inner processors, drains the
    /// buffer through them, and switches the fast path to direct forwarding.
    ///
    /// Consumes `self` — this can only be called once.
    ///
    /// Events from other threads reach the inner processors while the replay
    /// runs, so they can arrive before older buffered events. A flush during
    /// the replay waits until the replay ends. If an inner processor flushes
    /// the same sink during the replay, that flush waits for itself forever.
    pub fn initialize<I>(self, processors: I) -> InitializeReport
    where
        I: IntoIterator<Item = Arc<dyn EventProcessor>>,
    {
        let processors: Box<[Arc<dyn EventProcessor>]> = processors.into_iter().collect();

        // Hold the replay lock from before publishing until the replay ends, so any
        // flush that sees the inner processors waits for the buffered events.
        let _replay = lock_or_recover(&self.shared.replay);
        // Replay outside the buffer lock: an emitter that found no inner processors
        // waits for this lock, and an inner processor can wait for that emitter.
        let (inner, buffered) = {
            let mut buffer = lock_or_recover(&self.shared.buffer);
            // set processors right away to avoid blocking incoming telemetry
            (self.shared.inner.get_or_init(|| processors), std::mem::take(&mut *buffer))
        };

        let mut replayed = 0usize;
        for event in &buffered {
            forward(inner, &event.as_view());
            replayed += 1;
        }

        InitializeReport {
            replayed,
            dropped: self.shared.dropped.load(Ordering::Relaxed),
        }
    }
}

impl Drop for DelayedInitSender {
    fn drop(&mut self) {
        // Without `initialize`, nothing will drain the buffer. An empty processor
        // list stops buffering, and `is_interested` then rejects every event.
        let mut buffer = lock_or_recover(&self.shared.buffer);
        if self.shared.inner.set(Box::default()).is_ok() {
            self.shared.dropped.fetch_add(buffer.len() as u64, Ordering::Relaxed);
            buffer.clear();
        }
    }
}

impl std::fmt::Debug for DelayedInitSender {
    // #[gamma::skip(reason = "Debug formatting is not an initialization or delivery contract.")]
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("initialized", &self.shared.inner.get().is_some())
            .field("capacity", &self.shared.capacity)
            .field("dropped", &self.shared.dropped.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// Report returned by [`DelayedInitSender::initialize`].
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct InitializeReport {
    /// Number of buffered events that the replay offered to the inner
    /// processors, including events that no inner processor accepted.
    pub replayed: usize,
    /// Cumulative number of events dropped due to buffer overflow.
    pub dropped: u64,
}

/// Dispatches a view to every inner processor that's interested.
fn forward(processors: &[Arc<dyn EventProcessor>], view: &EventView<'_>) {
    let description = view.description();
    for p in processors {
        if p.is_interested(&description) {
            p.process(view);
        }
    }
}

/// Acquires a lock while retaining its poison state.
///
/// A panic in another `process()` call can poison the buffer lock, but the
/// buffer is plain owned data and remains safe to inspect or drain. A panic
/// during the replay can poison the replay lock, which protects no data.
fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock_result().unwrap_or_else(Error::into_inner)
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Arc as StdArc, Weak};

    use data_privacy::DataClass;
    use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
    use observed::{Severity, Sink, SinkId, Value, emit, event};
    use observed_testing::{ExpectedEvent, MockProcessor};

    use super::*;

    const SECRET: DataClass = DataClass::new("test", "secret");

    #[event("delayed.poison-recovery")]
    #[info("buffered event")]
    struct BufferedEvent {
        #[unredacted]
        value: i64,
    }

    #[derive(Clone)]
    struct InitializingValue {
        init: Arc<Mutex<Option<DelayedInitSender>>>,
        mock: MockProcessor,
    }

    impl From<InitializingValue> for Value {
        fn from(value: InitializingValue) -> Self {
            let init = value.init.lock().take();
            if let Some(init) = init {
                init.initialize([Arc::new(value.mock).coerce::<dyn EventProcessor>(|arc| arc)]);
            }
            42i64.into()
        }
    }

    #[event("delayed.init-during-capture")]
    #[info]
    struct InitializingEvent {
        #[unredacted]
        value: InitializingValue,
        #[data_class(SECRET)]
        user: &'static str,
    }

    /// Pauses the first replayed event while exposing normal processor behavior.
    struct PausingReplayProcessor {
        /// Records replayed events and handles flushes for the assertion.
        events: MockProcessor,
        /// Signals that initialization entered this processor and then moves out of the fixture.
        paused: performables::sync::mutex::Mutex<Option<Weak<Sender<()>>>>,
        /// Releases the replay only after the test observes flush contention.
        release: performables::sync::mutex::Mutex<Option<Receiver<()>>>,
        /// Records the event count observed by each flush.
        flushed_event_counts: Arc<Mutex<Vec<usize>>>,
    }

    impl EventProcessor for PausingReplayProcessor {
        fn is_interested(&self, _description: &EventDescription) -> bool {
            true
        }

        fn process(&self, event: &EventView<'_>) {
            let paused = self.paused.lock().take().expect("replay pauses once");
            let paused = paused.upgrade().expect("the initializer owns the pause sender");
            paused.send(()).expect("the test observes the replay pause");
            let release = self.release.lock().take().expect("replay releases once");
            testing::recv_with_watchdog(&release).expect("the test releases the replay");
            self.events.process(event);
        }

        fn flush(&self) -> Result<(), FlushError> {
            self.flushed_event_counts.lock().push(self.events.len());
            self.events.flush()
        }
    }

    #[test]
    fn initialization_during_capture_delivers_the_live_event_once() {
        let (processor, init) = DelayedEventProcessor::new(2, RedactionEngine::builder().build());
        let sink = Sink::builder(SinkId::new("delayed-init-during-capture"))
            .processors(vec![Arc::into_std_arc(Arc::new(processor).coerce::<dyn EventProcessor>(|arc| arc))])
            .clock(tick::SimpleClock::new_frozen())
            .build();
        // The destination writes its own marker, which shows that it redacted the event itself.
        let mock = MockProcessor::with_redaction_engine(
            RedactionEngine::builder()
                .add_class_redactor(SECRET, SimpleRedactor::with_mode(SimpleRedactorMode::Insert("destination".into())))
                .build(),
        );

        // Capturing `value` initializes the processor, so `process` finds the inner processors only after capture.
        emit!(
            sink,
            InitializingEvent {
                value: InitializingValue {
                    init: Arc::new(Mutex::new(Some(init))),
                    mock: mock.clone(),
                },
                user: "alice",
            }
        );

        // Like the fast path, this path forwards the live event, so the destination redacts it.
        assert_eq!(
            mock.events(),
            [ExpectedEvent::new("delayed.init-during-capture", Severity::Info)
                .dimension("value", 42i64)
                .dimension("user", "destination")]
        );
    }

    #[test]
    fn zero_capacity_drops_pre_init_events_without_blocking_flush() {
        let (processor, init) = DelayedEventProcessor::new(0, RedactionEngine::builder().build());
        processor.flush().unwrap();
        let sink = Sink::builder(SinkId::new("delayed-zero-capacity"))
            .processors(vec![Arc::into_std_arc(Arc::new(processor).coerce::<dyn EventProcessor>(|arc| arc))])
            .clock(tick::SimpleClock::new_frozen())
            .build();
        emit!(sink, BufferedEvent { value: 1 });

        let mock = MockProcessor::new();
        let report = init.initialize([Arc::new(mock.clone()).coerce::<dyn EventProcessor>(|arc| arc)]);

        assert_eq!((report.replayed, report.dropped, mock.len()), (0, 1, 0));
    }

    #[test]
    fn poisoned_buffer_preserves_events_and_accepts_new_events() {
        static KEY: SinkId = SinkId::new("delayed-poison-recovery");
        let (processor, init) = DelayedEventProcessor::new(2, RedactionEngine::builder().build());
        let processor = Arc::new(processor);
        let sink = Sink::builder(KEY)
            .processors(vec![Arc::into_std_arc(
                Arc::clone(&processor).coerce::<dyn EventProcessor>(|arc| arc),
            )])
            .clock(tick::SimpleClock::new_frozen())
            .build();
        let buffer = &processor.shared.buffer;

        emit!(sink, BufferedEvent { value: 1 });

        // Poison the buffer so the next emit exercises `lock_or_recover`.
        catch_unwind(AssertUnwindSafe(|| {
            let _guard = buffer.lock();
            panic!("poison the event buffer");
        }))
        .unwrap_err();
        assert!(buffer.is_poisoned());

        emit!(sink, BufferedEvent { value: 2 });

        let mock = MockProcessor::new();
        let report = init.initialize([Arc::new(mock.clone()).coerce::<dyn EventProcessor>(|arc| arc)]);

        assert_eq!(report.replayed, 2);
        assert_eq!(report.dropped, 0);
        assert_eq!(
            mock.events(),
            [1i64, 2].map(|value| {
                ExpectedEvent::new("delayed.poison-recovery", Severity::Info)
                    .body("buffered event")
                    .dimension("value", value)
            })
        );
    }

    #[test]
    fn flush_waits_for_initialization_replay_to_finish() {
        let (processor, init) = DelayedEventProcessor::new(2, RedactionEngine::builder().build());
        let processor = Arc::new(processor);
        let sink = Sink::builder(SinkId::new("delayed-flush-during-initialization"))
            .processors(vec![Arc::into_std_arc(
                Arc::clone(&processor).coerce::<dyn EventProcessor>(|arc| arc),
            )])
            .clock(tick::SimpleClock::new_frozen())
            .build();
        emit!(sink, BufferedEvent { value: 1 });

        let events = MockProcessor::new();
        let (paused_tx, paused_rx) = std::sync::mpsc::channel();
        let paused_tx = StdArc::new(paused_tx);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let flushed_event_counts = Arc::new(Mutex::new(Vec::new()));
        let inner = Arc::new(PausingReplayProcessor {
            events: events.clone(),
            paused: Mutex::new(Some(StdArc::downgrade(&paused_tx))),
            release: Mutex::new(Some(release_rx)),
            flushed_event_counts: Arc::clone(&flushed_event_counts),
        });
        let inner = inner.coerce::<dyn EventProcessor>(|arc| arc);

        std::thread::scope(move |scope| {
            // Keep release ownership inside the scope call frame so unwinding disconnects the
            // initializer before `thread::scope` waits for its threads.
            let release_tx = release_tx;
            let (initialized_tx, initialized_rx) = std::sync::mpsc::channel();
            let initializer = scope.spawn(move || {
                // The published processor keeps only a weak sender, so a skipped replay cannot
                // retain the pause channel indefinitely after initialization exits.
                let _paused_tx = paused_tx;
                let report = init.initialize(std::iter::once(inner));
                initialized_tx.send(report).unwrap();
            });

            testing::recv_with_watchdog(&paused_rx).unwrap();

            let (contending_tx, contending_rx) = std::sync::mpsc::channel();
            let (flushed_tx, flushed_rx) = std::sync::mpsc::channel();
            let flusher = scope.spawn({
                let processor = Arc::clone(&processor);
                move || {
                    processor
                        .flush_with_replay_lock(|replay| {
                            assert!(replay.try_lock().is_none());
                            contending_tx.send(()).unwrap();
                            lock_or_recover(replay)
                        })
                        .unwrap();
                    flushed_tx.send(()).unwrap();
                }
            });

            testing::recv_with_watchdog(&contending_rx).unwrap();
            assert!(matches!(initialized_rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
            assert!(matches!(flushed_rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
            assert!(flushed_event_counts.lock().is_empty());

            release_tx.send(()).unwrap();
            let report = testing::recv_with_watchdog(&initialized_rx).unwrap();
            assert_eq!((report.replayed, report.dropped), (1, 0));
            testing::recv_with_watchdog(&flushed_rx).unwrap();
            initializer.join().unwrap();
            flusher.join().unwrap();
            assert_eq!(*flushed_event_counts.lock(), [1]);
        });

        assert_eq!(events.len(), 1);
    }
}
