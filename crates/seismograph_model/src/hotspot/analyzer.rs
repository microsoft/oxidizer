// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use super::{
    AllocationAnalysis, AsyncRuntimeAnalysis, BlockingRuntimeAnalysis, CacheAnalysis, Category, Config, ContentionAnalysis, Finding,
    FindingKind, IoAnalysis, Report,
};
use crate::{Model, View};

/// One hotspot analysis over an immutable model view.
pub trait Analysis: Send + Sync {
    /// Returns zero or more unranked findings.
    fn analyze(&self, model: &View, config: &Config) -> Vec<Finding>;
}

/// Runs hotspot analyses and applies the shared report policy.
pub struct Analyzer {
    analyses: Box<[Box<dyn Analysis>]>,
    config: Config,
}

impl Analyzer {
    /// Creates an analyzer with the default configuration.
    ///
    /// Use [`Self::default`] for the current built-in set. An empty collection
    /// intentionally produces only the capture warning.
    #[must_use]
    pub fn new(analyses: Vec<Box<dyn Analysis>>) -> Self {
        Self::with_config(analyses, Config::default())
    }

    /// Creates an analyzer with customer configuration.
    #[must_use]
    pub fn with_config(analyses: Vec<Box<dyn Analysis>>, config: Config) -> Self {
        Self {
            analyses: analyses.into_boxed_slice(),
            config,
        }
    }

    /// Creates the current built-in analysis set with customer configuration.
    #[must_use]
    pub fn standard(config: Config) -> Self {
        Self::with_config(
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

    /// Returns the active thresholds and limits.
    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.config
    }

    /// Analyzes a complete model through its cheap full view.
    #[must_use]
    pub fn analyze(&self, model: &Model) -> Report {
        self.analyze_view(&model.view())
    }

    /// Analyzes one immutable view.
    #[must_use]
    pub fn analyze_view(&self, model: &View) -> Report {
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

        Report {
            findings,
            capture_warning: capture_warning(model.summary().reported, model.summary().lost),
        }
    }
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::standard(Config::default())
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

fn capture_warning(total_events: u64, lost_events: u64) -> Option<String> {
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
