// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measurement window control plane.
//!
//! A load client warms up, calls `/control/start` to arm the counters, runs its measured phase,
//! then calls `/control/end` to close the window and collect what the server spent serving it.
//! This lets the client report server-side cost alongside its own numbers in one CSV row, without
//! anyone having to sample the server process externally.
//!
//! The endpoints and request counting are always present so runs remain comparable whether or not
//! the client asks to collect the server report.
//!
//! The control protocol is in-band. Baseline/report collection runs outside the CPU/time
//! snapshots, but the opening response and closing request traverse the measured transport. This
//! fixed pair is excluded from the request denominator and should be insignificant for normal
//! multi-request windows; exact transport-only exclusion would require an out-of-band protocol.

use performables::sync::mutex::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use many_cpus::SystemHardware;
use nm::Report;
use serde::Serialize;

use crate::process_stats::{self, ProcessStats};

/// Counts of the I/O operations the hyper adapters performed, read from their `nm` metrics.
///
/// Only the Oxidizer I/O transport runs those adapters, so a run on the Tokio transport reports
/// zeros.
/// These answer whether the transport is doing many small operations or few large ones, which is
/// what separates per-operation overhead from per-byte cost.
///
/// The kernel's own tallies in `/proc/self/io` are not transport-neutral: they account VFS read
/// and write paths, so a socket read issued as `recvmsg` is omitted while one issued as `read` is
/// counted. The resulting columns would represent different work across transports.
#[derive(Debug, Clone, Copy, Default)]
struct IoCounters {
    reads: u64,
    read_bytes: i64,
    writes: u64,
    write_bytes: i64,
}

impl IoCounters {
    /// Event recording the bytes each completed read delivered. Declared in
    /// The server's HTTP request path.
    const READ_COMPLETED: &'static str = "ox_io_hyper_poll_read_completed";
    /// Events from each write performed by the server's HTTP response path
    /// submission. Hyper may grow the buffer between polls, which starts a further write, so the
    /// "extended" variants are submissions too.
    const WRITE_STARTED: [&'static str; 4] = [
        "ox_net_tcp_hyper_poll_write_started",
        "ox_net_tcp_hyper_poll_write_extended",
        "ox_net_tcp_hyper_poll_vectored_write_started",
        "ox_net_tcp_hyper_poll_vectored_write_extended",
    ];

    fn capture() -> Self {
        let mut counters = Self::default();

        for event in Report::collect().events() {
            let name: &str = event.name();

            if name == Self::READ_COMPLETED {
                counters.reads = counters.reads.saturating_add(event.count());
                counters.read_bytes = counters.read_bytes.saturating_add(event.sum());
            } else if Self::WRITE_STARTED.contains(&name) {
                counters.writes = counters.writes.saturating_add(event.count());
                counters.write_bytes = counters.write_bytes.saturating_add(event.sum());
            }
        }

        counters
    }

    fn since(self, start: Self) -> Self {
        Self {
            reads: self.reads.saturating_sub(start.reads),
            read_bytes: self.read_bytes.saturating_sub(start.read_bytes),
            writes: self.writes.saturating_sub(start.writes),
            write_bytes: self.write_bytes.saturating_sub(start.write_bytes),
        }
    }
}

/// The state captured when a measurement window is armed.
#[derive(Debug, Clone)]
struct Window {
    started_at: Instant,
    requests: Vec<u64>,
    stats: ProcessStats,
    io: Option<IoCounters>,
}

/// A request tally isolated from other processor tallies.
///
/// The supported x86-64 load hosts use 64-byte cache lines, so this alignment prevents one
/// processor's count from invalidating another processor's line.
#[derive(Debug, Default)]
#[repr(align(64))]
struct ProcessorTally(AtomicU64);

/// Shared control-plane state: per-processor request tallies plus the currently armed window.
#[derive(Debug)]
pub(crate) struct ControlPlane {
    /// Stable identifier for the hosting configuration producing this report.
    server_configuration: &'static str,

    /// Completed handler responses since process start, indexed by completion processor ID.
    ///
    /// Splitting the tally exposes completion placement and avoids the contended cache line a
    /// single counter would put on the request path.
    requests: Box<[ProcessorTally]>,

    /// Processor budget configured for the serving layer.
    processors: usize,

    /// Whether the selected serving layer emits the transport events collected below.
    io_metrics_available: bool,

    /// The armed window, or `None` before the first `/control/start`.
    window: Mutex<Option<Window>>,
}

impl ControlPlane {
    pub(crate) fn new(
        server_configuration: &'static str,
        processors: usize,
        io_metrics_available: bool,
    ) -> Self {
        // Processor IDs are not necessarily contiguous, so this includes any gaps up to the
        // highest possible ID.
        let slots = SystemHardware::current().max_processor_count();

        Self {
            server_configuration,
            requests: (0..slots).map(|_| ProcessorTally::default()).collect(),
            processors,
            io_metrics_available,
            window: Mutex::<_>::new(None),
        }
    }

    /// Records one completed handler response against the processor that completed it.
    ///
    /// Relaxed ordering is correct because the tallies are a pure count: no other memory is
    /// published through them, and the window's start and end reads are separated from the
    /// counting by the client's own request/response round trips.
    pub(crate) fn count_request(&self) {
        let processor = SystemHardware::current().current_processor_id() as usize;
        let tally = self
            .requests
            .get(processor)
            .expect("current processor ID is within the hardware-reported range");
        tally.0.fetch_add(1, Ordering::Relaxed);
    }

    /// Reads every processor's tally.
    fn tallies(&self) -> Vec<u64> {
        self.requests
            .iter()
            .map(|tally| tally.0.load(Ordering::Relaxed))
            .collect()
    }

    /// Arms a new measurement window, discarding any window already in flight.
    ///
    /// Re-arming rather than rejecting keeps a crashed or killed client from wedging the server
    /// for every subsequent run in a sweep.
    fn start(&self) -> Window {
        let requests = self.tallies();
        let io = self.io_metrics_available.then(IoCounters::capture);
        let stats = process_stats::capture();

        let window = Window {
            started_at: Instant::now(),
            requests,
            stats,
            io,
        };

        *self
            .window
            .lock_result()
            .expect("control state is never poisoned") = Some(window.clone());

        window
    }

    /// Closes the armed window and reports what was spent inside it.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a request count large enough to lose f64 precision is unreachable in a load-test window"
    )]
    pub(crate) fn end(&self) -> Option<WindowReport> {
        let start = (*self
            .window
            .lock_result()
            .expect("control state is never poisoned"))
        .take()?;

        let stats = process_stats::capture();
        let duration = start.started_at.elapsed();

        // Per-processor deltas answer whether the server actually spread its work. A run that is
        // slower while using few processors is placement-bound, not cost-bound, and the two call
        // for opposite investigations.
        let served: Vec<u64> = self
            .tallies()
            .iter()
            .zip(&start.requests)
            .map(|(end, start)| end.saturating_sub(*start))
            .collect();

        let requests: u64 = served.iter().sum();
        let completion_processors_used = served.iter().filter(|count| **count > 0).count();
        let busiest = served.iter().copied().max().unwrap_or(0);
        let busiest_completion_processor_pct = if requests == 0 {
            0.0
        } else {
            (busiest as f64 / requests as f64) * 100.0
        };

        let processor_time = stats
            .processor_time
            .saturating_sub(start.stats.processor_time);
        let cycles = stats
            .cycles
            .zip(start.stats.cycles)
            .map(|(end, start)| end.saturating_sub(start));
        let io = start.io.map(|start| IoCounters::capture().since(start));

        // A window with no requests would make the per-request figures meaningless, so they are
        // reported as zero rather than as a division artifact.
        let per_request = |total: f64| {
            if requests == 0 {
                0.0
            } else {
                total / requests as f64
            }
        };

        let available_secs = duration.as_secs_f64() * self.processors as f64;
        let processor_usage_pct = if available_secs > 0.0 {
            (processor_time.as_secs_f64() / available_secs) * 100.0
        } else {
            0.0
        };

        Some(WindowReport {
            server_configuration: self.server_configuration,
            requests,
            duration_secs: duration.as_secs_f64(),
            processors: self.processors,
            completion_processors_used,
            busiest_completion_processor_pct,
            processor_time_secs: processor_time.as_secs_f64(),
            processor_usage_pct,
            us_per_req: per_request(processor_time.as_secs_f64() * 1e6),
            cycles,
            cycles_per_req: cycles.map(|cycles| cycles.checked_div(requests).unwrap_or(0)),
            reads_per_req: io.map(|io| per_request(io.reads as f64)),
            bytes_per_read: io.map(|io| {
                if io.reads == 0 {
                    0.0
                } else {
                    io.read_bytes as f64 / io.reads as f64
                }
            }),
            writes_per_req: io.map(|io| per_request(io.writes as f64)),
            bytes_per_write: io.map(|io| {
                if io.writes == 0 {
                    0.0
                } else {
                    io.write_bytes as f64 / io.writes as f64
                }
            }),
            end_working_set_bytes: stats.working_set_bytes,
            peak_working_set_bytes: stats.peak_working_set_bytes,
            end_private_bytes: stats.private_bytes,
        })
    }
}

/// What the server spent serving one measurement window.
///
/// `peak_working_set_bytes` spans the whole process lifetime rather than the window, because the
/// platform counter behind it cannot be reset. Completion-placement fields identify processors
/// that completed handler responses; they do not measure per-processor processor time.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct WindowReport {
    server_configuration: &'static str,
    requests: u64,
    duration_secs: f64,
    processors: usize,
    completion_processors_used: usize,
    busiest_completion_processor_pct: f64,
    processor_time_secs: f64,
    processor_usage_pct: f64,
    us_per_req: f64,
    cycles: Option<u64>,
    cycles_per_req: Option<u64>,
    reads_per_req: Option<f64>,
    bytes_per_read: Option<f64>,
    writes_per_req: Option<f64>,
    bytes_per_write: Option<f64>,
    end_working_set_bytes: u64,
    peak_working_set_bytes: u64,
    end_private_bytes: u64,
}

/// Acknowledges an armed window, echoing the counter values it was armed at.
#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct StartAck {
    requests_at_start: u64,
}

impl ControlPlane {
    /// Arms a window and acknowledges it with the counter values it was armed at.
    pub(crate) fn start_ack(&self) -> StartAck {
        let window = self.start();
        StartAck {
            requests_at_start: window.requests.iter().sum(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_uses_the_configured_processor_budget() {
        let control = ControlPlane::new("test", 2, false);

        control.start();
        let report = control.end().unwrap();

        assert_eq!(report.server_configuration, "test");
        assert_eq!(report.processors, 2);
    }
}
