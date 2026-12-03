// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::Write;

use seismograph::recorder::event::{EventKind, EventPayload};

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
            .filter_map(|resource| {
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
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "A nonzero failure count is incremented only when ResourceBuilder stores a last failure event identity.")]
                let last = resource.last_failure_event_id()?;
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "The last failure identity comes from this resource's retained event indices, so the resource event collection must contain it.")]
                let event = resource.events().get(&last)?;
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "ResourceBuilder records failures only from retained I/O events, whose payload is necessarily EventPayload::Io.")]
                let payload = io_payload(event.payload())?;
                let operation = if event.kind() == EventKind::IoReadFinished { "read" } else { "write" };
                write!(
                    evidence,
                    " Last failure: {operation} operation #{} on thread #{}.",
                    payload.operation_id.get(),
                    event.thread_id().get()
                )
                .expect("formatting into a String cannot fail");
                Some(Finding {
                    severity: Severity::High,
                    kind: FindingKind::IoFailures,
                    title: "I/O failures".into(),
                    evidence,
                    location: format!("{} resource #{resource_id}", resource.kind().label().unwrap_or("I/O")),
                    explanation: "A failed read or write can leave a request incomplete. Canceled operations are counted separately.".into(),
                    next_step: "Look up the failed read or write in your application logs. Check the underlying file or connection error before retrying, especially if a write could have partially succeeded.".into(),
                    score: failures,
                    source: Some(FindingSource::Event(last)),
                })
            })
            .collect()
    }
}

fn io_payload(payload: EventPayload) -> Option<seismograph::recorder::io::IoEvent> {
    match payload {
        EventPayload::Io(payload) => Some(payload),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::{EventPayload, ObjectId};

    use super::io_payload;

    #[test]
    fn non_io_payloads_cannot_supply_failure_details() {
        assert_eq!(io_payload(EventPayload::Object(ObjectId::new(1))), None);
    }
}
