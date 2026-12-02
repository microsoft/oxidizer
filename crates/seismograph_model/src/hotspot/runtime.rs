// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use jiff::SignedDuration;

use super::{Analysis, Category, Config, Finding, FindingKind, FindingSource, Severity};
use crate::Model;
use crate::runtime::{Task, TaskGroup, TaskKind, TaskLocation};

/// Finds long polls, frequent slow polls, and scheduling delays.
#[derive(Clone, Debug, Default)]
pub(super) struct AsyncRuntimeAnalysis;

/// Finds blocking-pool queue delays.
#[derive(Clone, Debug, Default)]
pub(super) struct BlockingRuntimeAnalysis;

impl Analysis for AsyncRuntimeAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        let mut findings = Vec::new();
        for runtime in model.runtime().runtimes() {
            for task in runtime.tasks() {
                if task.kind() == &TaskKind::Asynchronous
                    && let Some(finding) = slow_task_finding(task, config)
                {
                    findings.push(finding);
                }
            }
            for worker in runtime.async_workers() {
                for group in worker.task_groups() {
                    if group.kind() != &TaskKind::Asynchronous {
                        continue;
                    }
                    if let Some(finding) = long_poll_finding(group, config) {
                        findings.push(finding);
                    }
                    if let Some(finding) = scheduling_finding(group, config) {
                        findings.push(finding);
                    }
                }
            }
        }
        findings
    }
}

impl Analysis for BlockingRuntimeAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        model
            .runtime()
            .runtimes()
            .iter()
            .flat_map(|runtime| runtime.blocking_workers())
            .flat_map(|worker| worker.task_groups())
            .filter(|group| group.kind() == &TaskKind::Blocking)
            .filter_map(|group| blocking_finding(group, config))
            .collect()
    }
}

fn slow_task_finding(task: &Task, config: &Config) -> Option<Finding> {
    let tracked = u64::try_from(task.polls().len()).unwrap_or(u64::MAX);
    if tracked == 0 {
        return None;
    }
    let slow = task
        .polls()
        .iter()
        .filter(|poll| signed(nanos(poll.summary().duration)) > config.slow_task_poll)
        .count();
    let slow = u64::try_from(slow).unwrap_or(u64::MAX);
    if !config.has_frequent_slow_polls(slow, tracked) {
        return None;
    }
    let maximum = task
        .polls()
        .iter()
        .map(|poll| nanos(poll.summary().duration))
        .max()
        .unwrap_or_default();
    let tenths = u128::from(slow) * 1_000 / u128::from(tracked);
    let location = task_location(task);
    let evidence = format!(
        "{} of {} tracked polls ({}.{:01}%) exceeded {}; maximum {}",
        format_count(slow),
        format_count(tracked),
        tenths / 10,
        tenths % 10,
        format_duration(config.slow_task_poll.as_nanos()),
        format_duration(maximum)
    );
    let task_id = task.key().task_id().get();
    Some(Finding {
        severity: if slow.saturating_mul(2) >= tracked && signed(maximum) >= config.long_async_poll {
            Severity::High
        } else {
            Severity::Medium
        },
        category: Category::AsyncRuntime,
        kind: FindingKind::SlowTaskPoll,
        title: format!("Async task #{task_id} has frequent slow polls"),
        evidence: evidence.clone(),
        location: location.clone(),
        explanation: "Frequent long polls occupy an async worker and can delay unrelated ready tasks.".into(),
        agent_instruction: format!(
            "At {location}, reduce slow polls for async task #{task_id} ({evidence}). Move blocking or CPU-heavy work to the blocking pool, \
             or split bounded work into smaller state-machine steps. Preserve task behavior and cancellation. Add a focused runtime test or \
             benchmark and compare the percentage of polls above {}.",
            format_duration(config.slow_task_poll.as_nanos())
        ),
        score: u64::try_from(
            (u128::from(slow) * 1_000 / u128::from(tracked))
                .saturating_mul(1_000_000_000)
                .saturating_add(u128::from(maximum)),
        )
        .unwrap_or(u64::MAX),
        source: task.spawn_stack().map(FindingSource::Stack),
    })
}

fn long_poll_finding(group: &TaskGroup, config: &Config) -> Option<Finding> {
    let summary = &group.summary().poll_time;
    let maximum = nanos(summary.maximum?);
    if !config.is_long_async_poll(signed(maximum), summary.samples) {
        return None;
    }
    let location = group_location(group)?;
    let evidence = format!(
        "{} polls, {} average, {} maximum",
        format_count(summary.samples),
        format_duration(nanos(summary.mean.unwrap_or_default())),
        format_duration(maximum)
    );
    Some(Finding {
        severity: if signed(maximum) >= config.very_long_async_poll {
            Severity::High
        } else {
            Severity::Medium
        },
        category: Category::AsyncRuntime,
        kind: FindingKind::LongAsyncPoll,
        title: "Long async task polls".into(),
        evidence: evidence.clone(),
        location: location.clone(),
        explanation: "A long poll occupies an async worker and delays unrelated ready tasks on that worker.".into(),
        agent_instruction: format!(
            "At {location}, shorten async poll execution ({evidence}). Move blocking or CPU-heavy work to the blocking pool, or split bounded \
             work into smaller state-machine steps. Do not add unconditional yield loops that keep the same blocking work. Add a focused \
             runtime test or benchmark and compare maximum poll duration."
        ),
        score: maximum,
        source: group_source(group),
    })
}

fn scheduling_finding(group: &TaskGroup, config: &Config) -> Option<Finding> {
    let summary = &group.summary().scheduling_time;
    let maximum = nanos(summary.maximum?);
    if !config.is_long_async_poll(signed(maximum), summary.samples) {
        return None;
    }
    let location = group_location(group)?;
    let evidence = format!(
        "{} samples, {} average, {} maximum",
        format_count(summary.samples),
        format_duration(nanos(summary.mean.unwrap_or_default())),
        format_duration(maximum)
    );
    Some(Finding {
        severity: if signed(maximum) >= config.very_long_async_poll {
            Severity::High
        } else {
            Severity::Medium
        },
        category: Category::AsyncRuntime,
        kind: FindingKind::LongSchedulingDelay,
        title: "Long async scheduling delays".into(),
        evidence: evidence.clone(),
        location: location.clone(),
        explanation: "A ready task waited too long before an async worker started its next poll.".into(),
        agent_instruction: format!(
            "At {location}, reduce async scheduling delay ({evidence}). Look for long polls, blocking work, or worker saturation. Preserve task \
             behavior and cancellation. Add a focused runtime test and compare maximum scheduling delay."
        ),
        score: maximum,
        source: group_source(group),
    })
}

fn blocking_finding(group: &TaskGroup, config: &Config) -> Option<Finding> {
    let queue = &group.summary().queue_time;
    let maximum_queue = nanos(queue.maximum?);
    if !config.is_long_blocking_queue(signed(maximum_queue), group.summary().executions) {
        return None;
    }
    let location = group_location(group)?;
    let maximum_execution = group.summary().execution_time.maximum.map_or(0, nanos);
    let evidence = format!(
        "{} runs, {} average queue, {} maximum queue, {} maximum execution",
        format_count(group.summary().executions),
        format_duration(nanos(queue.mean.unwrap_or_default())),
        format_duration(maximum_queue),
        format_duration(maximum_execution)
    );
    let execution_advice = if config.is_long_blocking_execution(signed(maximum_execution)) {
        " Reduce callback duration or split large batches before increasing pool size."
    } else {
        " Reduce burst concurrency or batch submissions before increasing pool size."
    };
    Some(Finding {
        severity: if signed(maximum_queue) >= config.very_long_blocking_queue || maximum_execution >= 1_000_000_000 {
            Severity::High
        } else {
            Severity::Medium
        },
        category: Category::BlockingRuntime,
        kind: FindingKind::BlockingQueue,
        title: "Blocking pool queue delay".into(),
        evidence: evidence.clone(),
        location: location.clone(),
        explanation: "Blocking tasks waited before execution, which can delay every caller that depends on the shared pool.".into(),
        agent_instruction: format!(
            "At {location}, reduce blocking pool queue delay ({evidence}).{execution_advice} Preserve cancellation and error behavior. Add a \
             focused load test and compare average and maximum queue duration."
        ),
        score: maximum_queue,
        source: group_source(group),
    })
}

fn group_location(group: &TaskGroup) -> Option<String> {
    group.tasks().filter_map(Task::location).map(format_location).min()
}

fn group_source(group: &TaskGroup) -> Option<FindingSource> {
    group.tasks().filter_map(Task::spawn_stack).min().map(FindingSource::Stack)
}

fn task_location(task: &Task) -> String {
    task.location().map_or_else(
        || format!("runtime #{} task #{}", task.key().runtime_id().get(), task.key().task_id().get()),
        format_location,
    )
}

fn format_location(location: &TaskLocation) -> String {
    format!("{}:{}:{}", location.file(), location.line(), location.column())
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn signed(nanos: u64) -> SignedDuration {
    SignedDuration::from_nanos_i128(i128::from(nanos))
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

fn format_duration(nanos: impl Into<i128>) -> String {
    let nanos = nanos.into();
    if nanos < 1_000 {
        return format!("{nanos} ns");
    }
    if nanos < 1_000_000 {
        return decimal_duration(nanos, 1_000, "µs");
    }
    if nanos < 1_000_000_000 {
        return decimal_duration(nanos, 1_000_000, "ms");
    }
    decimal_duration(nanos, 1_000_000_000, "s")
}

fn decimal_duration(value: i128, unit: i128, suffix: &str) -> String {
    let hundredths = value.saturating_mul(100).saturating_add(unit / 2) / unit;
    let whole = hundredths / 100;
    let fraction = hundredths % 100;
    if fraction == 0 {
        format!("{whole} {suffix}")
    } else if fraction % 10 == 0 {
        format!("{whole}.{} {suffix}", fraction / 10)
    } else {
        format!("{whole}.{fraction:02} {suffix}")
    }
}
