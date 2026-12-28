// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

use arty_executor::TaskCompletion;
use performables::arc::Arc;

use crate::task::handle::{JoinHandle, JoinHandlePool, Sender};
use crate::task::preparation::discard_panicking_drop;

pub(crate) type BlockingJob = Box<dyn FnOnce() + Send + 'static>;

pub(crate) fn prepare_blocking<F, R>(
    result_pool: &JoinHandlePool,
    body: F,
    monitoring: Option<seismograph_runtime::blocking::Task>,
    in_flight: Option<Arc<AtomicUsize>>,
) -> (BlockingJob, JoinHandle<R>)
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (handle, result_tx) = result_pool.handle();
    let task = BlockingFunction {
        pending: Some((body, result_tx)),
    };
    let job: BlockingJob = match monitoring {
        Some(mut monitoring) => Box::new(move || {
            monitoring.started();
            task.run(|outcome| monitoring.complete(outcome), in_flight);
        }),
        None => Box::new(move || task.run(|_| {}, in_flight)),
    };
    (job, handle)
}

struct BlockingFunction<F, R: Send + 'static> {
    pending: Option<(F, Sender<R>)>,
}

impl<F, R> BlockingFunction<F, R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    fn run(mut self, finished: impl FnOnce(seismograph_runtime::TaskOutcome), in_flight: Option<Arc<AtomicUsize>>) {
        let (body, result_tx) = self.pending.take().expect("a blocking task is consumed exactly once");
        let outcome = catch_unwind(AssertUnwindSafe(body));
        let task_outcome = if outcome.is_ok() {
            seismograph_runtime::TaskOutcome::Completed
        } else {
            seismograph_runtime::TaskOutcome::Panicked
        };
        finished(task_outcome);
        if let Some(in_flight) = in_flight {
            // Release the in-flight slot before waking the JoinHandle so a sequential
            // submission after `.join()` / `.await` cannot observe a stale count and grow.
            in_flight.fetch_sub(1, Ordering::SeqCst);
        }
        match outcome {
            Ok(result) => result_tx.completed(result),
            Err(panic) => result_tx.panicked(panic, None),
        }
    }
}

impl<F, R: Send + 'static> Drop for BlockingFunction<F, R> {
    fn drop(&mut self) {
        let Some((body, result_tx)) = self.pending.take() else {
            return;
        };
        discard_panicking_drop(body);
        drop(result_tx);
    }
}
