// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use super::{
    AllocationAnalysis, AsyncRuntimeAnalysis, BlockingRuntimeAnalysis, CacheAnalysis, Category, Config, ContentionAnalysis, Finding,
    FindingKind, IoAnalysis, Report,
};
use crate::Model;

/// One hotspot analysis over an immutable model.
pub trait Analysis: Send + Sync {
    /// Returns zero or more unranked findings.
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding>;
}

/// Runs hotspot analyses and applies the shared report policy.
pub struct Analyzer {
    analyses: Box<[Box<dyn Analysis>]>,
    config: Config,
}

impl Analyzer {
    /// Creates the built-in analyzer set with the given configuration.
    ///
    /// Use [`Self::custom`] to run a different set of analyses.
    #[must_use]
    pub fn new(config: Config) -> Self {
        Self::custom(
            vec![
                Box::new(ContentionAnalysis),
                Box::new(AllocationAnalysis),
                Box::new(AsyncRuntimeAnalysis),
                Box::new(BlockingRuntimeAnalysis),
                Box::new(IoAnalysis),
                Box::new(CacheAnalysis),
            ],
            config,
        )
    }

    /// Creates an analyzer from an ordered set of analyses.
    ///
    /// An empty set produces only the capture warning.
    ///
    /// # Examples
    ///
    /// ```
    /// use seismograph_model::Model;
    /// use seismograph_model::hotspot::{Analysis, Analyzer, Config, Finding};
    ///
    /// struct NoFindings;
    ///
    /// impl Analysis for NoFindings {
    ///     fn analyze(&self, _model: &Model, _config: &Config) -> Vec<Finding> {
    ///         Vec::new()
    ///     }
    /// }
    ///
    /// let model = Model::from_snapshot(Default::default())?;
    /// let analyzer = Analyzer::custom(vec![Box::new(NoFindings)], Config::default());
    /// assert!(analyzer.analyze(&model).findings.is_empty());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn custom(analyses: Vec<Box<dyn Analysis>>, config: Config) -> Self {
        Self {
            analyses: analyses.into_boxed_slice(),
            config,
        }
    }

    /// Returns the active thresholds and limits.
    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.config
    }

    /// Analyzes one complete or filtered model.
    #[must_use]
    pub fn analyze(&self, model: &Model) -> Report {
        let mut ordinal = 0_usize;
        let mut findings = self
            .analyses
            .iter()
            .flat_map(|analysis| analysis.analyze(model, &self.config))
            .map(|finding| {
                let ranked = RankedFinding { ordinal, finding };
                ordinal = ordinal.saturating_add(1);
                ranked
            })
            .collect::<Vec<_>>();
        findings.sort_unstable_by(compare_findings);
        findings.dedup_by(|left, right| same_visible_finding(&left.finding, &right.finding));

        let mut category_counts = BTreeMap::<Category, usize>::new();
        let mut slow_poll_tasks = 0_usize;
        let findings = findings
            .into_iter()
            .filter_map(|ranked| {
                if ranked.finding.kind == FindingKind::SlowTaskPoll {
                    if slow_poll_tasks >= self.config.max_slow_poll_task_findings {
                        return None;
                    }
                    slow_poll_tasks += 1;
                }
                let category_count = category_counts.entry(ranked.finding.category.clone()).or_default();
                if *category_count >= self.config.max_category_findings {
                    return None;
                }
                *category_count += 1;
                Some(ranked.finding)
            })
            .take(self.config.max_findings)
            .collect();

        let events = model.capture().events().summary();
        Report {
            findings,
            capture_warning: capture_warning(events.reported, events.lost),
        }
    }
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new(Config::default())
    }
}

impl fmt::Debug for Analyzer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Analyzer")
            .field("analyses", &self.analyses.len())
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

struct RankedFinding {
    ordinal: usize,
    finding: Finding,
}

fn compare_findings(left: &RankedFinding, right: &RankedFinding) -> Ordering {
    right
        .finding
        .severity
        .cmp(&left.finding.severity)
        .then_with(|| right.finding.score.cmp(&left.finding.score))
        .then_with(|| left.finding.category.cmp(&right.finding.category))
        .then_with(|| left.finding.location.cmp(&right.finding.location))
        .then_with(|| left.ordinal.cmp(&right.ordinal))
}

fn same_visible_finding(left: &Finding, right: &Finding) -> bool {
    left.category == right.category && left.title == right.title && left.location == right.location
}

fn capture_warning(total_events: Option<u64>, lost_events: Option<u64>) -> Option<String> {
    let (Some(total_events), Some(lost_events)) = (total_events, lost_events) else {
        return None;
    };
    if total_events == 0 || u128::from(lost_events) * 100 < u128::from(total_events) * 5 {
        return None;
    }
    let tenths = u128::from(lost_events).saturating_mul(1_000) / u128::from(total_events);
    Some(format!(
        "{}.{:01}% of accepted telemetry was overwritten. Findings are retained lower-bound evidence.",
        tenths / 10,
        tenths % 10
    ))
}
