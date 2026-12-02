// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Finds evidence-backed performance hotspots in a completed model.
//!
//! An [`Analysis`] reads an immutable [`Model`](crate::Model) and returns zero or
//! more [`Finding`] values. [`Analyzer`] combines analyses and applies the
//! shared ordering, deduplication, category caps, and report limit. It does not
//! query SQL or format terminal widgets.
//! Findings contain observed evidence and a [`Finding::next_step`] to investigate it.
//! Scores rank findings of the same kind and severity. The report takes one finding
//! per kind in turn, with high severity first. [`Report::omitted`] counts findings
//! that passed the thresholds but exceeded the report limits.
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
mod frames;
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
use runtime::RuntimeAnalysis;

fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.bytes().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            output.push(',');
        }
        output.push(char::from(digit));
    }
    output
}
