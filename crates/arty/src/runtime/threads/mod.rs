// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The threads that run async tasks and blocking functions.
//!
//! A [`Pool`] provides the threads of a runtime, and [`ThreadPool`](crate::runtime::ThreadPool) is
//! the default. Implement [`Pool`] to choose the threads, their processors, names, and stacks, and
//! the worker that runs each placed task.
//!
//! An async worker is a thread that runs async tasks. A thread becomes one when it calls
//! [`ThreadRegistry::attach_worker`], and it runs tasks in [`Worker::run`] until runtime shutdown.
//! The pool receives placed tasks as [`RemoteTask`]s and blocking functions as [`BlockingTask`]s.
//! A pool that cannot start its threads returns a [`ThreadError`].

mod attach;
mod blocking_task;
mod pool;
mod remote_task;
mod shared_pool;
mod thread_error;
mod thread_registry;
mod work_request;

#[doc(inline)]
pub use attach::Worker;
pub(crate) use attach::{BlockingSetup, WorkerServices, attach};
#[doc(inline)]
pub use blocking_task::BlockingTask;
pub(crate) use blocking_task::as_blocking_task;
#[doc(inline)]
pub use pool::Pool;
#[doc(inline)]
pub use remote_task::RemoteTask;
pub(crate) use shared_pool::{PoolContext, SharedPool};
#[doc(inline)]
pub use thread_error::ThreadError;
#[doc(inline)]
pub use thread_registry::ThreadRegistry;
#[doc(inline)]
pub use work_request::WorkRequest;
