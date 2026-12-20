// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{JoinHandle, yield_now};
use std::time::{Duration, Instant};

use testing::is_mutation_testing;

pub const DEADLINE: Duration = Duration::from_secs(if cfg!(miri) { 120 } else { 10 });

#[derive(Default)]
struct WakeCount(AtomicUsize);

impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Counts wakes and retains the observer's stored waker for ownership assertions.
pub struct Task {
    count: Arc<WakeCount>,
    waker: Waker,
}

impl Task {
    #[must_use]
    pub fn new() -> Self {
        let count = Arc::new(WakeCount::default());
        let waker = Waker::from(Arc::clone(&count));
        Self { count, waker }
    }

    pub fn poll<F: Future + ?Sized>(&self, future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(&self.waker))
    }

    #[must_use]
    pub fn wakes(&self) -> usize {
        self.count.0.load(Ordering::Relaxed)
    }

    /// Includes the observer, its stored waker, and any registration-owned clones.
    #[must_use]
    pub fn references(&self) -> usize {
        Arc::strong_count(&self.count)
    }
}

impl Default for Task {
    fn default() -> Self {
        Self::new()
    }
}

#[expect(clippy::unwrap_used, reason = "thread panics and lost progress must fail the bounded test")]
#[expect(clippy::must_use_candidate, reason = "tests may call join only to wait for completion")]
/// Waits for a worker to finish and returns its result.
///
/// Ordinary runs enforce [`DEADLINE`]. Mutation-testing runs call `JoinHandle::join`
/// directly, so they have no deadline and permit a mutated worker to stop making
/// progress.
///
/// # Panics
///
/// Panics when the worker does not finish before the deadline in an ordinary run
/// or when the worker panics in any run.
pub fn join<T>(thread: JoinHandle<T>) -> T {
    if is_mutation_testing() {
        return thread.join().unwrap();
    }
    let deadline = Instant::now() + DEADLINE;
    while !thread.is_finished() {
        assert!(Instant::now() < deadline, "worker did not finish before the test deadline");
        yield_now();
    }
    thread.join().unwrap()
}
