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

/// A bounded hotspot report.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Report {
    /// Ranked and bounded findings.
    pub findings: Vec<Finding>,
    /// Capture-loss warning derived from the model summary.
    pub capture_warning: Option<String>,
}
