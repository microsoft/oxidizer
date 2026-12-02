// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Finds evidence-backed performance hotspots in a completed model.
//!
//! An [`Analysis`] reads an immutable [`Model`](crate::Model) and returns zero or
//! more [`Finding`] values. [`Analyzer`] combines analyses and applies the
//! shared ordering, deduplication, category caps, and report limit. It does not
//! query SQL or format terminal widgets.
//!
//! # Examples
//!
//! ```
//! use seismograph_model::Model;
//! use seismograph_model::hotspot::{Analyzer, Config};
//!
//! let model = Model::from_snapshot(Default::default())?;
//! let report = Analyzer::new(Config::default()).analyze(&model);
//! assert!(report.findings.is_empty());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod allocation;
mod analyzer;
mod cache;
mod config;
mod contention;
mod io;
mod report;
mod runtime;

pub use allocation::AllocationAnalysis;
pub use analyzer::{Analysis, Analyzer};
pub use cache::CacheAnalysis;
pub use config::{
    CACHE_LOOKUPS, CACHE_MISS_PERCENT, CONTENTION_EVENTS, Config, HIGH_ALLOCATED_BYTES, HIGH_ALLOCATION_COUNT, LARGE_ALLOCATION_BYTES,
    LONG_ASYNC_POLL_NANOS, LONG_BLOCKING_QUEUE_NANOS, MAX_CATEGORY_FINDINGS, MAX_FINDINGS, MAX_SLOW_POLL_TASK_FINDINGS,
    SLOW_TASK_POLL_NANOS, SLOW_TASK_POLL_PERCENT, VERY_LARGE_ALLOCATION_BYTES, VERY_LONG_ASYNC_POLL_NANOS, VERY_LONG_BLOCKING_QUEUE_NANOS,
    frequent_slow_polls, long_async_poll, long_blocking_execution, long_blocking_queue, long_scheduling_delay,
};
pub use contention::ContentionAnalysis;
pub use io::IoAnalysis;
pub use report::{Category, Finding, FindingKind, FindingSource, Report, Severity};
pub use runtime::{AsyncRuntimeAnalysis, BlockingRuntimeAnalysis};
