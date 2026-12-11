// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Callbacks for runtime events.
//!
//! - [`TaskSpawn`] runs when Arty submits an async task.
//! - [`WorkerRun`]<sup>r</sup> wraps the run loop of each async worker.
//! - [`TaskPanic`] runs when Arty catches a panic from an async task.
//!
//! Register hooks before startup with [`RuntimeBuilder`] or while running with [`RuntimeControl`],
//! using each type's `on` method. A [`HookFn`] pairs a callback with relocatable data. If a
//! callback returns an [`Error`], the runtime stops and [`Runtime`] reports that error from
//! [`stop`](crate::runtime::Runtime::stop). Callbacks must not panic.
//!
//! ```
//! # use arty::runtime::Runtime;
//! # use arty::runtime::hook::TaskPanic;
//! let runtime = Runtime::builder().on(TaskPanic::ignore()).build()?;
//! # runtime.stop()?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ---
//!
//! <sup>r</sup> Retained event: hooks registered through [`RuntimeControl`] after workers start
//! still fire for those running workers.
//!
//! [`RuntimeBuilder`]: crate::runtime::RuntimeBuilder
//! [`RuntimeControl`]: crate::runtime::RuntimeControl
//! [`Runtime`]: crate::runtime::Runtime

mod error;
mod hook_fn;
mod local_hook;
mod registry;
mod retained_hooks;
mod task_panic;
mod task_spawn;
mod worker_run;

pub use error::Error;
pub(crate) use hook_fn::ErasedHookFn;
pub use hook_fn::HookFn;
pub(crate) use local_hook::{LocalHook, LocalHookGuard, LocalHookStorage};
pub(crate) use registry::{HookRegistration, RegisterHook, registration};
pub(crate) use retained_hooks::RetainedHooks;
pub use task_panic::TaskPanic;
pub(crate) use task_spawn::{PollObservers, TaskObservers};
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
