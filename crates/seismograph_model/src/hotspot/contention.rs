// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeMap, HashMap, HashSet};

use seismograph::recorder::event::{Address, EventPayload};
use seismograph::recorder::thread::ThreadId;
use seismograph::snapshot::Symbol;

use super::{Analysis, Category, Config, Finding, FindingKind, FindingSource, Severity};
use crate::operations::Operation;
use crate::{Model, StackId};

/// Finds actionable synchronization contention from retained events.
#[derive(Clone, Debug, Default)]
pub struct ContentionAnalysis;

impl Analysis for ContentionAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        let mut groups = BTreeMap::<Operation, ContentionGroup>::new();
        for event in model.capture().events().iter() {
            let Some(operation) = Operation::from_event_kind(event.kind()).filter(|operation| actionable_contention(*operation)) else {
                continue;
            };
            let group = groups.entry(operation).or_default();
            group.events = group.events.saturating_add(1);
            group.threads.insert(event.thread_id());
            if let Some(object) = object_id(event.payload()) {
                group.objects.insert(object);
            }
            let count = group.stacks.entry(event.stack_id()).or_default();
            *count = count.saturating_add(1);
        }

        let symbols = model
            .capture()
            .symbols()
            .iter()
            .map(|symbol| (symbol.address.get(), symbol))
            .collect::<HashMap<_, _>>();
        groups
            .into_iter()
            .filter_map(|(operation, group)| contention_finding(model, &symbols, operation, group, config))
            .collect()
    }
}

#[derive(Default)]
struct ContentionGroup {
    events: u64,
    objects: HashSet<u64>,
    threads: HashSet<ThreadId>,
    stacks: BTreeMap<Option<StackId>, u64>,
}

fn contention_finding(
    model: &Model,
    symbols: &HashMap<u64, &Symbol>,
    operation: Operation,
    group: ContentionGroup,
    config: &Config,
) -> Option<Finding> {
    if group.events < config.contention_events {
        return None;
    }
    let mut stacks = group.stacks.into_iter().collect::<Vec<_>>();
    stacks
        .sort_unstable_by(|(left_id, left_count), (right_id, right_count)| right_count.cmp(left_count).then_with(|| left_id.cmp(right_id)));
    let (stack_id, stack_events) = stacks.into_iter().next()?;
    let stack_id = stack_id?;
    let stack = model.capture().stack(&stack_id)?;
    let location = first_application_frame(stack, symbols);
    let objects = u64::try_from(group.objects.len()).unwrap_or(u64::MAX);
    let threads = u64::try_from(group.threads.len()).unwrap_or(u64::MAX);
    let severity = if group.events >= config.contention_events.saturating_mul(10) {
        Severity::High
    } else {
        Severity::Medium
    };
    let evidence = format!(
        "{} retained {} events across {} objects and {} threads; top stack {} events",
        format_count(group.events),
        operation_label(operation),
        format_count(objects),
        format_count(threads),
        format_count(stack_events)
    );
    Some(Finding {
        severity,
        category: Category::Contention,
        kind: FindingKind::Contention,
        title: format!("{} contention", family_label(operation)),
        evidence: evidence.clone(),
        location: location.clone(),
        explanation: "Frequent contention can serialize work and increase tail latency. Counts are retained events, not wait duration."
            .into(),
        agent_instruction: format!(
            "At {location}, reduce the observed {} ({evidence}). Shorten the critical section, move unrelated work outside the \
             synchronization boundary, or partition shared state. Preserve synchronization semantics. Add a deterministic concurrency \
             test and compare retained contention events with the same workload.",
            operation_label(operation)
        ),
        score: group.events,
        source: Some(FindingSource::Stack(stack_id)),
    })
}

const fn family_label(operation: Operation) -> &'static str {
    match operation {
        Operation::MutexContention => "Mutex",
        Operation::RwLockReadContention | Operation::RwLockWriteContention => "RwLock",
        Operation::OnceContention => "OnceLock / LazyLock",
        Operation::ChannelSendContention => "Channel",
        _ => "Synchronization",
    }
}

const fn operation_label(operation: Operation) -> &'static str {
    match operation {
        Operation::MutexContention | Operation::OnceContention => "Contention",
        Operation::RwLockReadContention => "Read contention",
        Operation::RwLockWriteContention => "Write contention",
        Operation::ChannelSendContention => "Send contention",
        _ => "Contention",
    }
}

const fn actionable_contention(operation: Operation) -> bool {
    matches!(
        operation,
        Operation::MutexContention
            | Operation::RwLockReadContention
            | Operation::RwLockWriteContention
            | Operation::OnceContention
            | Operation::ChannelSendContention
    )
}

fn object_id(payload: EventPayload) -> Option<u64> {
    match payload {
        EventPayload::Object(object) => Some(object.get()),
        EventPayload::Numeric(event) => Some(event.object_id.get()),
        EventPayload::Allocation(_) | EventPayload::Reallocation(_) | EventPayload::Runtime(_) | EventPayload::Io(_) | _ => None,
    }
}

fn first_application_frame(stack: &[Address], symbols: &HashMap<u64, &Symbol>) -> String {
    stack
        .iter()
        .find_map(|address| {
            let symbol = symbols.get(&address.get()).copied();
            (!is_internal_primitive_frame(symbol)).then(|| format_frame(address.get(), symbol))
        })
        .unwrap_or_else(|| "No application frames after filtering".into())
}

fn is_internal_primitive_frame(symbol: Option<&Symbol>) -> bool {
    let Some(symbol) = symbol else {
        return false;
    };
    if symbol.name.as_deref().is_some_and(|name| {
        let name = name.trim_start_matches('<');
        name.starts_with("performables::")
            || name.starts_with("seismograph::")
            || name.starts_with("std::")
            || name.starts_with("alloc::")
            || name.starts_with("core::")
            || name.starts_with("backtrace::")
    }) {
        return true;
    }
    symbol.filename.as_deref().is_some_and(|filename| {
        let filename = filename.replace('\\', "/").to_ascii_lowercase();
        filename.contains("/performables/")
            || filename.contains("/seismograph/")
            || filename.contains("/library/std/src/")
            || filename.contains("/library/alloc/src/")
            || filename.contains("/library/core/src/")
    })
}

fn format_frame(address: u64, symbol: Option<&Symbol>) -> String {
    let Some(symbol) = symbol else {
        return format!("0x{address:016x}");
    };
    let name = symbol.name.clone().unwrap_or_else(|| format!("0x{address:016x}"));
    let Some(filename) = &symbol.filename else {
        return name;
    };
    let filename = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match symbol.line {
        Some(line) => format!("{name} ({filename}:{line})"),
        None => format!("{name} ({filename})"),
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
