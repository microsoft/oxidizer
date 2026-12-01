// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Task preparation and execution wrappers.
//!
//! Submission code owns admission decisions. These helpers construct executable
//! payloads and their result channels without deciding whether work is accepted.

mod blocking;
mod cleanup;
mod deferred_task;
mod remote;
mod spawn_options;

pub(crate) use blocking::{BlockingJob, prepare_blocking};
pub(crate) use cleanup::discard_panicking_drop;
pub(crate) use deferred_task::DeferredTaskFactory;
pub(crate) use remote::{
    RemoteFutureFactory, prepare_remote, prepare_remote_fallback, prepare_remote_in, prepare_remote_relocating,
    prepare_remote_relocating_fallback, prepare_remote_relocating_in,
};
pub(crate) use spawn_options::SpawnOptions;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public spawning cannot isolate preparation from registration and executor polling.
mod tests;
