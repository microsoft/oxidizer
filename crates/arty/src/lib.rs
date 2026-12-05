// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(
    not(any(test, all(feature = "rt", feature = "macros", feature = "test-util"))),
    expect(
        rustdoc::broken_intra_doc_links,
        reason = "feature-gated items are unavailable in partial documentation builds"
    )
)]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/arty/favicon.ico")]

//! Single-threaded, thread-aware runtime for async applications.
//!
//! Each async task stays on one worker thread for its entire life, so tasks can keep thread-local
//! and non-[`Send`] state across awaits. A value that passes between workers can implement
//! [`ThreadAware`](core::ThreadAware) to update its state for the worker that receives it. This
//! update is called relocation.
//!
//! # Quickstart
//!
//! ```sh
//! cargo add arty
//! ```
//!
//! ```rust
//! # #[cfg(all(feature = "macros", feature = "rt"))]
//! use arty::task::{Context, JoinError};
//!
//! # #[cfg(all(feature = "macros", feature = "rt"))]
//! #[arty::main]
//! async fn main(cx: Context) -> Result<(), JoinError> {
//!     let answer = cx.scheduler().spawn(async |_| 6 * 7).await?;
//! #   assert_eq!(answer, 42);
//!     println!("{answer}");
//!     Ok(())
//! }
//! # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
//! ```
//!
//! [`main`] starts the runtime, and stops it when `main` returns. Shutdown cancels pending tasks, so
//! await child tasks before you return. [`Scheduler::spawn`](crate::task::Scheduler::spawn) starts a
//! task on the thread of the scheduler.
//!
//! # Modules
//!
//! - [`runtime`] creates, configures, and stops a runtime.
//! - [`task`] starts tasks, selects their workers, and receives their results.
//! - [`time`] provides clocks, delays, and simulated time in tests.
//! - [`io`] connects I/O libraries to the runtime.
//! - [`core`] describes workers and relocation.
//!
//! # Features
//!
//! - `rt` (default) enables the runtime, task, and I/O APIs. It reports workers and tasks to
//!   Seismograph, and enables the `seismograph` feature of `performables`. The default
//!   [`MonitorPolicy`](crate::runtime::policy::MonitorPolicy) turns monitoring off for tests,
//!   doctests, documentation examples, and Miri, and on elsewhere. With monitoring on, the runtime
//!   accepts local connections from the Seismograph CLI. Event
//!   recording stays off until the application or the CLI turns it on.
//! - `macros` (default) enables [`main`] and [`test`], and `rt`.
//! - `test-util` enables testing utilities, such as [`ClockControl`](crate::time::ClockControl).
//!   Enable it only in dev-dependencies.

#[cfg(all(test, not(miri)))]
extern crate self as arty;

use arty_io_core as _;
/// Runs an async `main` function on an Arty runtime.
///
/// Apply it to an `async fn` without arguments or with one owned [`Context`](crate::task::Context)
/// argument. The name of the argument must be an identifier, such as `cx`. The attribute creates a
/// synchronous function with the same visibility and return type. The body runs on an Arty worker,
/// and the runtime stops when the body returns. Shutdown cancels pending tasks, so await child tasks
/// first. Enable the `macros` feature to use this attribute.
///
/// # Options
///
/// - `workers = N` starts `N` async workers, where `N` is a positive integer literal. The default is
///   one worker. Workers share processors if there are fewer processors. The count does not limit the
///   threads for blocking functions.
/// - `workers = all` starts one async worker for each available processor.
/// - `monitor = enabled` or `monitor = disabled` turns the local Seismograph monitor on or off. The
///   default is [`MonitorPolicy::auto`](crate::runtime::policy::MonitorPolicy::auto).
/// - `panic = shutdown` (default) or `panic = ignore` stops the runtime, or keeps it running, after
///   Arty catches a task panic.
///
/// For other settings, such as clocks or a custom [`Pool`](crate::runtime::threads::Pool), use
/// [`RuntimeBuilder`](crate::runtime::RuntimeBuilder).
///
/// # Panics
///
/// Panics if the runtime cannot start or stop, or if the main task is cancelled. The attribute stops
/// the runtime first, and then returns the value of the body or continues its panic. If the main task
/// and shutdown both fail, the panic reports the failure of the main task. If a runtime failure
/// cancels the main task, the panic message includes that failure.
///
/// An error that the body returns stays its return value. To handle runtime errors yourself, use
/// [`RuntimeBuilder::build`](crate::runtime::RuntimeBuilder::build),
/// [`RuntimeScheduler::block_on`](crate::task::RuntimeScheduler::block_on), and
/// [`Runtime::stop`](crate::runtime::Runtime::stop).
///
/// # Examples
///
/// ```
/// # #[cfg(all(feature = "macros", feature = "rt"))]
/// #[arty::main(workers = 2)]
/// async fn main(cx: arty::task::Context) {
///     let answer = cx.scheduler().spawn(async |_| 42).await.unwrap();
///     assert_eq!(answer, 42);
/// }
/// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
/// ```
#[cfg(any(test, feature = "macros"))]
#[doc(inline)]
pub use arty_macros::main;
/// Runs an async test on an Arty runtime.
///
/// Apply it to an `async fn` without arguments or with one owned [`Context`](crate::task::Context)
/// argument. Each test starts its own runtime, runs the body on a worker, and stops the runtime when
/// the body returns. The test keeps its return type, visibility, and attributes such as
/// `#[should_panic]` and `#[ignore]`. An ignored test starts no runtime unless the test runner runs
/// it. Enable the `macros` feature to use this attribute.
///
/// The options of [`main`] also apply. By default, a test uses one worker, monitoring is off, and a
/// task panic that Arty catches stops the runtime. Use `monitor = enabled` to test monitoring.
///
/// # Simulated time
///
/// With the `test-util` feature, add a second owned [`ClockControl`](crate::time::ClockControl)
/// argument with another name. It controls the clocks of the runtime, also with `workers`, and its
/// type can be an alias or an associated type. Time starts at the UNIX epoch and advances only
/// through the control. See [`time`] for an example. For a custom runtime builder, create the control
/// in a synchronous test, and pass it to [`RuntimeBuilder::clock`](crate::runtime::RuntimeBuilder::clock).
///
/// # Panics
///
/// Panics if the runtime cannot start or stop, or if the body is cancelled. The attribute stops the
/// runtime before it reports the outcome of the test. If the body panics and shutdown also fails, the
/// panic of the body continues with its original value, so `#[should_panic(expected = "...")]`
/// matches its message. If a runtime failure cancels the body, the panic message includes that
/// failure. An error that the body returns stays its return value.
///
/// # Examples
///
/// ```test_harness
/// # #[cfg(all(feature = "macros", feature = "rt"))]
/// #[arty::test]
/// async fn answer(cx: arty::task::Context) {
///     assert_eq!(cx.scheduler().spawn(async |_| 42).await.unwrap(), 42);
/// }
/// ```
#[cfg(any(test, feature = "macros"))]
#[doc(inline)]
pub use arty_macros::test;

#[cfg(any(test, feature = "rt"))]
pub mod io;
#[cfg(any(test, feature = "rt"))]
pub mod runtime;
#[cfg(any(test, feature = "rt"))]
pub mod task;

/// Worker identity, and relocation of values between workers.
///
/// A [`Thread`](crate::core::Thread) identifies a worker by its runtime [`Owner`](crate::core::Owner),
/// its operating-system thread, and its [`NumaNode`](crate::core::NumaNode), a group of processors
/// near the same memory. It does not own the thread or keep the runtime running.
///
/// Relocation updates the state of a value for the worker that receives it. Implement
/// [`ThreadAware`](crate::core::ThreadAware) for values that need it. Relocation does not move a
/// running task.
///
/// # Examples
///
/// ```
/// # #[cfg(all(feature = "macros", feature = "rt"))]
/// # #[arty::main]
/// # async fn main(cx: arty::task::Context) {
/// let worker: &arty::core::Thread = cx.thread();
/// assert_eq!(worker.id(), std::thread::current().id());
/// # }
/// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
/// ```
pub mod core {
    #[doc(inline)]
    pub use thread_aware_core::{NumaNode, Owner, Thread, ThreadAware};
}

/// Clocks, delays, and simulated time in tests.
///
/// Each task gets a [`Clock`](crate::time::Clock) through
/// [`Context::clock`](crate::task::Context::clock), and the runtime drives its timers. A busy worker
/// can resume a task later than its delay. For timeouts and other extension traits, add the [`tick`]
/// crate as a direct dependency. A timeout limits the wait for a result, but does not cancel a
/// spawned task.
///
/// ```
/// # #[cfg(all(feature = "macros", feature = "rt"))]
/// # #[arty::main]
/// # async fn main(cx: arty::task::Context) {
/// # use std::time::Duration;
/// cx.clock().delay(Duration::from_millis(1)).await;
/// # }
/// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
/// ```
///
/// # Simulated time
///
/// With the `test-util` feature, add a [`ClockControl`](crate::time::ClockControl) argument to
/// [`arty::test`](crate::test). Time then starts at the UNIX epoch and advances only through the
/// control. A delay starts its timer when it is first polled, so poll it before you advance time.
/// `auto_advance_timers(true)` advances time when a timer starts, but does not order timers that
/// overlap. `auto_advance(duration)` advances time when code reads the clock.
///
/// ```test_harness
/// # use std::time::Duration;
/// # #[cfg(all(feature = "macros", feature = "rt", feature = "test-util"))]
/// #[arty::test]
/// async fn delay(cx: arty::task::Context, control: arty::time::ClockControl) {
///     let watch = cx.clock().stopwatch();
///     control.advance(Duration::from_secs(30));
///     assert_eq!(watch.elapsed(), Duration::from_secs(30));
/// }
/// ```
///
/// For a custom runtime builder, pass a clone of the control to
/// [`RuntimeBuilder::clock`](crate::runtime::RuntimeBuilder::clock).
///
/// # Without an Arty runtime
///
/// `Clock` works without a runtime, but its delays then need a timer driver or controlled time. See
/// [`tick`] for clocks outside Arty, such as `tick::SimpleClock`.
pub mod time {
    #[doc(inline)]
    pub use tick::Clock;
    #[cfg(any(test, feature = "test-util"))]
    #[doc(inline)]
    pub use tick::ClockControl;
}
