// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use performables::arc::Arc;
use performables::sync::Async;
use performables::sync::barrier::Barrier;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tick::Clock;

use crate::common::Statistics;
use crate::process_cycles;
use crate::server_control::{ServerControl, ServerReport};

/// Coordinates the tracking of resource consumption during a load test run.
#[derive(Debug)]
pub(crate) struct ResourceTracker {
    memory_allocations: alloc_tracker::Session,
    processor_time: all_the_time::Session,
    // The barrier is released once all tasks have completed their warmup phase.
    // We start the resource consumption measurements at that point.
    warmed_up_barrier: Arc<Barrier<Async>>,

    // The barrier is released when all tasks are allowed to start their measured run.
    start_barrier: Arc<Barrier<Async>>,

    /// The open-loop epoch shared by all workers.
    schedule_started: Arc<OnceLock<Instant>>,

    /// Set by a worker that cannot complete warmup.
    warmup_failed: Arc<AtomicBool>,

    memory_span: Option<alloc_tracker::ProcessSpan>,
    time_span: Option<all_the_time::ProcessSpan>,
    start_cycles: u64,
    // Present only when the operator asked for server-side measurements.
    server_control: Option<ServerControl>,
    server_report: Option<ServerReport>,
}

impl ResourceTracker {
    pub(crate) fn new(tasks: usize, server_control: Option<ServerControl>) -> Self {
        let warmed_up_barrier = Arc::new(Barrier::new(tasks + 1));
        let start_barrier = Arc::new(Barrier::new(tasks + 1));

        Self {
            memory_allocations: alloc_tracker::Session::new().no_stdout().no_file(),
            processor_time: all_the_time::Session::new().no_stdout().no_file(),

            warmed_up_barrier,
            start_barrier,

            schedule_started: Arc::new(OnceLock::new()),
            warmup_failed: Arc::new(AtomicBool::new(false)),

            memory_span: None,
            time_span: None,
            start_cycles: 0,

            server_control,
            server_report: None,
        }
    }

    /// Returns the first barrier tasks must wait behind after completing their warmup phase.
    pub(crate) fn warmed_up_barrier(&self) -> Arc<Barrier<Async>> {
        Arc::clone(&self.warmed_up_barrier)
    }

    /// Returns the second barrier tasks must wait behind before starting their work.
    ///
    /// The measured phase begins after this barrier is released.
    pub(crate) fn start_barrier(&self) -> Arc<Barrier<Async>> {
        Arc::clone(&self.start_barrier)
    }

    /// Returns the shared measured-run epoch.
    pub(crate) fn schedule_started(&self) -> Arc<OnceLock<Instant>> {
        Arc::clone(&self.schedule_started)
    }

    /// Returns the flag used to prevent measured traffic after a warmup failure.
    pub(crate) fn warmup_failed(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.warmup_failed)
    }

    /// Starts the measured phase after every worker reported its warmup state.
    pub(crate) async fn start_measured_phase(
        &mut self,
        clock: &Clock,
    ) -> Result<(), ohno::AppError> {
        // A failed warmup must still release the workers, but must not arm the server or begin
        // local measurement. Workers then return their retained error without sending traffic.
        if self.warmup_failed.load(Ordering::Acquire) {
            self.publish_schedule_start(clock);
            self.start_barrier.wait_async().await;
            return Ok(());
        }

        // Arm the server before any local counter, so the server's window is a superset of ours
        // and cannot miss requests that the client counts.
        if let Some(control) = &self.server_control {
            control.start().await?;
        }

        // We measure the entire process because I/O subsystems also use background threads,
        // which it is critical to include, and may shuffle tasks around between threads freely.
        self.memory_span = Some(
            self.memory_allocations
                .operation("http-load")
                .measure_process(),
        );
        self.time_span = Some(self.processor_time.operation("http-load").measure_process());

        self.start_cycles = process_cycles::query_process_cycle_time();

        self.publish_schedule_start(clock);
        self.start_barrier.wait_async().await;

        Ok(())
    }

    /// Publishes the only epoch used by the open-loop schedules.
    fn publish_schedule_start(&self, clock: &Clock) {
        self.schedule_started
            .set(clock.instant())
            .expect("the measured schedule starts exactly once");
    }

    /// Closes the server's measurement window, if one was armed.
    ///
    /// Kept separate from finalizing the local measurements so the window closes as soon as the
    /// workload futures complete, rather than after report rendering.
    pub(crate) async fn close_server_window(&mut self) -> Result<(), ohno::AppError> {
        let Some(control) = &self.server_control else {
            return Ok(());
        };

        self.server_report = Some(control.end().await?);

        Ok(())
    }

    pub(crate) fn take_server_report(&mut self) -> Option<ServerReport> {
        self.server_report.take()
    }

    /// Completes the measured phase by finalizing resource measurements
    /// and returning statistics that include the resource usage reports.
    pub(crate) fn complete_measured_phase(
        &mut self,
        aggregate_statistics: Statistics,
        worker_count: usize,
    ) -> Statistics {
        // Complete the resource measurements and divide by total number of requests completed.
        drop(
            self.memory_span
                .take()
                .expect("memory span must be active when the measured phase completes")
                .iterations(aggregate_statistics.total as u64),
        );
        drop(
            self.time_span
                .take()
                .expect("time span must be active when the measured phase completes")
                .iterations(aggregate_statistics.total as u64),
        );

        let end_cycles = process_cycles::query_process_cycle_time();
        let total_cycles = end_cycles.saturating_sub(self.start_cycles);
        let processor_cycles_per_req = if aggregate_statistics.total > 0 {
            total_cycles / aggregate_statistics.total as u64
        } else {
            0
        };

        let processor_time_report = self.processor_time.to_report();

        // Calculate processor usage ratio:
        // (cpu_time_per_request * total_requests) / (actual_duration * worker_count)
        // Result is a ratio where 1.0 = 100% CPU usage
        let processor_usage_ratio =
            if let Some((_name, operation)) = processor_time_report.operations().next() {
                let total_cpu_time = operation.total_processor_time().as_secs_f64();
                let available_time =
                    aggregate_statistics.actual_duration.as_secs_f64() * (worker_count as f64);
                if available_time > 0.0 {
                    total_cpu_time / available_time
                } else {
                    0.0
                }
            } else {
                0.0
            };

        Statistics {
            memory_allocations: self.memory_allocations.to_report(),
            processor_time: processor_time_report,
            processor_usage_ratio,
            processor_cycles_per_req,
            ..aggregate_statistics
        }
    }
}

impl Drop for ResourceTracker {
    fn drop(&mut self) {
        // A runner may return an error after measurement starts. Zero marks the abandoned
        // measurement without masking the original error with a span-drop panic.
        if let Some(span) = self.memory_span.take() {
            drop(span.iterations(0));
        }
        if let Some(span) = self.time_span.take() {
            drop(span.iterations(0));
        }
    }
}
