// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::Write;

use super::{Analysis, Config, Finding, FindingKind, FindingSource, Severity, format_count};
use crate::{Label, Model};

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
                let mut evidence = format!(
                    "Failed finishes: {}; canceled finishes: {}. Read starts: {}; write starts: {}.",
                    format_count(failures),
                    format_count(summary.errors() - failures),
                    format_count(summary.reads()),
                    format_count(summary.writes())
                );
                let last = resource.last_failure_event_id();
                let failure = resource
                    .operations()
                    .iter()
                    .rev()
                    .find(|operation| operation.last_failure_event_id().as_ref() == last.as_ref())
                    .expect("a resource with failures retains its last failed operation");
                let operation = if failure.kind() == &crate::io::OperationKind::Read {
                    "read"
                } else {
                    "write"
                };
                write!(
                    evidence,
                    " Last failure: {operation} operation #{} on thread #{}.",
                    failure.id().get(),
                    failure.thread_id().get()
                )
                .expect("formatting into a String cannot fail");
                Finding {
                    severity: Severity::High,
                    kind: FindingKind::IoFailures,
                    title: "I/O failures".into(),
                    evidence,
                    location: format!("{} resource #{resource_id}", resource.kind().label().unwrap_or("I/O")),
                    explanation: "A failed read or write can leave a request incomplete. Canceled operations are counted separately.".into(),
                    next_step: "Look up the failed read or write in your application logs. Check the underlying file or connection error before retrying, especially if a write could have partially succeeded.".into(),
                    score: failures,
                    source: last.map(FindingSource::Event),
                }
            })
            .collect()
    }
}
