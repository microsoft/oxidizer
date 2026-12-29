// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(all(test, coverage_nightly), feature(coverage_attribute))]

//! Utilities for driving futures by hand in unit tests.
//!
//! [`FutureTestExt`] adds consuming manual-polling assertions (`unwrap_ready`,
//! `unwrap_pending`, `unwrap_ready_within`, `unwrap_ready_after`,
//! `unwrap_pending_for`) that let a test poll a future a fixed number of times
//! and assert the outcome, without spinning up an async runtime. The
//! lower-level [`poll_once`] primitive performs exactly one poll of an unpinned
//! future.
//!
//! # Usage
//!
//! Add `future_assert` to your dev-dependencies, then import [`FutureTestExt`]:
//!
//! ```
//! use future_assert::FutureTestExt;
//!
//! assert_eq!(async { 7 }.unwrap_ready(), 7);
//! std::future::pending::<()>().unwrap_pending();
//! ```
//!
//! # Polling behavior
//!
//! Every poll uses a no-op waker. Repeated polls happen immediately, without
//! waiting for wakeups or elapsed time. Poll counts describe manual polling,
//! not executor scheduling, and these helpers do not verify waking behavior.
//!
//! The assertion methods consume and drop the supplied future. To keep a
//! future between assertions, pin it and pass a mutable pinned reference:
//!
//! ```
//! use std::cell::Cell;
//! use std::future::poll_fn;
//! use std::pin::pin;
//! use std::task::Poll;
//!
//! use future_assert::FutureTestExt;
//!
//! let ready = Cell::new(false);
//! let mut future = pin!(poll_fn(|_| {
//!     if ready.get() {
//!         Poll::Ready(7)
//!     } else {
//!         Poll::Pending
//!     }
//! }));
//!
//! future.as_mut().unwrap_pending();
//! ready.set(true);
//! assert_eq!(future.as_mut().unwrap_ready(), 7);
//! ```

#![allow(clippy::panic, reason = "Assertion helpers intentionally panic when expectations are not met")]

use std::task::{Context, Poll, Waker};

/// Polls a future exactly once with a no-op waker.
///
/// The future must be [`Unpin`], because it is polled through a mutable
/// reference the caller keeps across polls. Futures produced by `async fn` and
/// `async {}` blocks are `!Unpin`, so either pin them first (for example with
/// [`std::pin::pin!`]) or use the [`FutureTestExt`] methods, which take the
/// future by value and pin it internally.
///
/// Use this when a test needs to inspect external state between polls, or poll
/// the same future from several places. For the common
/// "drive to a known outcome" case, prefer [`FutureTestExt`].
pub fn poll_once<F>(future: &mut F) -> Poll<F::Output>
where
    F: Future + Unpin,
{
    let mut cx = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    future.as_mut().poll(&mut cx)
}

/// Extension trait adding consuming manual-polling assertions for futures in tests.
///
/// Every method takes the future **by value** and pins it internally, so the
/// helpers work directly on `!Unpin` futures (such as the future returned by an
/// `async fn`) with no manual `pin!`.
///
/// # Examples
///
/// ```
/// use future_assert::FutureTestExt;
///
/// assert_eq!(async { 7 }.unwrap_ready(), 7);
/// ```
pub trait FutureTestExt: Future + Sized {
    /// Polls the future exactly once and returns its output, panicking if it is
    /// still `Pending`.
    ///
    /// # Panics
    ///
    /// Panics if the future returns [`Poll::Pending`].
    #[track_caller]
    fn unwrap_ready(self) -> Self::Output {
        let mut fut = std::pin::pin!(self);
        match poll_once(&mut fut) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("expected future to be Ready after one poll, but it was Pending"),
        }
    }

    /// Polls the future exactly once, asserting it is `Pending`, then drops it.
    ///
    /// # Panics
    ///
    /// Panics if the future returns [`Poll::Ready`].
    #[track_caller]
    fn unwrap_pending(self) {
        let mut fut = std::pin::pin!(self);
        assert!(
            poll_once(&mut fut).is_pending(),
            "expected future to be Pending after one poll, but it was Ready"
        );
    }

    /// Polls up to `max_polls` times, returning the first `Ready` output.
    ///
    /// # Panics
    ///
    /// Panics with the poll limit if the future never completes
    /// within `max_polls` polls. A zero limit panics without polling the future.
    #[track_caller]
    fn unwrap_ready_within(self, max_polls: usize) -> Self::Output {
        let mut fut = std::pin::pin!(self);
        for _ in 0..max_polls {
            if let Poll::Ready(value) = poll_once(&mut fut) {
                return value;
            }
        }
        panic!("expected Ready within {max_polls} polls, but no poll returned Ready");
    }

    /// Polls exactly `n_pending` times expecting `Pending`, then once more
    /// expecting `Ready`, returning the output.
    ///
    /// This makes timing expectations explicit and catches off-by-one timing
    /// bugs in state machines.
    ///
    /// # Panics
    ///
    /// Panics if any of the first `n_pending`
    /// polls returns `Ready`, or if the final poll is still `Pending`.
    #[track_caller]
    fn unwrap_ready_after(self, n_pending: usize) -> Self::Output {
        let mut fut = std::pin::pin!(self);
        for i in 0..n_pending {
            match poll_once(&mut fut) {
                Poll::Pending => {}
                Poll::Ready(_) => panic!("expected Pending on poll {} of {n_pending}, but got Ready", i + 1),
            }
        }

        match poll_once(&mut fut) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("expected Ready after {} polls, but got Pending", n_pending + 1),
        }
    }

    /// Polls `n` times, asserting each poll returns `Pending`, then drops the future.
    ///
    /// # Panics
    ///
    /// Panics if any poll returns `Ready`, and panics if `n`
    /// is zero, because zero polls would assert nothing.
    #[track_caller]
    fn unwrap_pending_for(self, n: usize) {
        assert!(n > 0, "unwrap_pending_for requires n > 0; zero polls would assert nothing");
        let mut fut = std::pin::pin!(self);
        for i in 0..n {
            assert!(
                poll_once(&mut fut).is_pending(),
                "expected Pending on poll {} of {n}, but got Ready",
                i + 1
            );
        }
    }
}

impl<F: Future> FutureTestExt for F {}
