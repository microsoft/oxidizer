// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// TODO(doc-coverage): remove once `missing_docs` is promoted to [workspace.lints.rust].
#![deny(missing_docs)]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Single-threaded async task executor for the Arty Runtime.
//!
//! `arty_executor` is an internal part of the [`arty`](https://docs.rs/arty) crate.
//! It registers, polls, wakes, cancels, and completes tasks. It also contains
//! task panics. Applications use `arty` instead of this crate.
//!
//! `arty` uses this crate to run async tasks. Application code uses the task and join
//! APIs from `arty`.
//!
//! # Design
//!
//! The executor runs on one thread. Run one executor on each thread that needs to execute
//! tasks. Only one executor can be alive on a thread. You can create a replacement after
//! you drop the previous executor. Use the same [`ExecutorContext`] for each replacement.
//! A runtime integration supplies a [`TaskCompletion`]
//! target when it registers a task.
//! Each registration also requires a [`TaskIdentity`]. During each poll,
//! [`TaskSet::current`] returns that identity through a handle to the executor.
//! Outside a poll, it returns `None`. Runtime integrations can use the current
//! identity to record the parent of a newly submitted task.
//!
//! A task ends when its future returns `Poll::Ready`, when it panics, or when
//! executor shutdown cancels it. The executor does not provide methods to
//! remove or cancel one task.
//!
//! During steady operation, the executor reuses task storage and does not allocate.
//!
//! A cloned task waker can outlive its task. After task completion or cancellation,
//! the waker does nothing and cannot delay executor shutdown.
//!
//! The executor contains task panics. Use
//! [`ExecutorBuilder::panic_policy`](crate::ExecutorBuilder::panic_policy) to select
//! whether a task panic starts executor shutdown.

mod builder;
mod cycle_outcome;
mod executor;
mod executor_context;
mod executor_shared;
mod metrics;
mod monitoring;
mod observer;
mod panic;
mod panic_policy;
mod shutdown;
mod task;
mod task_builder;
mod task_handle;
mod task_list;
mod task_set;
mod wake;

pub use builder::*;
pub use cycle_outcome::*;
pub use executor::*;
#[cfg(test)]
use executor_context::TestContext;
pub use executor_context::{ExecutorContext, ExecutorSlot};
pub(crate) use executor_shared::*;
pub use observer::TaskObserver;
pub use panic::*;
pub use panic_policy::*;
use seismograph_runtime::TaskIdentity;
pub use shutdown::*;
pub use task::TaskCompletion;
pub(crate) use task::*;
pub use task_builder::*;
pub(crate) use task_handle::*;
pub(crate) use task_list::*;
pub use task_set::*;
pub(crate) use wake::*;
