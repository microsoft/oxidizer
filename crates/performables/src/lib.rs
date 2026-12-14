// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]

//! Shared ownership and synchronization with thread-aware runtime and
//! `seismograph` integration.
//!
//! `performables` provides [`Arc`](arc::Arc), mutex and reader-writer locks,
//! barriers, condition variables, retained notifications, semaphores, one-time
//! initialization, channels, and a waker slot for custom futures.
//! Synchronization supports blocking callers and executor-independent async
//! waits.
//!
//! # Why use this instead of `std` or `tokio`?
//!
//! The crate offers:
//!
//! - **Uncontended performance.** Optimized for uncontended access, which is
//!   common in thread-per-core environments.
//! - **Allocation-free waiting.** Queue channel waits reuse their wait-list
//!   storage, blocking waits reuse one waker per thread, and a oneshot reply
//!   needs one allocation in total.
//! - **`seismograph` telemetry.** The optional `seismograph` feature records
//!   ownership, lock and semaphore contention, waits, and channel activity
//!   through Seismograph's recorder. Every primitive records its events. Normal
//!   operations supply the events without manual instrumentation at each call
//!   site.
//! - **Thread-aware ownership.** `Arc` with [`PerThread`](arc::PerThread) or
//!   [`PerNuma`](arc::PerNuma) implements
//!   [`ThreadAware`](thread_aware_core::ThreadAware) when its pointee is
//!   `Send + Sync`. A thread-aware runtime can relocate the pointer to a value
//!   local to the destination thread or NUMA node, rather than sharing one
//!   process-wide value as `std::sync::Arc` does.
//!
//! See [`arc`] and [`sync`] for the available types and their full APIs.
//!
//! # Features
//!
//! - `futures-sink`: queue [`Sender`](sync::channel::Sender) implements
//!   `futures_sink::Sink`.
//! - `futures-stream`: queue [`Receiver`](sync::channel::Receiver) implements
//!   `futures_core::Stream`.
//! - `seismograph`: records telemetry through Seismograph.
//! - `serde`: implements `Serialize` and `Deserialize` for `Arc` and `Mutex`.

pub mod arc;
pub mod sync;

mod error;
mod telemetry;
#[cfg(test)]
mod telemetry_test_util;

pub use error::Error;
