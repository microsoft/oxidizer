// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![forbid(unsafe_code)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Runtime diagnostics and task lifecycle reporting for [`seismograph`].
//!
//! [`RuntimeBuilder`] creates a [`Runtime`]. Asynchronous tasks use the `Task*`
//! event kinds. Blocking tasks use the `BlockingTask*` event kinds. Each task
//! uses one handle for its complete lifecycle. Observation methods mutably borrow the
//! handle. [`asynchronous::Task::complete`] and [`blocking::Task::complete`]
//! consume it. Dropping a spawned or enqueued task records cancellation.
//!
//! The recorder thread that emits materialization, poll, or blocking execution
//! events identifies the logical worker. The producer does not assign a second
//! worker identity.
//!
//! # Contract
//!
//! Call a lifecycle method when its named action occurs. The method records
//! that observation on the current recorder thread. You do not register or
//! pass a worker identity.
//!
//! Lifecycle methods do not validate event order. They do not return errors.
//! They do not panic because an earlier event is missing, repeated, or out of
//! order. Each method records only its named observation. For example,
//! [`asynchronous::Task::complete`] does not record a poll finish.
//!
//! [`TaskIdentity`] lets the runtime assign an identity before it records the
//! task. Event recording retains only events emitted after recording starts.
//! Runtime lifecycle reconstruction belongs to the `seismograph_model` crate.
//! This partial late lifecycle is intentional.
//!
//! # Runtime integration
//!
//! Create one [`Runtime`] during runtime startup. Keep it until runtime shutdown
//! completes. Create it even when the application does not start a Seismograph
//! monitor connection.
//!
//! When an asynchronous task is spawned, call [`Runtime::async_task`]. Call
//! [`asynchronous::Task::enqueued`] when the task enters the executor queue.
//! Call [`asynchronous::Task::materialized`] when the executor materializes
//! the task future for registration. Call
//! [`asynchronous::Task::poll_started`] before each poll. Call
//! [`asynchronous::Task::poll_finished`] after a pending poll. Call
//! [`asynchronous::Task::complete`] after a terminal poll.
//!
//! Task creation returns `None` when runtime-task recording is off. If
//! recording starts for an existing executor task, create a handle before its
//! next recorded observation. The model accepts missing earlier events.
//!
//! For blocking work, call [`Runtime::blocking_task`] at submission. Call
//! [`blocking::Task::enqueued`] while the queue lock supplies the queue length.
//! Call [`blocking::Task::started`] when execution starts. Call
//! [`blocking::Task::complete`] after the function returns or panics.
//!
//! Keep the disabled path short. Do not add a task registry, provider callback,
//! mutex, clock read, or shared-reference clone to the disabled task path.
//!
//! # Example
//!
//! ```
//! use seismograph_runtime::{Runtime, TaskIdentity, TaskOutcome, TaskProperties};
//!
//! seismograph::recorder(
//!     seismograph::recorder::Configuration::new()
//!         .runtime_tasks(seismograph::recorder::Policy::enabled()),
//! );
//! let runtime = Runtime::builder("primary").build();
//! let identity = TaskIdentity::from_location(std::panic::Location::caller());
//! let mut task = runtime
//!     .async_task(identity)
//!     .expect("runtime task recording is enabled");
//! task.spawned(TaskProperties::default);
//! task.enqueued(0);
//! task.materialized();
//! task.poll_started();
//! task.poll_finished();
//! task.complete(TaskOutcome::Completed);
//! ```

pub mod asynchronous;
pub mod blocking;
pub mod snapshot;

mod runtime;
mod task_identity;
mod task_outcome;

pub use runtime::{Runtime, RuntimeBuilder, TaskProperties};
pub use task_identity::TaskIdentity;
pub use task_outcome::TaskOutcome;
