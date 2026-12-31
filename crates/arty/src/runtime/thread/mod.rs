// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pluggable thread pools and worker attachment.
//!
//! Implement [`Pool`] to supply custom threads and remote-task placement for a runtime.
//! [`ThreadPool`](crate::runtime::ThreadPool) is the default pool.
//!
//! A thread joins a runtime as an async worker through [`Registry`] and runs tasks through the
//! returned [`Worker`] until shutdown. Placed async tasks arrive as [`RemoteTask`] values, and
//! blocking functions arrive as [`BlockingTask`] values.

mod attach;
mod blocking_task;
mod error;
mod pool;
mod registry;
mod remote_request;
mod remote_task;
mod shared_pool;

#[doc(inline)]
pub use attach::Worker;
pub(crate) use attach::{WorkerServices, attach};
#[doc(inline)]
pub use blocking_task::BlockingTask;
pub(crate) use blocking_task::{BlockingJob, BlockingMonitor, as_blocking_task};
#[doc(inline)]
pub use error::Error;
#[doc(inline)]
pub use pool::Pool;
#[doc(inline)]
pub use registry::Registry;
#[doc(inline)]
pub use remote_request::RemoteRequest;
#[doc(inline)]
pub use remote_task::RemoteTask;
pub(crate) use shared_pool::{RuntimePool, SharedPool};
