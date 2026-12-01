// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::{Analysis, Category, Config, Finding, FindingKind, FindingSource, Severity};
use crate::Model;

/// Finds retained I/O failures.
#[derive(Clone, Debug, Default)]
pub(super) struct IoAnalysis;

impl Analysis for IoAnalysis {
    fn analyze(&self, model: &Model, _config: &Config) -> Vec<Finding> {
        model
            .io()
            .resources()
            .iter()
            .filter(|resource| resource.summary().failures() != 0)
            .map(|resource| {
                let summary = resource.summary();
                let resource_id = resource.id().get();
                let failures = summary.failures();
                let evidence = format!(
                    "{} errors across {} reads and {} writes",
                    format_count(failures),
                    format_count(summary.reads()),
                    format_count(summary.writes())
                );
                Finding {
                    severity: Severity::High,
                    category: Category::Io,
                    kind: FindingKind::IoFailures,
                    title: "I/O failures".into(),
                    evidence: evidence.clone(),
                    location: format!("I/O resource #{resource_id}"),
                    explanation: "Failed I/O can trigger retries, partial work, and latency amplification.".into(),
                    agent_instruction: format!(
                        "Find the instrumentation for I/O resource #{resource_id}. Handle the {failures} retained errors explicitly. Retry \
                         only idempotent operations with bounded policy, preserve the original error, and add success, partial-completion, \
                         and failure tests."
                    ),
                    score: failures,
                    source: resource.last_failure_event_id().map(FindingSource::Event),
                }
            })
            .collect()
    }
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
