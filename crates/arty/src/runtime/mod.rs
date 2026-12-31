// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Creating, configuring, and stopping a runtime.
//!
//! [`Runtime`] runs async tasks from synchronous code and manages worker shutdown. Each async task
//! stays on one worker thread until it finishes or cancels. A [`Pool`](thread::Pool) provides the
//! worker and blocking threads, with [`ThreadPool`] as the default.
//!
//! # Configuration
//!
//! Create a [`Runtime`] with [`new`](Runtime::new) for default settings, or use
//! [`builder`](Runtime::builder) to configure the name, thread pool, clock, [monitoring](policy),
//! and [hooks](hook) through [`RuntimeBuilder`] before startup.
//!
//! With `macros` enabled, [`arty::main`](crate::main) and [`arty::test`](crate::test) create and
//! stop a runtime automatically.
//!
//! # Shutdown
//!
//! [`Runtime`] owns the runtime lifecycle. Schedulers and [`Context`](crate::task::Context) values
//! do not keep a runtime alive. Use [`RuntimeControl`] to request
//! [`shutdown`](RuntimeControl::shutdown) without waiting, or call [`stop`](Runtime::stop) on the
//! runtime to wait for workers and inspect shutdown errors. Dropping a [`Runtime`] also shuts down
//! and waits, but discards errors.
//!
//! Shutdown rejects new tasks, cancels pending async tasks once workers observe it, and discards
//! queued blocking functions. An active worker cycle can still poll tasks already ready in that
//! cycle before observing an external shutdown request. Already running blocking functions run to
//! completion. Keep [`Runtime`] off Arty threads. Stopping or dropping it from an Arty worker or
//! blocking thread panics.
//!
//! # Monitoring
//!
//! When monitoring is enabled, the runtime exposes a local connection for the
//! [Seismograph CLI](https://crates.io/crates/seismograph_cli) under its configured
//! [`name`](RuntimeBuilder::name). The recorder and diagnostic sources are process-wide.
//!
//! - You can inspect live runs and snapshots with `seismograph monitor` and `view`.
//! - Agentic workflows can record with [`seismograph`](https://docs.rs/seismograph) and analyze
//!   with [`seismograph_model`](https://docs.rs/seismograph_model).
//!
//! <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/seismograph/docs/images/seismograph-monitor.png" alt="Seismograph live monitor connected to an Arty runtime, showing live event rates, connection info, and worker thread activity" />

mod blocking_pool;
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
pub mod thread;
mod thread_pool;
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
