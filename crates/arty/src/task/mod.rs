// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Starting tasks, choosing workers, and awaiting results.
//!
//! Each async task stays on one worker thread. Spawn methods take a factory that builds the future
//! on the target worker, so the future can hold non-[`Send`] state across awaits.
//!
//! Inside a task, use [`Scheduler`] (from [`Context`]) to submit work:
//!
//! - [`spawn`](Scheduler::spawn) runs a task on the scheduler's worker.
//! - [`spawn_anywhere`](Scheduler::spawn_anywhere) lets the thread pool pick a worker and relocates
//!   [`ThreadAware`](crate::core::ThreadAware) inputs and results.
//! - [`spawn_at`](Scheduler::spawn_at) targets a worker from
//!   [`RuntimeControl`](crate::runtime::RuntimeControl) and relocates inputs and results.
//! - [`spawn_blocking`](Scheduler::spawn_blocking) runs a blocking function on the blocking pool.
//!
//! From synchronous code outside the runtime, use [`RuntimeScheduler`] to
//! [`block_on`](RuntimeScheduler::block_on) a future or submit work with
//! [`spawn_anywhere`](RuntimeScheduler::spawn_anywhere) and
//! [`spawn_blocking`](RuntimeScheduler::spawn_blocking).
//!
//! Await a [`JoinHandle`] to receive the result or a [`JoinError`]. Dropping a `JoinHandle` does
//! not cancel its task.
//!
//! # Examples
//!
//! ```
//! # #[cfg(all(feature = "macros", feature = "rt"))]
//! # #[arty::main]
//! # async fn main(cx: arty::task::Context) -> Result<(), arty::task::JoinError> {
//! let local = cx.scheduler().spawn(async |_| 20);
//! let anywhere = cx.scheduler().spawn_anywhere(20, |n| async move { n });
//! let blocking = cx.scheduler().spawn_blocking(|| 2);
//! assert_eq!(local.await? + anywhere.await? + blocking.await?, 42);
//! # Ok(())
//! # }
//! # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
//! ```
//!
//! # Task source locations
//!
//! Arty records each task's source file, line, and column for diagnostics.
//! Async task locations also appear in [`TaskSpawn`](crate::runtime::hook::TaskSpawn)
//! debug output.
//! The compiler creates the location data at compile time. Capture is cheap:
//! it passes a static reference, without a stack walk.
//!
//! For direct calls, add `#[track_caller]` to every helper in the spawn call
//! chain to preserve the caller's location. Use regular `fn` wrappers, not
//! `async fn`: the attribute does not track callers across future polls or
//! callbacks. Calls through a function pointer report the tracked wrapper's
//! definition location instead of the outer call site.
//!
//! ```
//! # #[cfg(all(feature = "macros", feature = "rt"))]
//! use arty::task::{JoinHandle, Scheduler};
//!
//! # #[cfg(all(feature = "macros", feature = "rt"))]
//! #[track_caller]
//! fn spawn_answer(scheduler: &Scheduler) -> JoinHandle<u32> {
//!     scheduler.spawn(async |_| 42)
//! }
//!
//! # #[cfg(all(feature = "macros", feature = "rt"))]
//! #[arty::main]
//! async fn main(cx: arty::task::Context) -> Result<(), arty::task::JoinError> {
//!     // Arty records this line, not the spawn inside the helper.
//!     let task = spawn_answer(cx.scheduler());
//!     assert_eq!(task.await?, 42);
//!     Ok(())
//! }
//! # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
//! ```
//!
//! This adds source information, not task names or application metadata.

pub(crate) mod context;
pub(crate) mod handle;
pub(crate) mod preparation;
mod runtime_scheduler;
pub(crate) mod scheduler;

#[doc(inline)]
pub use context::Context;
#[doc(inline)]
pub use handle::{JoinError, JoinHandle};
#[doc(inline)]
pub use runtime_scheduler::RuntimeScheduler;
#[doc(inline)]
pub use scheduler::Scheduler;
