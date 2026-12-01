// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::Write;

use crate::{EventId, StackId};

/// Finding severity in stable ranking order.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Severity {
    /// Actionable evidence with a moderate observed effect.
    Medium,
    /// Actionable evidence with a large observed effect or an error.
    High,
}

impl Severity {
    /// Returns the user-visible label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }
}

/// Finding category in stable analysis order.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Category {
    /// Allocation size or churn.
    Allocation,
    /// Synchronization contention.
    Contention,
    /// Asynchronous runtime work.
    AsyncRuntime,
    /// Blocking runtime work.
    BlockingRuntime,
    /// Cache outcomes.
    Cache,
    /// Input and output operations.
    Io,
}

impl Category {
    /// Returns the user-visible label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Allocation => "Allocation",
            Self::Contention => "Contention",
            Self::AsyncRuntime => "Async runtime",
            Self::BlockingRuntime => "Blocking runtime",
            Self::Cache => "Cache",
            Self::Io => "I/O",
        }
    }
}

/// The detector contract that produced a finding.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum FindingKind {
    /// Large allocation or allocation churn.
    Allocation,
    /// Synchronization contention.
    Contention,
    /// One task with frequent slow polls.
    SlowTaskPoll,
    /// A group with long asynchronous polls.
    LongAsyncPoll,
    /// A group with long scheduling delays.
    LongSchedulingDelay,
    /// A blocking group with long queue delays.
    BlockingQueue,
    /// Cache operation errors.
    CacheErrors,
    /// Low cache hit rate.
    CacheMisses,
    /// Input or output failures.
    IoFailures,
}

/// Typed source evidence for a finding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FindingSource {
    /// One retained event.
    Event(EventId),
    /// One retained call stack.
    Stack(StackId),
}

/// One evidence-backed hotspot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Finding {
    /// Finding severity.
    pub severity: Severity,
    /// Finding category.
    pub category: Category,
    /// Detector contract that produced the finding.
    pub kind: FindingKind,
    /// Short user-visible title.
    pub title: String,
    /// Observed retained evidence.
    pub evidence: String,
    /// Best available source location or typed identity.
    pub location: String,
    /// Why the evidence can affect the application.
    pub explanation: String,
    /// Copy-ready instruction for a coding agent.
    pub agent_instruction: String,
    /// Detector-specific rank within one severity.
    pub score: u64,
    /// Typed source evidence, when available.
    pub source: Option<FindingSource>,
}

/// A supported report export format.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ReportFormat {
    /// GitHub-flavored Markdown.
    Markdown,
}

/// A bounded hotspot report.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Report {
    /// Ranked and bounded findings.
    pub findings: Vec<Finding>,
    /// Capture-loss warning derived from the model summary.
    pub capture_warning: Option<String>,
}

impl Report {
    /// Exports this report in the selected format.
    #[must_use]
    pub fn export(&self, format: ReportFormat) -> String {
        match format {
            ReportFormat::Markdown => self.markdown(),
        }
    }

    fn markdown(&self) -> String {
        let mut output = String::from("# Hotspot report\n\n");
        if let Some(warning) = &self.capture_warning {
            writeln!(output, "> [!WARNING]\n> {warning}\n").expect("writing to a String cannot fail");
        }
        if self.findings.is_empty() {
            output.push_str("No actionable hotspots met the evidence thresholds.\n");
            return output;
        }
        for finding in &self.findings {
            writeln!(
                output,
                "## {} · {} · {}\n\n- Location: {}\n- Evidence: {}\n\n{}\n\n### Agent instruction\n\n{}\n",
                finding.severity.label(),
                finding.category.label(),
                finding.title,
                finding.location,
                finding.evidence,
                finding.explanation,
                finding.agent_instruction
            )
            .expect("writing to a String cannot fail");
        }
        output
    }
}
