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

use allocation::AllocationAnalysis;
pub use analyzer::{Analysis, Analyzer};
use cache::CacheAnalysis;
pub use config::Config;
use contention::ContentionAnalysis;
use io::IoAnalysis;
pub use report::{Category, Finding, FindingKind, FindingSource, Report, Severity};
use runtime::{AsyncRuntimeAnalysis, BlockingRuntimeAnalysis};
