// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Callbacks for runtime events.
//!
//! - [`TaskSpawn`] runs when Arty submits an async task.
//! - [`WorkerRun`] runs around the run loop of each async worker.
//! - [`TaskPanic`] runs when Arty contains a panic from an async task factory or
//!   task poll. It selects whether the runtime stops.
//!
//! Register a hook before startup with [`RuntimeBuilder::on`], or after startup
//! with [`RuntimeControl::on`]. A [`HookFn`] holds the callback and its data.
//! Arty clones the data for each worker and [relocates](crate::core::ThreadAware)
//! the clone before a callback runs there. [`TaskSpawn`] hooks also keep a
//! worker-neutral instance for submissions from outside the workers.
//!
//! A callback returns `Result<(), ThreadError>`. If it returns an error, the runtime
//! stops, and [`Runtime::stop`] returns that error. Arty does not catch a panic from
//! a hook callback. Each callback must complete without a panic.
//!
//! ```
//! # use arty::runtime::Runtime;
//! # use arty::runtime::hook::TaskPanic;
//! let runtime = Runtime::builder().on(TaskPanic::ignore()).build()?;
//! # runtime.stop()?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [`RuntimeBuilder::on`]: crate::runtime::RuntimeBuilder::on
//! [`RuntimeControl::on`]: crate::runtime::RuntimeControl::on
//! [`Runtime::stop`]: crate::runtime::Runtime::stop

mod hook_fn;
mod local_hook;
mod registry;
mod retained_hooks;
mod task_panic;
mod task_spawn;
mod worker_run;

pub(crate) use hook_fn::ErasedHookFn;
pub use hook_fn::HookFn;
pub(crate) use local_hook::{LocalHook, LocalHookGuard, LocalHookStorage};
pub(crate) use registry::{HookRegistration, RegisterHook, registration};
pub(crate) use retained_hooks::RetainedHooks;
pub use task_panic::TaskPanic;
pub(crate) use task_spawn::TaskObservers;
pub use task_spawn::{TaskObserver, TaskSpawn};
pub use worker_run::WorkerRun;

/// Marks an event that can be registered as a runtime hook.
///
/// This trait is sealed, so only Arty can implement it.
#[expect(private_bounds, reason = "Hook uses the sealed trait pattern")]
pub trait Hook: private::Sealed + 'static {
    /// The value that a callback of this hook receives.
    ///
    /// It is the hook type. For [`WorkerRun`], it borrows the running worker.
    type Event<'a>;
}

mod private {
    pub(crate) trait Sealed: Sized {}
}
