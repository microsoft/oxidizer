// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Starting tasks, choosing workers, and receiving results.
//!
//! Choose the worker of a new task:
//!
//! - [`RuntimeScheduler`] submits tasks from outside the runtime and lets the
//!   runtime choose a worker.
//! - [`Scheduler::spawn`] uses the worker of the scheduler.
//! - [`Scheduler::spawn_anywhere`] lets the thread pool choose a worker.
//! - [`Scheduler::spawn_at`] uses a worker from
//!   [`RuntimeControl::workers`](crate::runtime::RuntimeControl::workers).
//!
//! After a task starts, it stays on its worker. While the task awaits an
//! operation that is not ready, the worker can poll other ready tasks.
//! Methods that start async tasks take a factory, a function that creates the
//! future. The factory runs on the selected worker, so the future can keep
//! non-[`Send`] state across awaits.
//!
//! Relocation updates the state of a [`ThreadAware`](crate::core::ThreadAware)
//! value for a selected worker. [`Scheduler::spawn_anywhere`] and
//! [`Scheduler::spawn_at`] relocate their data before the factory runs, and
//! relocate the result to the Arty worker that awaits it. Their data and result
//! must implement `ThreadAware`. [`RuntimeScheduler::spawn_anywhere`] does not
//! relocate its result.
//!
//! [`Scheduler::spawn_blocking`] and [`RuntimeScheduler::spawn_blocking`] run
//! synchronous calls that can stop an async worker from running other tasks.
//! These calls run on the threads of the runtime's
//! [`Pool`](crate::runtime::threads::Pool).
//!
//! Await a [`JoinHandle`] to receive the result or a [`JoinError`]. Dropping a
//! `JoinHandle` does not cancel its task.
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
