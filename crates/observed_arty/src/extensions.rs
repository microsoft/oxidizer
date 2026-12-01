// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::task::Poll;

use arty::runtime::hook::{HookFn, TaskObserver, TaskSpawn};
use arty::runtime::{RuntimeBuilder, RuntimeControl};
use observed::Sink;
use observed::context::{Transfer, TransferGuard};

/// Configures Observed sink integration for an Arty runtime.
///
/// Its private fields let later releases add configuration without changing
/// [`ObservedExt::enable_observed`].
///
/// Pass an [`ObservedOptions`], [`Sink`], or `&Sink` to
/// [`ObservedExt::enable_observed`]. The borrowed `Sink` form clones the shared
/// sink handle internally.
#[derive(Clone, Debug)]
pub struct ObservedOptions {
    /// Supplies enrichment for covered async tasks.
    sink: Sink,
}

impl ObservedOptions {
    /// Selects the sink that supplies enrichment for covered async tasks.
    #[inline]
    #[must_use]
    pub const fn new(sink: Sink) -> Self {
        Self { sink }
    }

    /// Returns the sink that supplies the enrichment context.
    #[inline]
    #[must_use]
    pub const fn sink(&self) -> &Sink {
        &self.sink
    }
}

impl From<Sink> for ObservedOptions {
    #[inline]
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

/// Registers a private sink payload with Arty's task-spawn hook.
///
/// Arty relocates this payload to the submitting worker. Keeping it private
/// avoids exposing worker relocation as an `ObservedOptions` contract.
fn task_spawn(options: ObservedOptions) -> HookFn<TaskSpawn, Sink> {
    HookFn::new(options.sink, capture_enrichment)
}

fn capture_enrichment(event: &mut TaskSpawn, sink: &Sink) {
    event.observe_with(sink.transfer_context(), ObservedTask::new);
}

/// Holds task enrichment across polls and the active worker restoration guard.
///
/// The transfer is captured on the submitting thread and remains with the task
/// across pending polls. Arty creates this observer on the destination worker,
/// where the thread-bound guard can safely apply during a poll.
struct ObservedTask {
    /// Captures the submitting thread's enrichment for every task poll.
    transfer: Transfer,
    /// Restores the destination worker's prior context after one active poll.
    ///
    /// The guard owns restoration storage for each poll. Reusing that storage
    /// remains a tracked follow-up in `TODO.md`.
    guard: Option<TransferGuard>,
}

impl ObservedTask {
    /// Creates one observer for a captured task transfer.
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

#[cfg(all(test, not(miri)))]
mod tests {
    use std::alloc::System;
    use std::hint::black_box;

    use alloc_tracker::{Allocator, Session};

    use super::*;

    #[global_allocator]
    static ALLOCATOR: Allocator<System> = Allocator::system();

    // This is an arbitrary inexpensive repeat count that exercises repeated
    // guard creation and drop while keeping the allocation test fast.
    const MEASURED_POLLS: usize = 1_000;

    #[test]
    fn repeated_single_sink_poll_scopes_do_not_allocate() {
        let sink = Sink::builder("allocation_test").build();
        let mut observer = ObservedTask::new(sink.transfer_context());
        observer.poll_start();
        observer.poll_end(Poll::Pending);

        let session = Session::new().no_stdout().no_file();
        let operation = session.operation("poll_scope");
        {
            let _span = operation.measure_thread().iterations(MEASURED_POLLS as u64);
            for _ in 0..MEASURED_POLLS {
                observer.poll_start();
                black_box(());
                observer.poll_end(Poll::Pending);
            }
        }

        let allocations = session
            .to_report()
            .operations()
            .find_map(|(name, operation)| (name == "poll_scope").then(|| operation.total_allocations_count()))
            .unwrap();
        assert_eq!(allocations, 0);
    }
}
