// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::{
    AllocationAnalysis, CacheAnalysis, Config, ContentionAnalysis, Finding, FindingKind, FindingSource, IoAnalysis, Report,
    RuntimeAnalysis, format_count,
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
        // #[gamma::skip(collection.reverse_vec, tag = "equivalent", reason = "Built-in detectors produce disjoint FindingKind values, and analyze sorts every candidate by severity, kind, score, and location before applying policy.")]
        Self::custom(
            vec![
                Box::new(ContentionAnalysis),
                Box::new(AllocationAnalysis),
                Box::new(RuntimeAnalysis),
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
    ///
    /// Findings with different event or stack identities remain distinct even
    /// when their location and evidence text match.
    #[must_use]
    pub fn analyze(&self, model: &Model) -> Report {
        let mut candidates = self
            .analyses
            .iter()
            .flat_map(|analysis| analysis.analyze(model, &self.config))
            .collect::<Vec<_>>();
        candidates.sort_by(|a, b| {
            b.severity
                .cmp(&a.severity)
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| a.location.cmp(&b.location))
        });
        let mut seen = BTreeSet::new();
        let mut kind_counts = BTreeMap::new();
        let mut ranked = Vec::new();
        for finding in &candidates {
            let source = match &finding.source {
                Some(FindingSource::Event(id)) => (Some(id), None),
                Some(FindingSource::Stack(id)) => (None, Some(id)),
                None => (None, None),
            };
            if seen.insert((&finding.kind, &finding.title, &finding.location, &finding.evidence, source)) {
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Adding the same constant to every detector-local rank preserves all relative ordering and limit decisions.")]
                let rank = kind_counts.entry((&finding.severity, &finding.kind)).or_insert(0_usize);
                ranked.push((Reverse(&finding.severity), *rank, finding));
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Using any fixed positive rank step preserves equality and ordering among detector-local ranks; only deleting the increment changes round-robin policy.")]
                *rank += 1;
            }
        }
        // Compare positions within detectors, not bytes with nanoseconds or error counts.
        ranked.sort_by_key(|&(severity, rank, finding)| (severity, rank, &finding.kind));
        let distinct = ranked.len();
        let mut category_counts = BTreeMap::new();
        let mut slow_sites = 0;
        let mut findings = Vec::new();
        for (_, _, finding) in ranked {
            // #[gamma::skip(loop.break_to_continue, tag = "equivalent", reason = "Once findings reaches max_findings, every later iteration reaches the same guard and cannot append another finding.")]
            if findings.len() == self.config.max_findings {
                break;
            }
            let count = category_counts.entry(finding.kind.category()).or_insert(0);
            let slow = finding.kind == FindingKind::SlowTaskPoll;
            if *count < self.config.max_category_findings && (!slow || slow_sites < self.config.max_slow_poll_task_findings) {
                findings.push(finding.clone());
                *count += 1;
                slow_sites += usize::from(slow);
            }
        }

        let events = model.capture().events().summary();
        Report {
            omitted: distinct - findings.len(),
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

fn capture_warning(total_events: Option<u64>, lost_events: Option<u64>) -> Option<String> {
    let (Some(total_events), Some(lost_events)) = (total_events, lost_events) else {
        return None;
    };
    if total_events == 0 || u128::from(lost_events) * 100 < u128::from(total_events) * 5 {
        return None;
    }

    let tenths = u128::from(lost_events).saturating_mul(1_000) / u128::from(total_events);
    Some(format!(
        "The recorder overwrote {} of {} accepted events ({}.{:01}%). Counts, timings, and percentages below describe only retained events.",
        format_count(lost_events),
        format_count(total_events),
        tenths / 10,
        tenths % 10
    ))
}

#[cfg(test)]
mod tests {
    use super::capture_warning;

    #[test]
    fn capture_warning_requires_both_source_counts() {
        assert_eq!(capture_warning(None, Some(1)), None);
        assert_eq!(capture_warning(Some(1), None), None);
        assert_eq!(capture_warning(Some(100), Some(4)), None);
        assert_eq!(capture_warning(Some(0), Some(1)), None);
        assert_eq!(
            capture_warning(Some(100), Some(5)),
            Some(
                "The recorder overwrote 5 of 100 accepted events (5.0%). Counts, timings, and percentages below describe only retained events."
                    .into()
            )
        );
        assert_eq!(
            capture_warning(Some(3), Some(1)),
            Some(
                "The recorder overwrote 1 of 3 accepted events (33.3%). Counts, timings, and percentages below describe only retained events."
                    .into()
            )
        );
        assert_eq!(capture_warning(Some(101), Some(5)), None);
        assert_eq!(
            capture_warning(Some(3), Some(2)),
            Some(
                "The recorder overwrote 2 of 3 accepted events (66.6%). Counts, timings, and percentages below describe only retained events."
                    .into()
            )
        );
    }
}
