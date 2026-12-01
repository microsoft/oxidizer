// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{Analysis, Category, Config, Finding, FindingKind, FindingSource, Severity};
use crate::Model;

/// Finds cache errors and low hit rates.
#[derive(Clone, Debug, Default)]
pub(super) struct CacheAnalysis;

impl Analysis for CacheAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        let mut findings = Vec::new();
        for tier in model.cache().tiers() {
            let summary = tier.summary();
            let tier_id = tier.key().id().get();
            let location = format!("cache tier 0x{tier_id:x}");
            if summary.errors() != 0 {
                let errors = summary.errors();
                let evidence = format!(
                    "{} errors across {} lookup outcomes",
                    format_count(errors),
                    format_count(summary.lookups())
                );
                findings.push(Finding {
                    severity: Severity::High,
                    category: Category::Cache,
                    kind: FindingKind::CacheErrors,
                    title: "Cache operation errors".into(),
                    evidence: evidence.clone(),
                    location: location.clone(),
                    explanation: "Cache errors can turn an optimization into request failures or repeated fallback work.".into(),
                    agent_instruction: format!(
                        "Find the cache instrumentation for tier 0x{tier_id:x}. Fix the {errors} retained cache errors without hiding them \
                         or converting them to hits. Preserve fallback behavior. Add deterministic error and recovery tests, then compare \
                         the error count."
                    ),
                    score: errors,
                    source: last_event(tier, |outcome| outcome.is_error()).map(FindingSource::Event),
                });
            }
            let Some(miss_ratio) = summary.miss_ratio() else {
                continue;
            };
            if summary.lookups() < config.cache_lookups || !miss_ratio.is_at_least_percent(config.cache_miss_percent) {
                continue;
            }
            let evidence = format!(
                "{} hits, {} misses, {} errors ({}% misses)",
                format_count(summary.hits()),
                format_count(summary.misses()),
                format_count(summary.errors()),
                miss_ratio.percent()
            );
            findings.push(Finding {
                severity: Severity::Medium,
                category: Category::Cache,
                kind: FindingKind::CacheMisses,
                title: "Low cache hit rate".into(),
                evidence: evidence.clone(),
                location: location.clone(),
                explanation: "A low hit rate adds compute, allocation, or I/O work while retaining cache maintenance overhead.".into(),
                agent_instruction: format!(
                    "Find the cache instrumentation for tier 0x{tier_id:x}. Improve the observed hit rate by checking key normalization, \
                     capacity, lifetime, and invalidation behavior. Do not extend lifetime beyond correctness requirements. Add \
                     deterministic hit, miss, and eviction tests, then compare the same workload."
                ),
                score: summary.misses(),
                source: last_event(tier, |outcome| outcome.is_miss()).map(FindingSource::Event),
            });
        }
        findings
    }
}

fn last_event(tier: &crate::cache::Tier, predicate: impl Fn(&crate::cache::Outcome) -> bool) -> Option<crate::EventId> {
    tier.operations()
        .iter()
        .rev()
        .find(|operation| predicate(operation.outcome()))
        .map(crate::cache::Operation::event_id)
}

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
