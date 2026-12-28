// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Background writer thread that drains a bounded log channel and writes to a
//! [`Write`] sink.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use observed_destination_core::{DestinationResult, LogFormatConfig, ResourceHeader, Rfc3339Nanos, print_log_record};
use opentelemetry_sdk::Resource;
use performables::Error as ChannelError;
use performables::arc::Arc;
use performables::sync::channel::{OneshotSender, Receiver, bounded, unbounded};
use performables::sync::mutex::Mutex;
use tick::SimpleClock;

use crate::FileLogInitError;
use crate::buffered_writer::BufferedWriter;
use crate::messages::{ControlMessage, QueuedLog};
use crate::processor::{BackgroundLogProcessor, BackgroundWriterInner, DROPPED_EVENT_WARN_INTERVAL};

/// Default number of log records buffered before the channel starts dropping.
pub(crate) const DEFAULT_QUEUE_CAPACITY: usize = 4_096;

/// Default capacity of the worker's reusable byte buffer.
/// Initial tunable policy: coalesce small writes at a bounded per-worker memory cost,
/// not a measured optimum.
pub(crate) const DEFAULT_BUFFER_SIZE: usize = 256 * 1024;

/// Default interval between automatic flushes of pending bytes.
/// Initial tunable policy balancing write coalescing against output visibility,
/// not a measured optimum.
pub(crate) const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_secs(5);

/// Default pause of the worker after a batch that empties the record queue.
///
/// A worker that keeps up with its producers empties the queue after almost
/// every record. Without a pause, it then waits, and the next record must wake
/// it. A wake costs system calls on both threads. During the pause, records
/// collect without a wake, and the worker writes them in one batch. Records
/// reach the write buffer up to this time later, but the file sees them only at
/// the next buffer write or flush anyway. A longer pause saves few more wakes
/// and lets a burst fill more of the queue. The pause is a timed wait on the
/// wake channel. On Windows, such a wait ends at a tick of the system timer, so
/// at the default timer resolution the pause can last about 16 ms. Initial
/// tunable policy, not a measured optimum.
pub(crate) const DEFAULT_BATCH_DELAY: Duration = Duration::from_millis(1);

/// Default maximum time `force_flush` waits for the writer thread to acknowledge
/// a flush request.
pub(crate) const DEFAULT_FLUSH_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(1);

const MAX_LOG_DRAIN_PER_TICK: usize = 256;

/// The automatic flush interval must be nonzero.
#[ohno::error]
pub(crate) struct InvalidFlushInterval;

/// The record queue capacity must be nonzero.
#[ohno::error]
pub(crate) struct InvalidQueueCapacity;

/// Validates the configuration, opens the writer with `open`, and spawns the
/// background worker thread.
pub(crate) fn background_processor(
    format_config: LogFormatConfig,
    open: impl FnOnce() -> std::io::Result<Box<dyn Write + Send>>,
    queue_capacity: usize,
    buffer_size: usize,
    flush_interval: Duration,
    batch_delay: Duration,
    flush_ack_timeout: std::time::Duration,
) -> DestinationResult<BackgroundLogProcessor> {
    // Validate before opening, because opening creates the file and its directory.
    if flush_interval.is_zero() {
        return Err(FileLogInitError::caused_by(InvalidFlushInterval::new()).into());
    }
    if queue_capacity == 0 {
        return Err(FileLogInitError::caused_by(InvalidQueueCapacity::new()).into());
    }
    let writer = open().map_err(FileLogInitError::caused_by)?;
    let writer = BufferedWriter::with_capacity(buffer_size, writer);

    let (log_tx, log_rx) = bounded(queue_capacity);
    let (control_tx, control_rx) = unbounded();
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "A wake carries no data and the worker examines both queues after any wake, so a second pending wake only adds an empty loop iteration.")]
    let (wake_tx, wake_rx) = bounded(1);
    // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "A flag that starts set lets only the first record send one extra wake, which ends a wait or a pause early.")]
    let worker_waiting = Arc::new(AtomicBool::new(false));
    let dropped_event_count = Arc::new(AtomicU64::new(0));

    let worker_wait_flag = Arc::clone(&worker_waiting);
    let worker_dropped_event_count = Arc::clone(&dropped_event_count);
    let worker_handle = thread::spawn(move || {
        let worker = Worker::new(
            writer,
            log_rx,
            control_rx,
            wake_rx,
            worker_wait_flag,
            format_config,
            worker_dropped_event_count,
            flush_interval,
            batch_delay,
            SimpleClock::new_system(),
        );
        worker.run(Receiver::recv_timeout)
    });

    let inner = Arc::new(BackgroundWriterInner {
        log_tx,
        control_tx,
        wake_tx,
        worker_waiting,
        flush_ack_timeout,
        is_shutdown: AtomicBool::new(false),
        worker: Mutex::new(Some(worker_handle)),
        dropped_event_count,
    });

    Ok(BackgroundLogProcessor { inner })
}

/// What one turn of the serve loop did with the record queue.
enum Batch {
    /// Records wait for the first resource, so the worker left them queued.
    Held,
    /// The queue had no record.
    Empty,
    /// The worker wrote records. Unless the batch emptied the queue, it reached its size limit.
    Written { emptied_queue: bool },
}

struct Worker {
    log_rx: Receiver<QueuedLog>,
    control_rx: Receiver<ControlMessage>,
    wake_rx: Receiver<()>,
    /// Set while the worker waits for records, so that the next record wakes it.
    waiting: Arc<AtomicBool>,
    format_config: LogFormatConfig,
    writer: BufferedWriter,
    clock: SimpleClock,
    shutdown_ack: Option<OneshotSender<Result<(), String>>>,
    flush_interval: Duration,
    batch_delay: Duration,
    // Scheduled/explicit flush attempt time, not successful byte transfer time.
    // Capacity-triggered writes do not restart the automatic cadence.
    last_flush: Instant,
    resource_header: ResourceHeader,
    resource_received: bool,
    formatted: Vec<u8>,
    first_write_error: Option<String>,
    dropped_event_count: Arc<AtomicU64>,
    next_dropped_event_check: Instant,
    last_dropped_event_check: SystemTime,
}

impl Worker {
    /// The registration boundary validates that `flush_interval` is nonzero.
    #[expect(
        clippy::too_many_arguments,
        reason = "The worker owns each channel receiver, its writer, its scheduling inputs, and the state it shares with producers"
    )]
    fn new(
        writer: BufferedWriter,
        log_rx: Receiver<QueuedLog>,
        control_rx: Receiver<ControlMessage>,
        wake_rx: Receiver<()>,
        waiting: Arc<AtomicBool>,
        format_config: LogFormatConfig,
        dropped_event_count: Arc<AtomicU64>,
        flush_interval: Duration,
        batch_delay: Duration,
        clock: SimpleClock,
    ) -> Self {
        Self {
            log_rx,
            control_rx,
            wake_rx,
            waiting,
            format_config,
            writer,
            flush_interval,
            batch_delay,
            last_flush: clock.instant(),
            resource_header: ResourceHeader::new(),
            resource_received: false,
            formatted: Vec::new(),
            first_write_error: None,
            dropped_event_count,
            next_dropped_event_check: clock.instant() + DROPPED_EVENT_WARN_INTERVAL,
            last_dropped_event_check: clock.system_time(),
            clock,
            shutdown_ack: None,
        }
    }

    fn run(mut self, receive_wake: impl FnMut(&Receiver<()>, Duration) -> Result<(), ChannelError>) -> Result<(), String> {
        self.serve(receive_wake);
        self.report_dropped_events(SystemTime::now());
        let result = self.flush_pending();
        let ack = self.shutdown_ack.take();
        // Finish all writer I/O, including destruction, before acknowledging.
        drop(self);
        if let Some(ack) = ack {
            let _ = ack.send(result.clone());
        }
        result
    }

    /// Drain logs and handle control messages until shutdown.
    fn serve(&mut self, mut receive_wake: impl FnMut(&Receiver<()>, Duration) -> Result<(), ChannelError>) {
        loop {
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "Mutant b401d06c3556 never reads control requests, so cold runs stall in tests that run a real worker before closing_the_control_input_stops_the_worker_without_waiting detects it.")]
            if self.process_control_messages() {
                return;
            }

            // Records wait for the first resource, so that its header comes before the first record.
            // #[gamma::skip(cond.always_false, cond.negate, tag = "timeout", reason = "The mutants never read records once the resource arrived, so cold runs stall in tests that wait for a real worker to write a record before records_wake_the_worker_only_while_it_waits_for_them detects them.")]
            let batch = if self.resource_received {
                match self.log_rx.try_recv() {
                    Ok(log) => {
                        self.write_log(&log);
                        // Drain a bounded batch before checking control messages again
                        // so control stays responsive under sustained logging.
                        Batch::Written {
                            emptied_queue: self.drain_ready_logs(MAX_LOG_DRAIN_PER_TICK),
                        }
                    }
                    Err(error) if error.is_empty() => Batch::Empty,
                    Err(error) => {
                        debug_assert!(error.is_closed());
                        return;
                    }
                }
            } else {
                Batch::Held
            };

            self.report_dropped_events_if_due();
            self.flush_if_due();

            let keep_serving = match batch {
                // Only the control message that brings the resource can end this
                // wait, and control messages always wake the worker.
                Batch::Held => self.wait_for_wake(&mut receive_wake),
                Batch::Empty => self.wait_for_record(&mut receive_wake),
                // New records collect during the pause, so that one batch takes them all.
                Batch::Written { emptied_queue: true } if !self.batch_delay.is_zero() => self.pause(&mut receive_wake),
                // A full batch can leave records queued, so the next batch starts at once.
                Batch::Written { .. } => true,
            };
            if !keep_serving {
                return;
            }
        }
    }

    /// Waits for a wake or the next deadline.
    ///
    /// Returns `false` when the wake input closed, so that the worker stops.
    fn wait_for_wake(&mut self, receive_wake: &mut impl FnMut(&Receiver<()>, Duration) -> Result<(), ChannelError>) -> bool {
        let result = receive_wake(&self.wake_rx, self.wait_timeout(self.clock.instant()));
        self.finish_wait(result)
    }

    /// Waits like [`Self::wait_for_wake`], but the next queued record also ends the wait.
    // #[gamma::skip(fn_value.bool_true, tag = "timeout", reason = "The mutant never waits, so cold runs stall in tests whose idle worker then polls without end before the_worker_waits_for_a_record_only_while_the_queue_is_empty detects it.")]
    fn wait_for_record(&mut self, receive_wake: &mut impl FnMut(&Receiver<()>, Duration) -> Result<(), ChannelError>) -> bool {
        self.waiting.store(true, Ordering::Relaxed);
        // Pairs with the fence in `BackgroundWriterInner::wake_waiting_worker`.
        // Either this check sees a record that a producer queued, or that producer
        // sees the flag and wakes the worker. So no record waits for the timeout.
        // #[gamma::skip(stmt.delete_call, reason = "The fence orders the waiting flag against a record that a producer queues at the same time. Only a concurrency model checker can observe a missing fence.")]
        fence(Ordering::SeqCst);
        // #[gamma::skip(cond.always_true, cond.negate, unary.remove_not, tag = "timeout", reason = "The mutants skip the wait while the queue is empty, so cold runs stall in tests whose idle worker then polls without end before the_worker_waits_for_a_record_only_while_the_queue_is_empty detects them.")]
        if !self.log_rx.is_empty() {
            self.waiting.store(false, Ordering::Relaxed);
            return true;
        }
        let result = receive_wake(&self.wake_rx, self.wait_timeout(self.clock.instant()));
        self.waiting.store(false, Ordering::Relaxed);
        self.finish_wait(result)
    }

    /// Pauses after a batch that emptied the queue, so that new records collect.
    ///
    /// The worker does not set its waiting flag, so new records do not wake it.
    /// Control messages and a full queue still wake it, and the pause ends no
    /// later than the next deadline. Returns `false` when the wake input closed.
    fn pause(&mut self, receive_wake: &mut impl FnMut(&Receiver<()>, Duration) -> Result<(), ChannelError>) -> bool {
        let timeout = self.batch_delay.min(self.wait_timeout(self.clock.instant()));
        let result = receive_wake(&self.wake_rx, timeout);
        self.finish_wait(result)
    }

    /// Returns whether the worker keeps serving after a wait that ended with `result`.
    fn finish_wait(&mut self, result: Result<(), ChannelError>) -> bool {
        match result {
            Ok(()) => true,
            Err(error) if error.is_timeout() => {
                self.flush_if_due();
                true
            }
            Err(error) => {
                debug_assert!(error.is_closed());
                false
            }
        }
    }

    fn wait_timeout(&self, now: Instant) -> Duration {
        let mut timeout = self.next_dropped_event_check.saturating_duration_since(now);
        if !self.writer.buffer().is_empty() {
            timeout = timeout.min(self.flush_interval.saturating_sub(now.duration_since(self.last_flush)));
        }
        timeout
    }

    // #[gamma::skip(fn_value.bool_false, tag = "timeout", reason = "Mutant 212b1e712039 never reads control requests, so cold runs stall in tests that run a real worker before closing_the_control_input_stops_the_worker_without_waiting detects it.")]
    fn process_control_messages(&mut self) -> bool {
        // #[gamma::skip(bool_expr.negate, tag = "equivalent", reason = "Every loop exit returns from the enclosing function, so negating the loop result can never run.")]
        loop {
            match self.control_rx.try_recv() {
                Ok(ControlMessage::Shutdown(ack)) => {
                    self.shutdown_ack = Some(ack);
                    return true;
                }
                Ok(ControlMessage::Flush(ack)) => {
                    let _ = ack.send(self.flush_pending());
                }
                Ok(ControlMessage::SetResource(resource)) => self.apply_resource(&resource),
                Err(error) if error.is_empty() => return false,
                Err(error) => {
                    debug_assert!(error.is_closed());
                    return true;
                }
            }
        }
    }

    fn apply_resource(&mut self, resource: &Resource) {
        self.resource_header.set_resource(resource);
        self.resource_received = true;
    }

    fn report_dropped_events_if_due(&mut self) {
        let now = self.clock.instant();
        if now >= self.next_dropped_event_check {
            self.report_dropped_events(SystemTime::now());
            self.next_dropped_event_check = now + DROPPED_EVENT_WARN_INTERVAL;
        }
    }

    fn flush_if_due(&mut self) {
        let now = self.clock.instant();
        if now.duration_since(self.last_flush) < self.flush_interval {
            return;
        }
        // Advance even after failures or empty ticks, avoiding idle flushes and busy retries.
        self.last_flush = now;
        if !self.writer.buffer().is_empty()
            && let Err(err) = self.writer.flush()
        {
            self.record_write_error(err.to_string());
        }
    }

    /// Writes up to `max_logs` queued records. Returns whether the queue is empty afterwards.
    fn drain_ready_logs(&mut self, max_logs: usize) -> bool {
        for _ in 0..max_logs {
            let Ok(log) = self.log_rx.try_recv() else {
                return true;
            };
            self.write_log(&log);
        }
        // The record at the limit can be the last one.
        self.log_rx.is_empty()
    }

    fn write_log(&mut self, log: &QueuedLog) {
        if let Err(err) = self.write_log_result(log) {
            self.record_write_error(err);
        }
    }

    fn write_log_result(&mut self, log: &QueuedLog) -> Result<(), String> {
        let _ = self.resource_header.print_once(&mut self.formatted);
        let _ = print_log_record(&mut self.formatted, &log.record, &log.scope, self.format_config);
        self.write_formatted()
    }

    /// Writes the formatted entry in one call, then empties the buffer for the next entry.
    fn write_formatted(&mut self) -> Result<(), String> {
        let result = self.writer.write_all(&self.formatted).map_err(|err| err.to_string());
        self.formatted.clear();
        result
    }

    fn record_write_error(&mut self, err: String) {
        if self.first_write_error.is_none() {
            self.first_write_error = Some(err);
        }
    }

    fn report_dropped_events(&mut self, now: SystemTime) {
        if let Some(message) = self.take_dropped_event_warning(now)
            && let Err(err) = self.write_dropped_event_warning(now, &message)
        {
            self.record_write_error(err);
        }
    }

    fn take_dropped_event_warning(&mut self, now: SystemTime) -> Option<String> {
        let count = self.dropped_event_count.swap(0, Ordering::AcqRel);
        let since = self.last_dropped_event_check;
        self.last_dropped_event_check = now;
        (count != 0).then(|| dropped_event_warning(count, since))
    }

    fn write_dropped_event_warning(&mut self, now: SystemTime, message: &str) -> Result<(), String> {
        let _ = self.resource_header.print_once(&mut self.formatted);
        let _ = write_warning_line(&mut self.formatted, now, message);
        self.write_formatted()
    }

    /// Writes the records queued when the request starts and flushes the writer.
    fn flush_pending(&mut self) -> Result<(), String> {
        // Records queued later wait for the serve loop. Under sustained logging,
        // the drain thus ends, and control messages and deadlines still run.
        self.drain_ready_logs(self.log_rx.len());
        let mut first_error = self.first_write_error.take();
        match self.writer.flush().map_err(|err| err.to_string()) {
            Err(err) if first_error.is_none() => first_error = Some(err),
            _ => {}
        }
        self.last_flush = self.clock.instant();

        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

fn dropped_event_warning(count: u64, since: SystemTime) -> String {
    format!("dropped {count} events since {}", Rfc3339Nanos::from(since))
}

fn write_warning_line(writer: &mut (impl Write + ?Sized), timestamp: SystemTime, message: &str) -> std::io::Result<()> {
    // Fixed nanosecond precision keeps the timestamp width consistent across
    // every line (see `Rfc3339Nanos`).
    writeln!(writer, "[{}] WARN: {message}", Rfc3339Nanos::from(timestamp))
}

#[cfg(test)]
mod tests {
    use std::{io, str};

    use opentelemetry::logs::{LogRecord as _, Logger as _, LoggerProvider as _};
    use opentelemetry_sdk::error::OTelSdkError;
    use opentelemetry_sdk::logs::{LogProcessor as _, SdkLoggerProvider};
    use performables::sync::channel::{Sender, oneshot};
    use performables::sync::mutex::MutexGuard;

    use super::*;

    struct FailWriter;

    impl Write for FailWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    /// Fails each write with its one-based call number.
    #[derive(Default)]
    struct NumberedFailWriter(usize);

    impl Write for NumberedFailWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            self.0 += 1;
            Err(io::Error::other(format!("write {} failed", self.0)))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct PanicWriter;

    impl Write for PanicWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            panic!("writer panicked");
        }

        fn flush(&mut self) -> io::Result<()> {
            panic!("writer panicked");
        }
    }

    #[derive(Clone)]
    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    /// Locks shared fixture state, even after a failed assertion poisoned it.
    ///
    /// Dropping a worker writes its buffered bytes to its writer, also while a
    /// failed assertion unwinds. A second panic there would abort the test binary.
    fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
        state.lock_result().unwrap_or_else(performables::Error::into_inner)
    }

    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            lock(&self.0).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            lock(&self.0).flush()
        }
    }

    fn queued_log(body: &'static str) -> QueuedLog {
        let scope = opentelemetry::InstrumentationScope::builder("test-lib").build();
        let provider = SdkLoggerProvider::builder().build();
        let logger = provider.logger("test-lib");
        let mut record = logger.create_log_record();
        record.set_body(opentelemetry::logs::AnyValue::String(body.into()));

        QueuedLog { record, scope }
    }

    fn emit(processor: &BackgroundLogProcessor, body: &'static str) {
        let QueuedLog { mut record, scope } = queued_log(body);
        processor.emit(&mut record, &scope);
    }

    fn output_text(output: &Mutex<Vec<u8>>) -> String {
        String::from_utf8(output.lock().clone()).unwrap()
    }

    fn worker_with_writer(writer: Box<dyn Write + Send>, log_rx: Receiver<QueuedLog>) -> Worker {
        worker_with_buffer(writer, log_rx, 0)
    }

    fn worker_with_buffer(writer: Box<dyn Write + Send>, log_rx: Receiver<QueuedLog>, buffer_size: usize) -> Worker {
        let (_control_tx, control_rx) = unbounded();
        let (_wake_tx, wake_rx) = bounded(1);
        Worker::new(
            BufferedWriter::with_capacity(buffer_size, writer),
            log_rx,
            control_rx,
            wake_rx,
            Arc::new(AtomicBool::new(false)),
            LogFormatConfig::minimal(),
            Arc::new(AtomicU64::new(0)),
            DEFAULT_FLUSH_INTERVAL,
            Duration::ZERO,
            SimpleClock::new_system(),
        )
    }

    /// The processor side of a worker's inputs, which tests use to send work,
    /// record losses, or close an input.
    struct WorkerInputs {
        log_tx: Sender<QueuedLog>,
        control_tx: Sender<ControlMessage>,
        wake_tx: Sender<()>,
        worker_waiting: Arc<AtomicBool>,
        dropped_event_count: Arc<AtomicU64>,
    }

    impl WorkerInputs {
        /// A processor that sends records and requests through these inputs.
        fn into_processor(self) -> BackgroundLogProcessor {
            BackgroundLogProcessor {
                inner: Arc::new(BackgroundWriterInner {
                    log_tx: self.log_tx,
                    control_tx: self.control_tx,
                    wake_tx: self.wake_tx,
                    worker_waiting: self.worker_waiting,
                    flush_ack_timeout: DEFAULT_FLUSH_ACK_TIMEOUT,
                    is_shutdown: AtomicBool::new(false),
                    worker: Mutex::new(None),
                    dropped_event_count: self.dropped_event_count,
                }),
            }
        }
    }

    /// The worker does not pause after a batch, so scripted waits see no pauses.
    fn worker_with_inputs(writer: Box<dyn Write + Send>, buffer_size: usize, clock: SimpleClock) -> (Worker, WorkerInputs) {
        batching_worker_with_inputs(writer, buffer_size, clock, Duration::ZERO)
    }

    fn batching_worker_with_inputs(
        writer: Box<dyn Write + Send>,
        buffer_size: usize,
        clock: SimpleClock,
        batch_delay: Duration,
    ) -> (Worker, WorkerInputs) {
        let (log_tx, log_rx) = unbounded();
        let (control_tx, control_rx) = unbounded();
        let (wake_tx, wake_rx) = bounded(1);
        let worker_waiting = Arc::new(AtomicBool::new(false));
        let dropped_event_count = Arc::new(AtomicU64::new(0));
        let worker = Worker::new(
            BufferedWriter::with_capacity(buffer_size, writer),
            log_rx,
            control_rx,
            wake_rx,
            Arc::clone(&worker_waiting),
            LogFormatConfig::minimal(),
            Arc::clone(&dropped_event_count),
            DEFAULT_FLUSH_INTERVAL,
            batch_delay,
            clock,
        );
        let inputs = WorkerInputs {
            log_tx,
            control_tx,
            wake_tx,
            worker_waiting,
            dropped_event_count,
        };
        (worker, inputs)
    }

    #[derive(Default)]
    struct WriteStats {
        bytes: Vec<u8>,
        writes: usize,
        flushes: usize,
    }

    struct CountingWriter(Arc<Mutex<WriteStats>>);

    impl Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut stats = lock(&self.0);
            stats.writes += 1;
            stats.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            lock(&self.0).flushes += 1;
            Ok(())
        }
    }

    #[test]
    fn idle_worker_flushes_without_another_record() {
        let stats = Arc::new(Mutex::new(WriteStats::default()));
        let control = tick::ClockControl::new();
        let (mut worker, inputs) = worker_with_inputs(
            Box::new(CountingWriter(Arc::clone(&stats))),
            DEFAULT_BUFFER_SIZE,
            control.to_simple_clock(),
        );
        worker.apply_resource(&Resource::builder_empty().build());
        let mut processor = Some(inputs.into_processor());
        let mut waits = 0;

        // Drive the real serve loop synchronously. Only the blocking receive is
        // scripted; no explicit flush, shutdown, or later record can expose bytes.
        worker.serve(|receiver, timeout| {
            waits += 1;
            match waits {
                1 => {
                    assert_eq!(timeout, DROPPED_EVENT_WARN_INTERVAL);
                    let QueuedLog { mut record, scope } = queued_log("idle record");
                    processor.as_ref().unwrap().emit(&mut record, &scope);
                    let wake = receiver.try_recv();
                    assert!(wake.is_ok(), "emitting a record must wake the worker");
                    wake
                }
                2 => {
                    let stats = stats.lock();
                    assert!(stats.bytes.is_empty());
                    assert_eq!(stats.flushes, 0);
                    assert_eq!(timeout, DEFAULT_FLUSH_INTERVAL);
                    control.advance(timeout.checked_sub(Duration::from_nanos(1)).unwrap());
                    receiver.recv_timeout(Duration::ZERO)
                }
                3 => {
                    // An early timeout must neither flush early nor lose the deadline.
                    let stats = stats.lock();
                    assert!(stats.bytes.is_empty());
                    assert_eq!(stats.flushes, 0);
                    assert_eq!(timeout, Duration::from_nanos(1));
                    control.advance(timeout);
                    receiver.recv_timeout(Duration::ZERO)
                }
                4 => {
                    let stats = stats.lock();
                    assert_eq!(str::from_utf8(&stats.bytes).unwrap().matches("idle record").count(), 1);
                    assert_eq!(stats.writes, 1);
                    assert_eq!(stats.flushes, 1);
                    assert_eq!(timeout, DROPPED_EVENT_WARN_INTERVAL.checked_sub(DEFAULT_FLUSH_INTERVAL).unwrap());
                    drop(processor.take());
                    receiver.recv_timeout(Duration::ZERO)
                }
                _ => panic!("worker failed to return to a clean idle wait"),
            }
        });
        assert_eq!(waits, 4);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn idle_worker_reports_losses_when_the_report_is_due() {
        let control = tick::ClockControl::new();
        let output = Arc::new(Mutex::new(Vec::new()));
        let (mut worker, inputs) = worker_with_inputs(Box::new(SharedWriter(Arc::clone(&output))), 0, control.to_simple_clock());
        // Records, and thus losses, exist only after `build()` delivered the resource.
        worker.apply_resource(&Resource::builder_empty().build());
        // Simulates two records that the processor dropped while the worker was busy.
        inputs.dropped_event_count.store(2, Ordering::Relaxed);
        let mut wake_tx = Some(inputs.wake_tx);
        let mut waits = 0;

        worker.serve(|receiver, timeout| {
            waits += 1;
            assert!(waits <= 2, "the worker must stop when its wake input closes");
            if waits == 1 {
                // The first report is due one interval after the worker starts, not earlier.
                assert!(output.lock().is_empty());
                assert_eq!(timeout, DROPPED_EVENT_WARN_INTERVAL);
                control.advance(timeout);
                return receiver.recv_timeout(Duration::ZERO);
            }

            // The report is written while idle, without a record or flush to trigger it.
            assert!(output_text(&output).contains("WARN: dropped 2 events since 1970-01-01T00:00:00.000000000Z\n"));
            drop(wake_tx.take());
            receiver.recv_timeout(Duration::ZERO)
        });

        assert_eq!(waits, 2);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn idle_wait_deadlines_and_timeout_flush_use_the_controlled_clock() {
        let (_log_tx, log_rx) = unbounded();
        let stats = Arc::new(Mutex::new(WriteStats::default()));
        let mut worker = worker_with_buffer(Box::new(CountingWriter(Arc::clone(&stats))), log_rx, DEFAULT_BUFFER_SIZE);
        let (_wake_tx, wake_rx) = bounded(1);
        worker.wake_rx = wake_rx;
        let control = tick::ClockControl::new();
        worker.clock = control.to_simple_clock();
        worker.last_flush = worker.clock.instant();
        worker.next_dropped_event_check = worker.last_flush + worker.flush_interval * 3;

        assert_eq!(worker.wait_timeout(worker.clock.instant()), worker.flush_interval * 3);
        worker.write_log(&queued_log("idle record"));
        assert_eq!(worker.wait_timeout(worker.clock.instant()), worker.flush_interval);
        control.advance(worker.flush_interval.checked_sub(Duration::from_nanos(1)).unwrap());
        assert_eq!(worker.wait_timeout(worker.clock.instant()), Duration::from_nanos(1));
        worker.flush_if_due();
        assert_eq!(stats.lock().flushes, 0);
        control.advance(Duration::from_nanos(1));
        assert_eq!(worker.wait_timeout(worker.clock.instant()), Duration::ZERO);
        // A zero-duration receive exercises the actual idle timeout path without sleeping.
        assert!(worker.wait_for_wake(&mut Receiver::recv_timeout));
        assert_eq!(stats.lock().flushes, 1);
        assert_eq!(worker.last_flush, worker.clock.instant());
        assert!(String::from_utf8(stats.lock().bytes.clone()).unwrap().contains("idle record"));
        assert_eq!(worker.wait_timeout(worker.clock.instant()), worker.flush_interval * 2);
        worker.write_log(&queued_log("overdue record"));
        control.advance(worker.flush_interval + Duration::from_nanos(1));
        assert_eq!(worker.wait_timeout(worker.clock.instant()), Duration::ZERO);
        assert!(worker.wait_for_wake(&mut Receiver::recv_timeout));
        assert_eq!(stats.lock().flushes, 2);

        worker.write_log(&queued_log("report deadline is earlier"));
        worker.next_dropped_event_check = worker.clock.instant() + Duration::from_nanos(1);
        assert_eq!(worker.wait_timeout(worker.clock.instant()), Duration::from_nanos(1));
        control.advance(Duration::from_nanos(2));
        assert_eq!(worker.wait_timeout(worker.clock.instant()), Duration::ZERO);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn capacity_writes_keep_cadence_and_explicit_flush_restarts_it() {
        let (_log_tx, log_rx) = unbounded();
        let stats = Arc::new(Mutex::new(WriteStats::default()));
        let mut worker = worker_with_buffer(Box::new(CountingWriter(Arc::clone(&stats))), log_rx, 64);
        let control = tick::ClockControl::new();
        worker.clock = control.to_simple_clock();
        worker.last_flush = worker.clock.instant();
        let origin = worker.last_flush;
        control.advance(worker.flush_interval / 2);
        worker.writer.write_all(&[b'x'; 64]).unwrap();
        assert_eq!(stats.lock().writes, 1);
        assert_eq!(worker.last_flush, origin);
        worker.writer.write_all(b"pending").unwrap();
        worker.flush_pending().unwrap();
        assert_eq!(worker.last_flush, worker.clock.instant());
        worker.writer.write_all(b"after explicit flush").unwrap();
        control.advance(worker.flush_interval.checked_sub(Duration::from_nanos(1)).unwrap());
        worker.flush_if_due();
        assert_eq!(stats.lock().flushes, 1);
        control.advance(Duration::from_nanos(1));
        worker.flush_if_due();
        assert_eq!(stats.lock().flushes, 2);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn automatic_flush_keeps_deadline_and_skips_empty_buffers() {
        let (_log_tx, log_rx) = unbounded();
        let stats = Arc::new(Mutex::new(WriteStats::default()));
        let mut worker = worker_with_buffer(Box::new(CountingWriter(Arc::clone(&stats))), log_rx, DEFAULT_BUFFER_SIZE);
        let control = tick::ClockControl::new();
        worker.clock = control.to_simple_clock();
        worker.last_flush = worker.clock.instant();
        let origin = worker.last_flush;
        worker.write_log(&queued_log("first record"));
        control.advance(worker.flush_interval.checked_sub(Duration::from_nanos(1)).unwrap());
        worker.flush_if_due();
        assert_eq!(worker.last_flush, origin);
        assert!(stats.lock().bytes.is_empty());

        control.advance(Duration::from_nanos(1));
        worker.write_log(&queued_log("second record"));
        worker.flush_if_due();
        assert_eq!(worker.last_flush, origin + worker.flush_interval);
        let output = String::from_utf8(stats.lock().bytes.clone()).unwrap();
        assert!(output.contains("first record"));
        assert!(output.contains("second record"));
        assert_eq!(stats.lock().flushes, 1);

        // At the next deadline an empty buffer advances the schedule without I/O.
        control.advance(worker.flush_interval);
        worker.flush_if_due();
        assert_eq!(stats.lock().flushes, 1);
        let empty_tick = worker.last_flush;
        worker.write_log(&queued_log("third record"));
        control.advance(Duration::from_nanos(1));
        worker.flush_if_due();
        assert_eq!(worker.last_flush, empty_tick);
        assert_eq!(stats.lock().flushes, 1);
        control.advance(worker.flush_interval);
        worker.flush_if_due();
        assert_eq!(stats.lock().flushes, 2);
        assert!(String::from_utf8(stats.lock().bytes.clone()).unwrap().contains("third record"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn automatic_flush_reports_buffered_write_failure() {
        let (_log_tx, log_rx) = unbounded();
        let mut worker = worker_with_buffer(Box::new(FailWriter), log_rx, DEFAULT_BUFFER_SIZE);
        worker.write_log(&queued_log("pending record"));
        let control = tick::ClockControl::new();
        worker.clock = control.to_simple_clock();
        worker.last_flush = worker.clock.instant();
        control.advance(worker.flush_interval);

        worker.flush_if_due();

        assert!(worker.first_write_error.as_ref().unwrap().contains("write failed"));
        assert_eq!(worker.last_flush, worker.clock.instant());
        assert!(worker.flush_pending().unwrap_err().contains("write failed"));
    }

    struct TransientFlushFailWriter(bool);

    impl Write for TransientFlushFailWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.0 {
                self.0 = false;
                Err(io::Error::other("temporary flush failure"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn automatic_flush_error_is_reported_even_after_writer_recovers() {
        let (_log_tx, log_rx) = unbounded();
        let mut worker = worker_with_buffer(Box::new(TransientFlushFailWriter(true)), log_rx, DEFAULT_BUFFER_SIZE);
        worker.write_log(&queued_log("pending record"));
        let control = tick::ClockControl::new();
        worker.clock = control.to_simple_clock();
        worker.last_flush = worker.clock.instant();
        control.advance(worker.flush_interval);

        worker.flush_if_due();

        assert!(worker.flush_pending().unwrap_err().contains("temporary flush failure"));
        worker.flush_pending().unwrap();
    }

    struct PartialFailWriter {
        output: Arc<Mutex<Vec<u8>>>,
        fail: bool,
    }

    impl Write for PartialFailWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail {
                self.fail = false;
                lock(&self.output).extend_from_slice(&buf[..2]);
                Err(io::Error::other("indeterminate prefix"))
            } else {
                lock(&self.output).extend_from_slice(buf);
                Ok(buf.len())
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn automatic_flush_discards_failed_batch_and_reports_it_once() {
        let (_log_tx, log_rx) = unbounded();
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut worker = worker_with_buffer(
            Box::new(PartialFailWriter {
                output: Arc::clone(&output),
                fail: true,
            }),
            log_rx,
            DEFAULT_BUFFER_SIZE,
        );
        worker.write_log(&queued_log("lost record"));
        worker.last_flush = worker.clock.instant().checked_sub(worker.flush_interval).unwrap();
        worker.flush_if_due();
        assert!(worker.writer.buffer().is_empty());
        assert_eq!(output.lock().len(), 2);
        worker.write_log(&queued_log("later record"));
        assert!(worker.flush_pending().unwrap_err().contains("indeterminate prefix"));
        worker.flush_pending().unwrap();
        let text = String::from_utf8(output.lock().clone()).unwrap();
        assert!(!text.contains("lost record"));
        assert_eq!(text.matches("later record").count(), 1);
    }

    fn processor_with_writer(writer: Box<dyn Write + Send>, buffer_size: usize, queue_capacity: usize) -> BackgroundLogProcessor {
        let mut processor = background_processor(
            LogFormatConfig::minimal(),
            || Ok(writer),
            queue_capacity,
            buffer_size,
            // Bytes reach the writer only when a test flushes or the buffer fills.
            Duration::from_hours(1),
            DEFAULT_BATCH_DELAY,
            DEFAULT_FLUSH_ACK_TIMEOUT,
        )
        .unwrap();
        // Like `LoggerProviderBuilder::build`, deliver a resource before any record.
        processor.set_resource(&Resource::builder_empty().build());
        processor
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn shutdown_returns_final_write_flush_and_remembered_errors() {
        use opentelemetry_sdk::logs::LogProcessor as _;
        for (writer, buffer_size, error) in [
            (Box::new(FailWriter) as Box<dyn Write + Send>, DEFAULT_BUFFER_SIZE, "write failed"),
            (Box::new(FlushFailWriter), DEFAULT_BUFFER_SIZE, "flush failed"),
            (Box::new(FailWriter), 0, "write failed"),
        ] {
            let processor = processor_with_writer(writer, buffer_size, DEFAULT_QUEUE_CAPACITY);
            processor.inner.log_tx.send(queued_log("final record")).unwrap();
            // A wake that `set_resource` left pending is enough, so a full wake channel is fine.
            let _ = processor.inner.wake_tx.try_send(());
            let result = processor.shutdown_with_timeout(Duration::from_secs(10)).unwrap_err();
            assert!(result.to_string().contains(error));
            processor.shutdown().unwrap();
            processor.force_flush().unwrap();
            assert!(processor.inner.worker.lock().is_none());
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn shutdown_reports_a_writer_panic() {
        let processor = processor_with_writer(Box::new(PanicWriter), DEFAULT_BUFFER_SIZE, DEFAULT_QUEUE_CAPACITY);
        emit(&processor, "final record");

        // The final flush panics the worker thread; shutdown joins it to report the panic.
        let error = processor.shutdown().unwrap_err();

        assert!(matches!(error, OTelSdkError::InternalFailure(message) if message.contains("panicked")));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn buffered_records_reach_the_writer_in_one_write_when_flushed() {
        let stats = Arc::new(Mutex::new(WriteStats::default()));
        let processor = processor_with_writer(
            Box::new(CountingWriter(Arc::clone(&stats))),
            DEFAULT_BUFFER_SIZE,
            DEFAULT_QUEUE_CAPACITY,
        );
        emit(&processor, "first record");
        emit(&processor, "second record");

        processor.force_flush().unwrap();

        // The resource header and both records were buffered and are written together.
        let stats = stats.lock();
        assert_eq!(stats.writes, 1);
        assert!(str::from_utf8(&stats.bytes).unwrap().ends_with("first record\nsecond record\n"));
    }

    /// Blocks the first write until the test releases it, then records all output.
    struct BlockingWriter {
        gate: Option<(Sender<()>, Receiver<()>)>,
        output: Arc<Mutex<Vec<u8>>>,
    }

    impl BlockingWriter {
        fn new(entered: Sender<()>, release: Receiver<()>, output: &Arc<Mutex<Vec<u8>>>) -> Self {
            Self {
                gate: Some((entered, release)),
                output: Arc::clone(output),
            }
        }
    }

    impl Write for BlockingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some((entered, release)) = self.gate.take() {
                entered.send(()).unwrap();
                release.recv().unwrap();
            }
            lock(&self.output).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn shutdown_timeout_does_not_join_blocked_writer_and_repeated_calls_are_noops() {
        use opentelemetry_sdk::logs::LogProcessor as _;
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let processor = processor_with_writer(
            Box::new(BlockingWriter::new(entered_tx, release_rx, &Arc::new(Mutex::new(Vec::new())))),
            DEFAULT_BUFFER_SIZE,
            DEFAULT_QUEUE_CAPACITY,
        );
        processor.inner.log_tx.send(queued_log("final record")).unwrap();
        assert!(matches!(
            processor.shutdown_with_timeout(Duration::from_millis(20)),
            Err(OTelSdkError::Timeout(_))
        ));
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        processor.shutdown().unwrap();
        processor.force_flush().unwrap();
        release_tx.send(()).unwrap();
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn records_beyond_queue_capacity_are_dropped_and_reported() {
        let (entered_tx, entered_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let output = Arc::new(Mutex::new(Vec::new()));
        let processor = processor_with_writer(Box::new(BlockingWriter::new(entered_tx, release_rx, &output)), 0, 2);
        emit(&processor, "first record");
        // The worker has taken the first record and is blocked writing it, so the queue is empty.
        entered_rx.recv().unwrap();

        // Two records fill the queue; the third finds it full.
        for body in ["second record", "third record", "overflow record"] {
            emit(&processor, body);
        }
        release_tx.send(()).unwrap();
        processor.shutdown().unwrap();

        let output = output_text(&output);
        assert!(output.contains("first record\nsecond record\nthird record\n"));
        assert!(!output.contains("overflow record"));
        assert_eq!(output.matches("WARN: dropped 1 events since ").count(), 1);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn worker_exit_reports_a_remembered_error_even_after_recovery() {
        let (_log_tx, log_rx) = unbounded();
        let mut worker = worker_with_buffer(Box::new(io::sink()), log_rx, DEFAULT_BUFFER_SIZE);
        worker.record_write_error("stored error".to_owned());
        worker.write_log(&queued_log("later record"));
        assert!(worker.run(Receiver::recv_timeout).unwrap_err().contains("stored error"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn shutdown_reports_remaining_losses() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let (worker, inputs) = worker_with_inputs(Box::new(SharedWriter(Arc::clone(&output))), 0, SimpleClock::new_system());
        // Simulates three records that the processor dropped since the last report.
        inputs.dropped_event_count.store(3, Ordering::Relaxed);
        let (ack_tx, ack_rx) = oneshot();
        inputs.control_tx.send(ControlMessage::Shutdown(ack_tx)).unwrap();

        worker
            .run(|_, _| panic!("a shutdown request must stop the worker without waiting"))
            .unwrap();

        // The final report is written even though the next periodic report is not due.
        assert_eq!(ack_rx.recv().unwrap(), Ok(()));
        assert!(output_text(&output).contains("WARN: dropped 3 events since "));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn flush_reports_the_first_of_several_write_errors() {
        let (_log_tx, log_rx) = unbounded();
        let mut worker = worker_with_writer(Box::new(NumberedFailWriter::default()), log_rx);

        worker.write_log(&queued_log("first record"));
        worker.write_log(&queued_log("second record"));

        // A later failure must not replace the first error that the caller has not seen.
        let error = worker.flush_pending().unwrap_err();
        assert!(error.contains("write 1 failed"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn buffering_coalesces_writes_without_changing_output() {
        let mut log = queued_log("buffered record");
        log.record.set_timestamp(SystemTime::UNIX_EPOCH);
        let mut expected_output = None;
        // Contrast bypass, small batches, and a buffer that holds the entire workload.
        for buffer_size in [0, 64, DEFAULT_BUFFER_SIZE] {
            let (_log_tx, log_rx) = unbounded();
            let stats = Arc::new(Mutex::new(WriteStats::default()));
            let mut worker = worker_with_buffer(Box::new(CountingWriter(Arc::clone(&stats))), log_rx, buffer_size);
            worker.apply_resource(&Resource::builder_empty().build());
            for _ in 0..1024 {
                worker.write_log(&log);
            }

            if buffer_size == DEFAULT_BUFFER_SIZE {
                assert!(stats.lock().bytes.is_empty());
            } else {
                assert!(!stats.lock().bytes.is_empty());
            }

            worker.flush_pending().unwrap();
            let stats = stats.lock();
            if buffer_size == DEFAULT_BUFFER_SIZE {
                assert_eq!(stats.writes, 1);
            } else if buffer_size == 0 {
                assert!(stats.writes >= 1024);
            } else {
                assert!(stats.writes > 1);
            }
            if let Some(expected) = &expected_output {
                assert_eq!(&stats.bytes, expected);
            } else {
                expected_output = Some(stats.bytes.clone());
            }
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn buffered_write_failure_is_reported_by_flush() {
        let (_log_tx, log_rx) = unbounded();
        let mut worker = worker_with_buffer(Box::new(FailWriter), log_rx, DEFAULT_BUFFER_SIZE);

        worker.write_log(&queued_log("buffered record"));

        assert!(worker.first_write_error.is_none());
        assert!(worker.flush_pending().unwrap_err().contains("write failed"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn direct_write_failure_is_recorded() {
        let (_log_tx, log_rx) = unbounded();
        let mut worker = worker_with_buffer(Box::new(FailWriter), log_rx, 0);

        worker.write_log(&queued_log("record"));

        if let Err(err) = worker.flush_pending() {
            assert_eq!(err, "write failed");
        } else {
            panic!("expected a write error to be returned");
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn closing_the_log_input_stops_the_worker_without_waiting() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let (mut worker, inputs) = worker_with_inputs(
            Box::new(SharedWriter(Arc::clone(&output))),
            DEFAULT_BUFFER_SIZE,
            SimpleClock::new_frozen(),
        );
        worker.apply_resource(&Resource::builder_empty().build());
        inputs.log_tx.send(queued_log("pending record")).unwrap();
        drop(inputs.log_tx);

        // The control and wake inputs stay open, so only the closed log input can stop the worker.
        worker
            .run(|_, _| panic!("a closed log input must stop the worker without a wait"))
            .unwrap();

        // Stopping must not lose the record that was queued before the input closed.
        assert_eq!(output_text(&output), "<Resource: >\npending record\n");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn closing_the_control_input_stops_the_worker_without_waiting() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let (mut worker, inputs) = worker_with_inputs(
            Box::new(SharedWriter(Arc::clone(&output))),
            DEFAULT_BUFFER_SIZE,
            SimpleClock::new_frozen(),
        );
        worker.apply_resource(&Resource::builder_empty().build());
        inputs.log_tx.send(queued_log("pending record")).unwrap();
        drop(inputs.control_tx);

        // The log and wake inputs stay open, so only the closed control input can stop the worker.
        worker
            .run(|_, _| panic!("a closed control input must stop the worker without a wait"))
            .unwrap();

        // The worker stops before it reads the log input, so the final drain in `run` writes the record.
        assert_eq!(output_text(&output), "<Resource: >\npending record\n");
    }

    /// Records output once the test opens the gate and panics on earlier output.
    struct GatedWriter {
        open: Arc<AtomicBool>,
        output: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for GatedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            assert!(
                self.open.load(Ordering::Relaxed),
                "the worker wrote before the test expected output"
            );
            lock(&self.output).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn closing_the_wake_input_stops_the_worker_at_its_first_wait() {
        // The writer accepts output only after the first wait. Every clock read moves the time
        // forward, so a worker that polls instead of waiting reaches its flush deadline and
        // writes the buffered record too early.
        let gate_open = Arc::new(AtomicBool::new(false));
        let output = Arc::new(Mutex::new(Vec::new()));
        let writer = GatedWriter {
            open: Arc::clone(&gate_open),
            output: Arc::clone(&output),
        };
        let clock = tick::ClockControl::new().auto_advance(Duration::from_millis(10)).to_simple_clock();
        let (mut worker, inputs) = worker_with_inputs(Box::new(writer), DEFAULT_BUFFER_SIZE, clock);
        worker.apply_resource(&Resource::builder_empty().build());
        inputs.log_tx.send(queued_log("pending record")).unwrap();
        drop(inputs.wake_tx);
        let mut waited = false;

        worker
            .run(|receiver, _| {
                // The closed wake input must end this wait and stop the worker.
                assert!(!waited, "the worker waited again after its wake input closed");
                waited = true;
                gate_open.store(true, Ordering::Relaxed);
                receiver.recv_timeout(Duration::ZERO)
            })
            .unwrap();

        assert_eq!(output_text(&output), "<Resource: >\npending record\n");
    }

    #[test]
    fn records_wait_for_the_provider_resource() {
        let gate_open = Arc::new(AtomicBool::new(false));
        let output = Arc::new(Mutex::new(Vec::new()));
        let writer = GatedWriter {
            open: Arc::clone(&gate_open),
            output: Arc::clone(&output),
        };
        let clock = tick::ClockControl::new().auto_advance(Duration::from_millis(10)).to_simple_clock();
        let (mut worker, inputs) = worker_with_inputs(Box::new(writer), 0, clock);
        inputs.dropped_event_count.store(1, Ordering::Relaxed);
        // The record is already queued when the worker first finds no resource.
        inputs.log_tx.send(queued_log("first record")).unwrap();
        let mut control_tx = Some(inputs.control_tx);
        let mut waits = 0;

        worker.serve(|receiver, _| {
            waits += 1;
            if waits == 1 {
                // The resource arrives only after the worker has seen the queued record.
                gate_open.store(true, Ordering::Relaxed);
                let resource = ControlMessage::SetResource(Resource::builder_empty().build());
                control_tx.as_ref().unwrap().send(resource).unwrap();
                return Ok(());
            }
            drop(control_tx.take());
            receiver.recv_timeout(Duration::ZERO)
        });

        // The record waited, so it has one header, for the configured empty resource.
        assert_eq!(output_text(&output), "<Resource: >\nfirst record\n");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn due_drop_warning_write_failure_is_reported_by_flush() {
        // A frozen clock keeps the next deadline fixed between the checks below.
        let control = tick::ClockControl::new();
        let clock = control.to_simple_clock();
        let (mut worker, inputs) = worker_with_inputs(Box::new(FailWriter), 0, clock.clone());
        let now = clock.instant();
        // This fixture has no concurrent producers.
        inputs.dropped_event_count.store(1, Ordering::Relaxed);
        worker.next_dropped_event_check = now;
        worker.report_dropped_events_if_due();

        assert!(worker.flush_pending().unwrap_err().contains("write failed"));
        assert_eq!(worker.next_dropped_event_check, now + DROPPED_EVENT_WARN_INTERVAL);

        // The failed report still schedules the next one; an early check keeps new losses counted.
        inputs.dropped_event_count.store(2, Ordering::Relaxed);
        worker.report_dropped_events_if_due();
        assert_eq!(inputs.dropped_event_count.load(Ordering::Relaxed), 2);
    }

    /// Queues another record for each write, as producers do under sustained logging.
    struct ReplenishingWriter {
        output: Arc<Mutex<Vec<u8>>>,
        log_tx: Sender<QueuedLog>,
        // A finite supply makes a regression fail instead of hang.
        remaining: usize,
    }

    impl Write for ReplenishingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.remaining > 0 {
                self.remaining -= 1;
                self.log_tx.send(queued_log("late record")).unwrap();
            }
            lock(&self.output).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn flush_writes_only_records_queued_before_it_started() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let (log_tx, log_rx) = unbounded();
        log_tx.send(queued_log("early record")).unwrap();
        let writer = ReplenishingWriter {
            output: Arc::clone(&output),
            log_tx,
            remaining: 100,
        };
        let mut worker = worker_with_writer(Box::new(writer), log_rx);
        worker.apply_resource(&Resource::builder_empty().build());

        worker.flush_pending().unwrap();

        assert_eq!(output_text(&output), "<Resource: >\nearly record\n");
        assert!(!worker.log_rx.is_empty());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn wake_timeout_keeps_worker_alive_until_channel_closes() {
        let (_log_tx, log_rx) = unbounded();
        let mut worker = worker_with_writer(Box::new(io::sink()), log_rx);
        let (wake_tx, wake_rx) = bounded(1);
        worker.wake_rx = wake_rx;
        worker.next_dropped_event_check = Instant::now();

        assert!(worker.wait_for_wake(&mut Receiver::recv_timeout));
        wake_tx.send(()).unwrap();
        assert!(worker.wait_for_wake(&mut Receiver::recv_timeout));
        drop(wake_tx);
        assert!(!worker.wait_for_wake(&mut Receiver::recv_timeout));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "pure safe bounded-batch backlog drain formatting loop is covered natively; other Miri tests exercise worker batching and flushing"
    )]
    fn ready_backlog_is_written_in_bounded_batches_without_waiting() {
        let control = tick::ClockControl::new();
        let stats = Arc::new(Mutex::new(WriteStats::default()));
        let (mut worker, inputs) = worker_with_inputs(
            Box::new(CountingWriter(Arc::clone(&stats))),
            DEFAULT_BUFFER_SIZE,
            control.to_simple_clock(),
        );
        worker.apply_resource(&Resource::builder_empty().build());
        for _ in 0..MAX_LOG_DRAIN_PER_TICK + 2 {
            inputs.log_tx.send(queued_log("backlog record")).unwrap();
        }
        drop(inputs.log_tx);
        // The flush deadline has already passed when the backlog arrives.
        control.advance(DEFAULT_FLUSH_INTERVAL);

        worker.serve(|_, _| panic!("already queued logs must not wait for another wake"));

        // The first batch is one record plus a bounded drain. Sustained logging
        // must not postpone the due flush, so that batch is flushed before the
        // last record is written.
        let stats = stats.lock();
        assert_eq!(stats.writes, 1);
        assert_eq!(stats.flushes, 1);
        assert_eq!(
            str::from_utf8(&stats.bytes).unwrap().matches("backlog record").count(),
            MAX_LOG_DRAIN_PER_TICK + 1
        );
    }

    #[test]
    fn records_wake_the_worker_only_while_it_waits_for_them() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let (mut worker, inputs) = batching_worker_with_inputs(
            Box::new(SharedWriter(Arc::clone(&output))),
            0,
            SimpleClock::new_frozen(),
            DEFAULT_BATCH_DELAY,
        );
        worker.apply_resource(&Resource::builder_empty().build());
        // Queues a record without the wake check of a producer.
        let log_tx = inputs.log_tx.clone();
        let mut processor = Some(inputs.into_processor());
        let mut receives = 0;

        worker.serve(|receiver, timeout| {
            receives += 1;
            let producer = processor.as_ref().unwrap();
            match receives {
                1 => {
                    // The worker checked the queue and is about to block. A record now
                    // sees the waiting flag, so its wake is queued before the worker blocks.
                    assert_eq!(timeout, DROPPED_EVENT_WARN_INTERVAL);
                    emit(producer, "first record");
                    receiver.try_recv().unwrap();
                    // That producer cleared the flag, so the next record sends no second wake.
                    emit(producer, "second record");
                    assert!(receiver.is_empty());
                    Ok(())
                }
                2 => {
                    // The batch emptied the queue, so the worker pauses, and records do not wake it.
                    assert_eq!(timeout, DEFAULT_BATCH_DELAY);
                    assert_eq!(output_text(&output), "<Resource: >\nfirst record\nsecond record\n");
                    emit(producer, "paused record");
                    assert!(receiver.is_empty());
                    receiver.recv_timeout(Duration::ZERO)
                }
                3 => {
                    // The record from the pause made the next batch, and the worker paused again.
                    assert_eq!(timeout, DEFAULT_BATCH_DELAY);
                    assert_eq!(output_text(&output), "<Resource: >\nfirst record\nsecond record\npaused record\n");
                    receiver.recv_timeout(Duration::ZERO)
                }
                4 => {
                    // No producer ends this wait, so the worker must clear its waiting flag itself.
                    assert_eq!(timeout, DROPPED_EVENT_WARN_INTERVAL);
                    log_tx.send(queued_log("unannounced record")).unwrap();
                    receiver.recv_timeout(Duration::ZERO)
                }
                5 => {
                    assert_eq!(timeout, DEFAULT_BATCH_DELAY);
                    assert_eq!(
                        output_text(&output),
                        "<Resource: >\nfirst record\nsecond record\npaused record\nunannounced record\n"
                    );
                    emit(producer, "last record");
                    assert!(receiver.is_empty(), "a pausing worker must not count as waiting");
                    drop(processor.take());
                    receiver.recv_timeout(Duration::ZERO)
                }
                _ => panic!("the worker must stop when its wake input closes"),
            }
        });
        assert_eq!(receives, 5);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "pure safe batch-size loop is covered natively; records_wake_the_worker_only_while_it_waits_for_them retains the pause and the waiting flag under Miri"
    )]
    fn the_worker_pauses_only_after_a_batch_that_empties_the_queue() {
        // A long pause ends by the next deadline, and a zero delay turns the pause off.
        for (batch_delay, expected_timeout, pauses) in [
            (DEFAULT_BATCH_DELAY, DEFAULT_BATCH_DELAY, true),
            (Duration::from_hours(1), DROPPED_EVENT_WARN_INTERVAL, true),
            (Duration::ZERO, DROPPED_EVENT_WARN_INTERVAL, false),
        ] {
            let output = Arc::new(Mutex::new(Vec::new()));
            let (mut worker, inputs) = batching_worker_with_inputs(
                Box::new(SharedWriter(Arc::clone(&output))),
                0,
                SimpleClock::new_frozen(),
                batch_delay,
            );
            worker.apply_resource(&Resource::builder_empty().build());
            // The first batch is one record and a full drain, which leaves two records queued.
            for _ in 0..MAX_LOG_DRAIN_PER_TICK + 3 {
                inputs.log_tx.send(queued_log("backlog record")).unwrap();
            }
            let mut processor = Some(inputs.into_processor());
            let mut receives = 0;

            worker.serve(|receiver, timeout| {
                receives += 1;
                // The full batch went on at once, and the second batch emptied the queue.
                assert_eq!(output_text(&output).matches("backlog record").count(), MAX_LOG_DRAIN_PER_TICK + 3);
                assert_eq!(timeout, expected_timeout);
                // Only a worker that waits, and does not pause, gets a wake for a new record.
                emit(processor.as_ref().unwrap(), "next record");
                assert_eq!(receiver.is_empty(), pauses);
                drop(processor.take());
                receiver.recv_timeout(Duration::ZERO)
            });
            assert_eq!(receives, 1);
        }
    }

    #[test]
    fn the_worker_waits_for_a_record_only_while_the_queue_is_empty() {
        let (mut worker, inputs) = worker_with_inputs(Box::new(io::sink()), 0, SimpleClock::new_frozen());
        // A producer that read the waiting flag before the worker set it sends no wake.
        inputs.log_tx.send(queued_log("unannounced record")).unwrap();
        let processor = inputs.into_processor();

        // A queued record ends the wait at once.
        assert!(worker.wait_for_record(&mut |_, _| panic!("a queued record must not wait for a wake")));
        // The worker did not wait, so the next record must not wake it.
        emit(&processor, "next record");
        assert!(worker.wake_rx.is_empty());

        // An empty queue makes the worker wait, and the next record wakes it.
        worker.log_rx.try_recv().unwrap();
        worker.log_rx.try_recv().unwrap();
        let mut waits = 0;
        assert!(worker.wait_for_record(&mut |receiver, _| {
            waits += 1;
            emit(&processor, "waking record");
            receiver.try_recv().unwrap();
            Ok(())
        }));
        assert_eq!(waits, 1);
    }

    #[test]
    fn flush_and_shutdown_requests_end_a_pause_at_once() {
        let stats = Arc::new(Mutex::new(WriteStats::default()));
        let (mut worker, inputs) = batching_worker_with_inputs(
            Box::new(CountingWriter(Arc::clone(&stats))),
            DEFAULT_BUFFER_SIZE,
            SimpleClock::new_frozen(),
            DEFAULT_BATCH_DELAY,
        );
        worker.apply_resource(&Resource::builder_empty().build());
        inputs.log_tx.send(queued_log("first record")).unwrap();
        let (flush_tx, mut flush_rx) = oneshot();
        let mut flush_tx = Some(flush_tx);
        let (shutdown_tx, _shutdown_rx) = oneshot();
        let mut shutdown_tx = Some(shutdown_tx);
        // Like `force_flush` and `shutdown`, queue a request and wake the worker.
        let request = |message| {
            inputs.control_tx.send(message).unwrap();
            inputs.wake_tx.try_send(()).unwrap();
        };
        let mut receives = 0;

        worker.serve(|receiver, timeout| {
            receives += 1;
            match receives {
                1 => {
                    assert_eq!(timeout, DEFAULT_BATCH_DELAY);
                    request(ControlMessage::Flush(flush_tx.take().unwrap()));
                    receiver.recv_timeout(timeout)
                }
                2 => {
                    // The flush ran before the worker waited again.
                    assert_eq!(flush_rx.try_recv().unwrap(), Ok(()));
                    assert_eq!(str::from_utf8(&stats.lock().bytes).unwrap(), "<Resource: >\nfirst record\n");
                    assert_eq!(timeout, DROPPED_EVENT_WARN_INTERVAL);
                    inputs.log_tx.send(queued_log("second record")).unwrap();
                    Ok(())
                }
                3 => {
                    assert_eq!(timeout, DEFAULT_BATCH_DELAY);
                    request(ControlMessage::Shutdown(shutdown_tx.take().unwrap()));
                    receiver.recv_timeout(timeout)
                }
                _ => panic!("a shutdown request must stop the worker before it waits again"),
            }
        });
        assert_eq!(receives, 3);
        assert!(worker.shutdown_ack.is_some());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn buffered_body_and_warning_write_failures_are_reported_by_flush() {
        for warning in [false, true] {
            let (log_tx, log_rx) = unbounded();
            let mut worker = worker_with_writer(Box::new(FailWriter), log_rx);
            worker.resource_header.print_once(&mut io::sink()).unwrap();
            if warning {
                worker.dropped_event_count.store(1, Ordering::Relaxed);
                worker.report_dropped_events(SystemTime::now());
            } else {
                log_tx.send(queued_log("buffered record")).unwrap();
            }

            assert!(worker.flush_pending().unwrap_err().contains("write failed"));
        }
    }

    struct FlushFailWriter;

    impl Write for FlushFailWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn flush_reports_writer_flush_failure() {
        let (_log_tx, log_rx) = unbounded();
        let mut worker = worker_with_writer(Box::new(FlushFailWriter), log_rx);

        assert!(worker.flush_pending().unwrap_err().contains("flush failed"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn drain_ready_logs_stops_at_configured_batch_size() {
        let (log_tx, log_rx) = unbounded();
        for _ in 0..=MAX_LOG_DRAIN_PER_TICK {
            log_tx.send(queued_log("hello")).unwrap();
        }

        let mut worker = worker_with_writer(Box::new(Vec::new()), log_rx);
        assert!(!worker.drain_ready_logs(MAX_LOG_DRAIN_PER_TICK));

        assert_eq!(worker.log_rx.len(), 1);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn a_batch_that_takes_the_last_record_at_the_drain_limit_empties_the_queue() {
        let (log_tx, log_rx) = unbounded();
        for _ in 0..MAX_LOG_DRAIN_PER_TICK {
            log_tx.send(queued_log("hello")).unwrap();
        }

        let mut worker = worker_with_writer(Box::new(Vec::new()), log_rx);

        // The worker then pauses, so that new records collect for one batch.
        assert!(worker.drain_ready_logs(MAX_LOG_DRAIN_PER_TICK));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn flush_pending_reports_previous_async_write_error() {
        let (log_tx, log_rx) = unbounded();
        let mut worker = worker_with_writer(Box::new(FailWriter), log_rx);

        worker.record_write_error("previous async write failed".to_owned());
        log_tx.send(queued_log("pending record")).unwrap();

        let err = worker.flush_pending().expect_err("flush should report write error");
        assert!(err.contains("previous async write failed"));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn dropped_event_warning_takes_counter_since_last_check() {
        let (_log_tx, log_rx) = unbounded();
        let dropped_event_count = Arc::new(AtomicU64::new(3));
        let mut worker = Worker::new(
            BufferedWriter::with_capacity(DEFAULT_BUFFER_SIZE, Box::new(Vec::new())),
            log_rx,
            unbounded().1,
            bounded(1).1,
            Arc::new(AtomicBool::new(false)),
            LogFormatConfig::minimal(),
            Arc::clone(&dropped_event_count),
            DEFAULT_FLUSH_INTERVAL,
            Duration::ZERO,
            SimpleClock::new_system(),
        );
        let first_check = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10);
        let second_check = first_check + std::time::Duration::from_mins(1);
        worker.last_dropped_event_check = first_check;

        assert_eq!(
            worker.take_dropped_event_warning(second_check),
            Some("dropped 3 events since 1970-01-01T00:00:10.000000000Z".to_owned())
        );
        assert_eq!(dropped_event_count.load(Ordering::Relaxed), 0);
        assert_eq!(worker.last_dropped_event_check, second_check);
        assert_eq!(worker.take_dropped_event_warning(second_check), None);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "the background writer reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn dropped_event_warning_is_written_to_log_file() {
        let (_log_tx, log_rx) = unbounded();
        let writer = Arc::new(Mutex::new(Vec::new()));
        let mut worker = Worker::new(
            BufferedWriter::with_capacity(DEFAULT_BUFFER_SIZE, Box::new(SharedWriter(Arc::clone(&writer)))),
            log_rx,
            unbounded().1,
            bounded(1).1,
            Arc::new(AtomicBool::new(false)),
            LogFormatConfig::minimal(),
            Arc::new(AtomicU64::new(0)),
            DEFAULT_FLUSH_INTERVAL,
            Duration::ZERO,
            SimpleClock::new_system(),
        );
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(70);

        worker
            .write_dropped_event_warning(now, "dropped 3 events since 1970-01-01T00:00:10.000000000Z")
            .unwrap();
        worker.flush_pending().unwrap();

        let output = String::from_utf8(writer.lock().clone()).unwrap();
        assert!(output.starts_with("<Resource: "));
        assert!(output.ends_with("[1970-01-01T00:01:10.000000000Z] WARN: dropped 3 events since 1970-01-01T00:00:10.000000000Z\n"));
    }
}
