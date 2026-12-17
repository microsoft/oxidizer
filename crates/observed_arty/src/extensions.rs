// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::task::Poll;

use arty::runtime::hook::{HookFn, TaskObserver, TaskSpawn};
use arty::runtime::{RuntimeBuilder, RuntimeControl};
use observed::Sink;
use observed::context::{Transfer, TransferGuard};
use thread_aware::ThreadAware;

/// Configures Observed sink integration for an Arty runtime.
///
/// Its private fields let later releases add configuration without changing
/// [`ObservedExt::enable_observed`].
///
/// Pass this configuration, a [`Sink`], or a `&Sink` to
/// [`ObservedExt::enable_observed`]. The borrowed form clones the sink handle
/// internally.
///
/// Clone this value when another owner needs it. It intentionally does not
/// implement `Copy`, so later configuration fields do not inherit implicit
/// copying without an explicit API decision.
#[derive(Clone, Debug, ThreadAware)]
pub struct ObservedOptions {
    sink: Sink,
}

impl ObservedOptions {
    /// Selects the sink that supplies enrichment for covered async tasks.
    #[must_use]
    pub const fn new(sink: Sink) -> Self {
        Self { sink }
    }

    /// Returns the sink that supplies the enrichment context.
    #[must_use]
    pub const fn sink(&self) -> &Sink {
        &self.sink
    }
}

impl From<Sink> for ObservedOptions {
    fn from(sink: Sink) -> Self {
        Self::new(sink)
    }
}

impl From<&Sink> for ObservedOptions {
    fn from(sink: &Sink) -> Self {
        Self::new(sink.clone())
    }
}

/// Adds Observed sink integration to an Arty runtime.
///
/// The implementation for [`RuntimeBuilder`] registers the task-spawn hook
/// before startup. The implementation for a [`RuntimeControl`] reference
/// registers it on a live runtime. Builder registration covers every async
/// task. Live registration runs immediately on the calling worker and is
/// queued on other workers, so async tasks submitted there before the queue is
/// processed are not covered. Use builder registration when every async task
/// must be covered.
///
/// The current integration transfers sink enrichment into each covered async
/// task. Blocking functions submitted through `spawn_blocking` are not covered.
pub trait ObservedExt: private::Sealed {
    /// The result of enabling Observed sink integration.
    type Output;

    /// Enables the configured sink integration.
    ///
    /// On [`RuntimeBuilder`], this covers every async task. On live
    /// [`RuntimeControl`], registration is queued on other workers and does not
    /// cover async tasks that they submit before processing that queue.
    /// Blocking functions submitted through `spawn_blocking` are not covered.
    fn enable_observed(self, options: impl Into<ObservedOptions>) -> Self::Output;
}

impl ObservedExt for RuntimeBuilder {
    type Output = Self;

    fn enable_observed(self, options: impl Into<ObservedOptions>) -> Self::Output {
        self.on(task_spawn(options.into()))
    }
}

impl ObservedExt for &RuntimeControl {
    type Output = ();

    fn enable_observed(self, options: impl Into<ObservedOptions>) {
        self.on(task_spawn(options.into()));
    }
}

fn task_spawn(options: ObservedOptions) -> HookFn<TaskSpawn, ObservedOptions> {
    HookFn::<TaskSpawn, _>::new(options, |event, options| {
        // Arty moves the captured transfer to the target worker, then creates the
        // observer there. The thread-bound observer stays on that worker.
        event.observe_with(options.sink.transfer_context(), ObservedTask::new);
        Ok(())
    })
}

/// Keeps the task snapshot across polls and restores worker context after each poll.
///
/// See the Arty adapter rationale in `observed/DESIGN.md`.
struct ObservedTask {
    /// Captures the submitting thread's enrichment for this task.
    transfer: Transfer,
    /// Holds the worker's prior context only during a poll. Created on the
    /// target worker because restoring thread-local context is thread-affine.
    guard: Option<TransferGuard>,
}

impl ObservedTask {
    fn new(transfer: Transfer) -> Self {
        Self { transfer, guard: None }
    }
}

impl TaskObserver for ObservedTask {
    fn poll_start(&mut self) {
        self.guard = Some(self.transfer.apply_current_thread());
    }

    fn poll_end(&mut self, _outcome: Poll<()>) {
        self.guard = None;
    }
}

mod private {
    use arty::runtime::{RuntimeBuilder, RuntimeControl};

    pub trait Sealed {}

    impl Sealed for RuntimeBuilder {}
    impl Sealed for &RuntimeControl {}
}

#[cfg(test)]
mod tests {
    use observed::enrichment::{EnrichFnExt, Enrichment, EnrichmentEntry};

    use super::*;

    // Native coverage retains enough repetitions to detect poll-context drift.
    #[cfg(not(miri))]
    const MEASURED_POLLS: usize = 1_000;

    // The first additional poll already checks restoration across a prior poll,
    // so Miri does not need the native stress count.
    #[cfg(miri)]
    const MEASURED_POLLS: usize = 2;

    struct Layer(&'static str);

    impl Enrichment for Layer {
        fn into_entries(self) -> Vec<EnrichmentEntry> {
            vec![EnrichmentEntry::unclassified(self.0, self.0)]
        }
    }

    fn active_keys(sink: &Sink) -> Vec<String> {
        sink.current_enrichments().iter().map(|entry| entry.key().to_string()).collect()
    }

    #[test]
    fn repeated_single_sink_poll_scopes_restore_worker_context() {
        let sink = Sink::builder("allocation_test").build();
        let task_context = (|| sink.transfer_context()).enrich(&sink, Layer("task"))();
        let mut observer = ObservedTask::new(task_context);

        (|| {
            for _ in 0..MEASURED_POLLS {
                let worker_keys = active_keys(&sink);

                observer.poll_start();
                assert_eq!(active_keys(&sink), ["task"]);
                observer.poll_end(Poll::Pending);
                assert_eq!(active_keys(&sink), worker_keys);
            }
        })
        .enrich(&sink, Layer("worker"))();

        assert!(sink.current_enrichments().is_empty());
    }
}
