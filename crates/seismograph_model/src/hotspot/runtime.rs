// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::fmt::friendly::{FractionalUnit, SpanPrinter};
use jiff::{SignedDuration, SignedDurationRound, Unit};

use super::{Analysis, Config, Finding, FindingKind, FindingSource, Severity, format_count};
use crate::runtime::{Task, TaskKind};
use crate::{Model, StackId};

#[derive(Debug)]
pub(super) struct RuntimeAnalysis;

impl Analysis for RuntimeAnalysis {
    fn analyze(&self, model: &Model, config: &Config) -> Vec<Finding> {
        let mut sites = BTreeMap::<Site<'_>, AsyncSite>::new();
        let mut blocking_sites = BTreeMap::<Site<'_>, BlockingSite>::new();
        // A task can run on multiple workers. The runtime owns one copy of each task's samples.
        for task in model.runtime().runtimes().iter().flat_map(crate::runtime::Runtime::tasks) {
            match task.kind() {
                // #[gamma::skip(match_guard.always_true, tag = "equivalent", reason = "A task with neither an initial queue wait nor a completed poll only creates an empty site entry; it records no sample and produces no finding.")]
                TaskKind::Asynchronous if task.initial_queue_wait().is_some() || !task.polls().is_empty() => {
                    let site = sites.entry(Site::of(task)).or_default();
                    if let Some(wait) = task.initial_queue_wait() {
                        site.initial_waits.observe(wait.duration, task);
                    }
                    if !task.polls().is_empty() {
                        site.observe(task, config);
                    }
                }
                TaskKind::Blocking => {
                    if let Some(execution) = task.execution() {
                        let site = blocking_sites.entry(Site::of(task)).or_default();
                        site.queue.observe(execution.queue_delay(), task);
                        site.max_execution = site.max_execution.max(execution.duration());
                    }
                }
                _ => {}
            }
        }
        let mut findings = Vec::new();
        for (site, stats) in sites {
            stats.findings(&site, config, &mut findings);
        }
        findings.extend(blocking_sites.into_iter().filter_map(|(site, stats)| stats.finding(&site, config)));
        findings
    }
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum Site<'a> {
    Location(&'a str, u32, u32),
    Task(u64, u64),
}

impl<'a> Site<'a> {
    fn of(task: &'a Task) -> Self {
        match task.location() {
            Some(site) => Self::Location(site.file(), site.line(), site.column()),
            None => Self::Task(task.key().runtime_id().get(), task.key().task_id().get()),
        }
    }
}

impl std::fmt::Display for Site<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Location(file, line, column) => write!(f, "{file}:{line}:{column}"),
            Self::Task(runtime, task) => write!(f, "runtime #{runtime} task #{task}"),
        }
    }
}

#[derive(Default)]
struct Samples {
    count: u64,
    total_ns: u128,
    maximum: Duration,
    stack: Option<StackId>,
}

impl Samples {
    fn observe(&mut self, value: Duration, task: &Task) {
        // #[gamma::skip(literal.int_increment, logical.or_remove_left, tag = "equivalent", reason = "For the first sample, a positive value exceeds the zero default and a zero value satisfies the equal-value missing-stack arm, so count == 0 is redundant.")]
        if self.count == 0 || value > self.maximum || (value == self.maximum && self.stack.is_none()) {
            self.maximum = value;
            self.stack = task.spawn_stack();
        }
        self.count += 1;
        self.total_ns += value.as_nanos();
    }

    fn mean(&self) -> String {
        format_duration(
            i128::try_from(self.total_ns / u128::from(self.count)).expect("an average cannot exceed its u64-nanosecond samples"),
        )
    }

    fn source(&self) -> Option<FindingSource> {
        self.stack.clone().map(FindingSource::Stack)
    }

    fn evidence(&self, metric: &str) -> String {
        format!(
            "Recorded {metric}: {}; mean {}; longest {}.",
            format_count(self.count),
            self.mean(),
            display(self.maximum)
        )
    }
}

#[derive(Default)]
struct AsyncSite {
    tasks: u64,
    affected_tasks: u64,
    affected_polls: u64,
    slow_polls: u64,
    slow: Samples,
    polls: Samples,
    initial_waits: Samples,
    delays: Samples,
}

impl AsyncSite {
    fn observe(&mut self, task: &Task, config: &Config) {
        self.tasks += 1;
        let mut slow = 0;
        let mut maximum = Duration::ZERO;
        for poll in task.polls() {
            let duration = poll.duration();
            self.polls.observe(duration, task);
            maximum = maximum.max(duration);
            slow += u64::from(signed(duration) > config.slow_task_poll);
            if let Some(delay) = poll.scheduling_delay() {
                self.delays.observe(delay, task);
            }
        }
        let tracked = u64::try_from(task.polls().len()).expect("complete polls cannot outnumber retained events");
        if config.has_frequent_slow_polls(slow, tracked) {
            self.affected_tasks += 1;
            self.affected_polls += tracked;
            self.slow_polls += slow;
            self.slow.observe(maximum, task);
        }
    }

    fn findings(&self, site: &Site<'_>, config: &Config, out: &mut Vec<Finding>) {
        if self.affected_tasks != 0 {
            let high = self.slow_polls * 2 >= self.polls.count && signed(self.slow.maximum) >= config.long_async_poll;
            out.push(Finding {
                severity: if high { Severity::High } else { Severity::Medium },
                kind: FindingKind::SlowTaskPoll,
                title: "Slow task polls".into(),
                location: site.to_string(),
                evidence: format!(
                    "{} of {} tasks exceeded the {}% slow-poll threshold. In those tasks, {} of {} polls exceeded {:#}; longest {}.",
                    format_count(self.affected_tasks),
                    format_count(self.tasks),
                    config.slow_task_poll_percent,
                    format_count(self.slow_polls),
                    format_count(self.affected_polls),
                    config.slow_task_poll,
                    display(self.slow.maximum),
                ),
                explanation: "These tasks repeatedly held an async worker instead of returning control to other ready tasks.".into(),
                next_step: "Profile the task created at this site. Move synchronous I/O off the async worker or split long CPU loops into smaller batches. Compare slow-poll frequency under the same load.".into(),
                score: nanos(self.slow.maximum),
                source: self.slow.source(),
            });
        }
        let longest_delay =
            if (self.initial_waits.maximum, self.initial_waits.stack.is_some()) > (self.delays.maximum, self.delays.stack.is_some()) {
                &self.initial_waits
            } else {
                &self.delays
            };
        // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Analyzer::analyze later sorts findings by severity and kind, so reversing these two independent finding candidates cannot change the report.")]
        for (samples, count, scheduling) in [
            (&self.polls, self.polls.count, false),
            (longest_delay, self.initial_waits.count + self.delays.count, true),
        ] {
            if count == 0 || !config.is_long_async_poll(signed(samples.maximum), count) {
                continue;
            }
            let (kind, title, evidence, explanation, advice) = if scheduling {
                (
                    FindingKind::LongSchedulingDelay,
                    "Ready tasks waited for an async worker",
                    [(&self.initial_waits, "initial queue waits"), (&self.delays, "ready-to-poll delays")]
                        .into_iter()
                        .filter(|(timing, _)| timing.count != 0)
                        .map(|(timing, metric)| timing.evidence(metric))
                        .collect::<Vec<_>>()
                        .join(" "),
                    "This is time waiting to run, not time executing. Other tasks can hold workers in long polls, or the workload can exceed available worker capacity.",
                    "Check other tasks for long polls. If workers stay busy and CPU is available, test more async workers. If CPU is saturated, add CPU capacity or scale out. Compare scheduling delay at the same load.",
                )
            } else {
                (
                    FindingKind::LongAsyncPoll,
                    "Long async task polls",
                    samples.evidence("poll durations"),
                    "This task held a worker during a poll. Adding workers does not shorten that poll.",
                    "Profile the code run by this task, starting with synchronous I/O and long CPU loops. Compare the longest poll and request latency after moving or splitting that work.",
                )
            };
            out.push(Finding {
                severity: if signed(samples.maximum) >= config.very_long_async_poll {
                    Severity::High
                } else {
                    Severity::Medium
                },
                kind,
                title: title.into(),
                location: site.to_string(),
                evidence,
                explanation: explanation.into(),
                next_step: advice.into(),
                score: nanos(samples.maximum),
                source: samples.source(),
            });
        }
    }
}

#[derive(Default)]
struct BlockingSite {
    queue: Samples,
    max_execution: Duration,
}

impl BlockingSite {
    fn finding(&self, site: &Site<'_>, config: &Config) -> Option<Finding> {
        let queue = &self.queue;
        if !config.is_long_blocking_queue(signed(queue.maximum), queue.count) {
            return None;
        }
        let high = signed(queue.maximum) >= config.very_long_blocking_queue || self.max_execution >= Duration::from_secs(1);
        Some(Finding {
            severity: if high { Severity::High } else { Severity::Medium },
            kind: FindingKind::BlockingQueue,
            title: "Blocking pool queue delay".into(),
            location: site.to_string(),
            evidence: format!(
                "{} runs. Queue wait: {} mean, {} longest. Execution: {} longest.",
                format_count(queue.count),
                queue.mean(),
                display(queue.maximum),
                display(self.max_execution)
            ),
            explanation: "Blocking work waited for a worker before it started. If the wait persists at normal load, the blocking pool may be too small.".into(),
            next_step: if config.is_long_blocking_execution(signed(self.max_execution)) {
                "Test more blocking workers at the same load and compare queue wait and request latency. Time the long blocking calls separately: more workers can reduce waiting, not the time each call takes."
            } else {
                "Test more blocking workers at the same load. Keep the higher limit if queue wait and request latency fall without overloading the downstream service."
            }
            .into(),
            score: nanos(queue.maximum),
            source: queue.source(),
        })
    }
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).expect("runtime sample durations originate from u64 nanoseconds")
}

fn signed(duration: Duration) -> SignedDuration {
    SignedDuration::from_nanos_i128(i128::from(nanos(duration)))
}

fn display(duration: Duration) -> String {
    format_duration(i128::from(nanos(duration)))
}

fn format_duration(nanos: i128) -> String {
    let duration = SignedDuration::from_nanos_i128(nanos);
    let smallest = match nanos {
        ..1_000 => return format!("{duration:#}"),
        1_000..1_000_000 => Unit::Nanosecond,
        1_000_000..1_000_000_000 => Unit::Microsecond,
        _ => Unit::Millisecond,
    };
    let duration = duration
        .round(SignedDurationRound::new().smallest(smallest).increment(10))
        .expect("ten divides the next larger time unit for each supported rounding unit");
    let unit = match duration.as_nanos() {
        ..1_000_000 => FractionalUnit::Microsecond,
        1_000_000..1_000_000_000 => FractionalUnit::Millisecond,
        _ => FractionalUnit::Second,
    };
    let mut output = String::new();
    SpanPrinter::new()
        .fractional(Some(unit))
        .print_duration(&duration, jiff::fmt::StdFmtWrite(&mut output))
        .expect("formatting into a String cannot fail");
    output
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{display, format_duration, nanos, signed};

    #[test]
    fn runtime_duration_formatting_preserves_supported_boundaries() {
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(999), "999ns");
        assert_eq!(format_duration(1_000), "1µs");
        assert_eq!(format_duration(999_999), "1ms");
        assert_eq!(format_duration(1_000_000), "1ms");
        assert_eq!(format_duration(999_999_999), "1s");
        assert_eq!(format_duration(1_000_000_000), "1s");

        let duration = Duration::from_nanos(12_345);
        assert_eq!(nanos(duration), 12_345);
        assert_eq!(signed(duration).as_nanos(), 12_345);
        assert_eq!(display(duration), "12.35µs");
    }
}
