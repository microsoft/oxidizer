// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{EventId, StackId};

/// Finding severity in stable ranking order.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Severity {
    /// Actionable evidence with a moderate observed effect.
    Medium,
    /// Actionable evidence with a large observed effect or an error.
    High,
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

/// The detector contract that produced a finding.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum FindingKind {
    /// Large allocation or allocation churn.
    Allocation,
    /// Synchronization contention.
    Contention,
    /// Tasks at one spawn site with frequent slow polls.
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

impl FindingKind {
    /// Returns the category used for display and report limits.
    #[must_use]
    pub const fn category(&self) -> Category {
        match self {
            Self::Allocation => Category::Allocation,
            Self::Contention => Category::Contention,
            Self::SlowTaskPoll | Self::LongAsyncPoll | Self::LongSchedulingDelay => Category::AsyncRuntime,
            Self::BlockingQueue => Category::BlockingRuntime,
            Self::CacheErrors | Self::CacheMisses => Category::Cache,
            Self::IoFailures => Category::Io,
        }
    }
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
    /// A concrete investigation or change to test against this evidence.
    pub next_step: String,
    /// Rank within the same severity and kind. Scores from different detectors use different units.
    pub score: u64,
    /// Typed source evidence, when available.
    pub source: Option<FindingSource>,
}

/// A bounded hotspot report.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Report {
    /// Ranked and bounded findings.
    pub findings: Vec<Finding>,
    /// Distinct findings that met the thresholds but exceeded a configured limit.
    pub omitted: usize,
    /// Capture-loss warning derived from the model summary.
    pub capture_warning: Option<String>,
}
