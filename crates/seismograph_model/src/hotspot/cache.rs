// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{Analysis, Config, Finding, FindingKind, FindingSource, Severity, format_count};
use crate::Model;
use crate::cache::{ExactRatio, Outcome};

/// Finds cache errors and low hit rates.
#[derive(Clone, Debug, Default)]
pub(super) struct CacheAnalysis;

impl Analysis for CacheAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        let mut findings = Vec::new();
        for tier in model.cache().tiers() {
            let summary = tier.summary();
            let tier_id = tier.key().id().get();
            let location = format!("{} cache tier 0x{tier_id:x}", tier.key().role().label());
            if summary.errors() != 0 {
                let errors = summary.errors();
                let error_kinds = tier
                    .outcomes()
                    .iter()
                    .filter(|row| row.outcome().is_error())
                    .map(|row| format!("{}: {}", row.outcome().label(), format_count(row.events())))
                    .collect::<Vec<_>>();
                let evidence = format!("Error events: {}. {}.", format_count(errors), error_kinds.join("; "));
                findings.push(Finding {
                    severity: Severity::High,
                    kind: FindingKind::CacheErrors,
                    title: "Cache operation errors".into(),
                    evidence,
                    location: location.clone(),
                    explanation: "A cache error can fail a request or send extra work to a backing service. It is not a cache miss.".into(),
                    next_step: "Check your application logs for the listed cache operation. Confirm whether affected requests failed or used a fallback, then verify the error count after fixing the cause.".into(),
                    score: errors,
                    source: last_event(tier, Outcome::is_error).map(FindingSource::Event),
                });
            }
            let misses = tier
                .outcomes()
                .iter()
                .filter(|row| lookup_miss(row.outcome()))
                .map(crate::cache::OutcomeSummary::events)
                .sum::<u64>();
            let decided = summary.hits() + misses;
            let Some(miss_ratio) = ExactRatio::new(misses, decided) else {
                continue;
            };
            if decided < config.cache_lookups || !miss_ratio.is_at_least_percent(config.cache_miss_percent) {
                continue;
            }
            let evidence = format!(
                "Hits: {}; misses: {} ({}% of {} hit/miss outcomes).",
                format_count(summary.hits()),
                format_count(misses),
                miss_ratio.percent(),
                format_count(decided)
            );
            findings.push(Finding {
                severity: Severity::Medium,
                kind: FindingKind::CacheMisses,
                title: "Low cache hit rate".into(),
                evidence,
                location,
                explanation: "A miss matters when fetching or rebuilding the value costs more than the lookup.".into(),
                next_step: "Check whether requests reuse the same keys. If useful entries expire or are evicted before reuse, test a longer lifetime or a larger cache. Compare request latency and backing-service load.".into(),
                score: misses,
                source: last_event(tier, lookup_miss).map(FindingSource::Event),
            });
        }
        findings
    }
}

fn lookup_miss(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Miss | Outcome::Expired | Outcome::RefreshMiss)
}

fn last_event(tier: &crate::cache::Tier, predicate: impl Fn(&crate::cache::Outcome) -> bool) -> Option<crate::EventId> {
    tier.operations()
        .iter()
        .rev()
        .find(|operation| predicate(operation.outcome()))
        .map(crate::cache::Operation::event_id)
}
