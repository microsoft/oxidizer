// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt::Write;

use foldhash::HashSet;
use seismograph::recorder::event::EventPayload;
use seismograph::recorder::thread::ThreadId;

use super::frames::{Frames, StackKind};
use super::{Analysis, Config, Finding, FindingKind, FindingSource, Severity, format_count};
use crate::operations::Operation;
use crate::{CallSite, Label, Model};

#[derive(Debug)]
pub(super) struct ContentionAnalysis;

impl Analysis for ContentionAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        let mut groups = BTreeMap::<Operation, ContentionGroup>::new();
        for event in model.capture().events().iter() {
            let Some(operation) = Operation::from_event_kind(event.kind()).filter(|operation| {
                matches!(
                    operation,
                    Operation::MutexContention
                        | Operation::RwLockReadContention
                        | Operation::RwLockWriteContention
                        | Operation::OnceContention
                        | Operation::ChannelSendContention
                )
            }) else {
                continue;
            };
            let group = groups.entry(operation).or_default();
            group.events += 1;
            group.threads.insert(event.thread_id());
            match event.payload() {
                EventPayload::Object(id) => {
                    group.objects.insert(id.get());
                }
                EventPayload::Numeric(payload) => {
                    group.objects.insert(payload.object_id.get());
                }
                _ => {}
            }
            let call_site = event.call_site();
            if call_site.stack_id().is_none() {
                group.missing += 1;
            }
            let entry = group.sites.entry(call_site.clone()).or_insert_with(|| (call_site.clone(), 0));
            entry.0.merge_location(call_site.location());
            entry.1 += 1;
        }
        let frames = Frames::new(model.capture().symbols());
        groups
            .into_iter()
            .filter(|(_, group)| group.events >= config.contention_events)
            .map(|(operation, group)| group.finding(model, &frames, operation, config))
            .collect()
    }
}

#[derive(Default)]
struct ContentionGroup {
    events: u64,
    objects: HashSet<u64>,
    threads: HashSet<ThreadId>,
    sites: BTreeMap<CallSite, (CallSite, u64)>,
    missing: u64,
}

impl ContentionGroup {
    fn finding(self, model: &Model, frames: &Frames<'_>, operation: Operation, config: &Config) -> Finding {
        let mut sites = self.sites.into_values().collect::<Vec<_>>();
        sites.sort_by_key(|(_, count)| Reverse(*count));
        let symbol_site = sites.iter().find_map(|(site, count)| {
            let id = site.stack_id()?;
            // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Every StackId in the group was cloned from a retained event in this model, so capture.stack must resolve it.")]
            let location = frames.application(model.capture().stack(&id)?, StackKind::Contention)?;
            Some((location, id, *count))
        });
        let recorded_site = sites
            .iter()
            .find_map(|(site, count)| site.location().map(|location| (location.to_string(), site.stack_id(), *count)));
        let fallback_stack = sites.iter().find_map(|(site, _)| site.stack_id());
        let mut evidence = format!(
            "Contention events: {}; distinct recorded objects: {}; threads: {}; events without stacks: {}.",
            format_count(self.events),
            self.objects.len(),
            self.threads.len(),
            format_count(self.missing)
        );
        let operation_advice = match operation {
            Operation::ChannelSendContention => {
                "Measure how long sends wait here. If consumers cannot keep up, increase consumer throughput. Test a larger buffer only for short bursts."
            }
            Operation::OnceContention => {
                "Time the initialization that callers wait for. If it delays requests, test initializing the value before accepting traffic."
            }
            _ => {
                "Measure how long callers wait for this lock. Move unrelated work outside the locked section and compare wait time under the same load."
            }
        };
        let (location, source, next_step) = if let Some((location, id, count)) = symbol_site {
            write!(
                evidence,
                " Events on the busiest stack with an application symbol: {}.",
                format_count(count)
            )
            .expect("formatting into a String cannot fail");
            (location, Some(FindingSource::Stack(id)), operation_advice)
        } else if let Some((location, stack_id, count)) = recorded_site {
            if let Some(id) = stack_id {
                write!(
                    evidence,
                    " Events on the busiest stack with a recorded location: {} (representative location: {location}).",
                    format_count(count),
                )
                .expect("formatting into a String cannot fail");
                (location, Some(FindingSource::Stack(id)), operation_advice)
            } else {
                write!(evidence, " Events at the busiest recorded location: {}.", format_count(count))
                    .expect("formatting into a String cannot fail");
                (location, None, operation_advice)
            }
        } else {
            (
                "No application frame identified".into(),
                fallback_stack.map(FindingSource::Stack),
                "Capture contention stacks with your application's symbols. Use the resulting call site to measure wait time before changing your code.",
            )
        };
        Finding {
            severity: if self.events >= config.contention_events.saturating_mul(10) {
                Severity::High
            } else {
                Severity::Medium
            },
            kind: FindingKind::Contention,
            title: operation
                .event_kind()
                .label()
                .expect("each supported contention operation has a label")
                .into(),
            evidence,
            location,
            explanation: "Counts show how often contention was recorded, not how long callers waited.".into(),
            next_step: next_step.into(),
            score: self.events,
            source,
        }
    }
}
