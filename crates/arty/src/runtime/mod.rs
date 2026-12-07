// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Creating, configuring, and stopping a runtime.
//!
//! [`Runtime`] runs async tasks from synchronous code and controls when the workers stop. Each
//! async task stays on one worker thread until it finishes or is cancelled. A
//! [`Pool`](threads::Pool) provides the async workers and the threads for blocking functions.
//! [`ThreadPool`] is the default pool, and the [`threads`] module contains the types for other
//! pools. A pool can keep its [`ThreadRegistry`](threads::ThreadRegistry) to let other threads
//! attach later, for example a thread of a C or C++ host that calls into Rust.
//!
//! Each task receives a [`Context`](crate::task::Context) with its scheduler, its clock, and the
//! [`RuntimeControl`]. [`Runtime::scheduler`] lets the thread pool choose the worker for new
//! tasks, while [`Context::scheduler`](crate::task::Context::scheduler) keeps child tasks on the
//! worker of their parent. The [`task`](crate::task), [`time`](crate::time), and
//! [`io`](crate::io) modules describe these services.
//!
//! # Configuration
//!
//! [`Runtime::new`] starts a runtime with the [defaults](#defaults). [`Runtime::builder`] returns
//! a [`RuntimeBuilder`], which sets the name, the thread pool, the clock, the
//! [monitoring policy](policy), and the [hooks](hook) before any worker starts.
//! [`RuntimeBuilder::build`] rejects invalid configuration and starts the runtime.
//!
//! With `macros` enabled, [`arty::main`](crate::main) and [`arty::test`](crate::test) create and
//! stop the runtime. Their arguments set the worker count, monitoring, and the response to task
//! panics. Their documentation lists the syntax and their other defaults. Use [`RuntimeBuilder`]
//! for other configuration, to receive configuration errors, and to choose when the runtime stops.
//!
//! ## Defaults
//!
//! - The runtime name is `arty`. Async threads use `arty-async-<index>`, and blocking threads use
//!   `arty-blocking-<thread index>`.
//! - [`ThreadPool::new`] starts one async worker with a 2 MiB stack. A larger `RUST_MIN_STACK`
//!   value overrides this size.
//! - The same pool runs the blocking functions. It starts with zero blocking threads and adds
//!   threads on demand up to the number of available processors by default. Use
//!   [`ThreadPool::max_blocking_threads`] to set another limit. Arty provides only minimal
//!   configuration for its blocking pool. If you need more control over how a pool schedules
//!   blocking functions, use an external crate such as `vicinal`.
//! - The clock follows real time.
//! - [`MonitorPolicy::auto`](policy::MonitorPolicy::auto) disables monitoring for tests,
//!   doctests, documentation examples, and Miri. It enables monitoring in other environments.
//! - Without a [`TaskPanic`](hook::TaskPanic) hook, the runtime stops after Arty catches a panic
//!   while it creates or polls an async task. A panic in a blocking function returns through its
//!   join handle and does not stop the runtime.
//!
//! # Monitoring
//!
//! A monitor is a local connection through which the Seismograph CLI collects diagnostics. Each
//! runtime with monitoring enabled owns one connection and removes it after its workers stop.
//! [`RuntimeBuilder::name`] sets the runtime name that the CLI shows.
//! [`MonitorPolicy::enabled`](policy::MonitorPolicy::enabled) and
//! [`MonitorPolicy::disabled`](policy::MonitorPolicy::disabled) override the automatic selection.
//!
//! The runtime reports its own state and the state of its async workers. Task state comes from
//! retained lifecycle events, so a task that emits no event after recording starts does not appear.
//! A blocking function counts as queued from its submission until a thread runs it.
//!
//! The recorder and the diagnostic sources are process-wide. Recording, clearing event buffers,
//! and snapshot capture through one connection can affect or include other runtimes in the same
//! process. Monitor startup does not enable event recording, change the recorder configuration,
//! or install an allocator.
//!
//! # Shutdown
//!
//! [`Runtime`] owns the workers. Keep it alive until the tasks that you need finish. Schedulers and
//! [`Context`](crate::task::Context) values do not keep the runtime running.
//! [`RuntimeControl::shutdown`] requests shutdown without waiting. [`Runtime::stop`] takes
//! ownership of the runtime, waits for every worker, and reports shutdown failures. Dropping the
//! `Runtime` value also requests shutdown and waits, but it cannot return an error.
//!
//! Shutdown rejects new tasks, cancels pending async tasks, and discards queued blocking
//! functions. Rejected and cancelled tasks report a [`JoinError`](crate::task::JoinError). If a
//! runtime failure started shutdown, the error also gives access to that failure. Blocking
//! functions that already started can finish, and they can delay shutdown. A function that never
//! returns can prevent shutdown from completing.
//!
//! Keep the `Runtime` value on a thread that is not an Arty worker. Stopping or dropping it in an
//! Arty task or on a blocking worker panics. Worker code must use [`RuntimeControl::shutdown`].

mod blocking;
mod bootstrap;
mod builder;
pub(crate) mod config;
mod control;
pub(crate) mod dispatch;
mod error;
mod handle;
pub mod hook;
pub(crate) mod monitoring;
pub mod policy;
mod shutdown;
mod shutdown_cause;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
pub(crate) mod testing;
mod thread_pool;
pub mod threads;
pub(crate) mod worker;
mod workers;

#[doc(inline)]
pub use builder::RuntimeBuilder;
#[doc(inline)]
pub use control::RuntimeControl;
#[doc(inline)]
pub use error::Error;
#[doc(inline)]
pub use handle::Runtime;
pub(crate) use handle::on_runtime_thread;
pub(crate) use shutdown::{Shutdown, ShutdownState};
#[doc(inline)]
pub use shutdown_cause::ShutdownCause;
#[doc(inline)]
pub use thread_pool::ThreadPool;
#[doc(inline)]
pub use workers::Workers;

/// Internal API for the runtime entry-point macros.
#[cfg(any(test, feature = "macros"))]
#[doc(hidden)]
pub mod __private {
    use std::error::Error as _;

    #[cfg(any(test, feature = "test-util"))]
    pub use crate::time::ClockControl;

    /// Preserves the return type of an entry point and reports a root-task failure.
    ///
    /// # Panics
    ///
    /// Resumes a captured root-task panic. For another runtime failure, starts an unwind with a
    /// diagnostic message.
    pub fn resume_error(error: super::Error) -> ! {
        match error.into_source().downcast::<crate::task::JoinError>() {
            Ok(error) if error.is_panic() => {
                std::panic::resume_unwind(error.into_panic().expect("the join error was checked as a panic"));
            }
            Ok(error) => {
                let message = error.source().map_or_else(
                    || "runtime is shutting down".to_owned(),
                    |source| format!("runtime is shutting down: {source}"),
                );
                std::panic::resume_unwind(Box::new(message));
            }
            Err(error) => std::panic::resume_unwind(Box::new(error.to_string())),
        }
    }

    #[cfg(test)]
    #[cfg_attr(coverage_nightly, coverage(off))]
    // Public macro calls cannot inject the private errors used by these panic-boundary checks.
    mod tests {
        use std::fmt;

        #[test]
        fn non_join_failure_preserves_its_diagnostic_payload() {
            let payload = std::panic::catch_unwind(|| {
                super::resume_error(crate::runtime::Error::new("runtime control failed"));
            })
            .unwrap_err();
            assert_eq!(*payload.downcast::<String>().unwrap(), "runtime control failed");
        }

        #[derive(Debug)]
        struct RuntimeFailure;

        impl fmt::Display for RuntimeFailure {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("driver execute cycle failed")
            }
        }

        impl std::error::Error for RuntimeFailure {}

        #[test]
        fn caused_shutdown_preserves_its_diagnostic_payload() {
            let join_error = crate::task::JoinError::shutdown(Some(arty_executor::ShutdownError::new(RuntimeFailure)));
            let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::resume_error(crate::runtime::Error::new(join_error));
            }))
            .unwrap_err();

            assert_eq!(
                *payload.downcast::<String>().unwrap(),
                "runtime is shutting down: driver execute cycle failed"
            );
        }
    }
}
