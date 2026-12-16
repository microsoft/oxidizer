// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! [`LogProcessor`] implementation that forwards records to the background
//! writer thread via a bounded channel.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use opentelemetry::InstrumentationScope;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
use opentelemetry_sdk::logs::{LogProcessor, SdkLogRecord};
use performables::Error as ChannelError;
use performables::arc::Arc;
use performables::sync::channel::{Sender, oneshot};
use performables::sync::mutex::Mutex;

use crate::messages::{ControlMessage, QueuedLog};

pub(super) const DROPPED_EVENT_WARN_INTERVAL: Duration = Duration::from_mins(1);

/// Frontend for the background writer thread, implementing `LogProcessor`.
#[derive(Debug, Clone)]
pub(super) struct BackgroundLogProcessor {
    pub(super) inner: Arc<BackgroundWriterInner>,
}

impl LogProcessor for BackgroundLogProcessor {
    fn emit(&self, data: &mut SdkLogRecord, instrumentation: &InstrumentationScope) {
        if self.inner.is_shutdown.load(Ordering::Acquire) {
            return;
        }

        let payload = QueuedLog {
            record: data.clone(),
            scope: instrumentation.clone(),
        };

        // Drop newest on full / disconnected — never block the caller.
        if self.inner.log_tx.try_send(payload).is_ok() {
            if self.inner.log_tx.is_full() {
                // A full queue ends a pause of the worker, so that it makes room before records drop.
                self.inner.wake_worker();
            } else {
                self.inner.wake_waiting_worker();
            }
        } else {
            self.inner.dropped_event_count.fetch_add(1, Ordering::Relaxed);
            // A full queue ends a pause of the worker, so that it makes room at once.
            self.inner.wake_worker();
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        if self.inner.is_shutdown.load(Ordering::Acquire) {
            return Ok(());
        }

        let (ack_tx, ack_rx) = oneshot();
        self.inner
            .send_control(ControlMessage::Flush(ack_tx))
            .map_err(|e| OTelSdkError::InternalFailure(format!("flush send failed: {e}")))?;

        flush_ack_result(ack_rx.recv_timeout(self.inner.flush_ack_timeout))
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        let started = Instant::now();
        if self.inner.is_shutdown.swap(true, Ordering::AcqRel) {
            return Ok(());
        }

        let (ack_tx, ack_rx) = oneshot();
        let sent = self.inner.send_control(ControlMessage::Shutdown(ack_tx)).is_ok();

        let (handle, worker_poisoned) = match self.inner.worker.lock_result() {
            Ok(mut worker) => (worker.take(), false),
            Err(error) => {
                let mut worker = error.into_inner();
                (worker.take(), true)
            }
        };

        let ack = ack_rx.recv_timeout(timeout.saturating_sub(started.elapsed()));
        if ack.as_ref().is_err_and(ChannelError::is_timeout) {
            // Dropping the handle detaches it; do not block past the deadline.
            return Err(OTelSdkError::Timeout(timeout));
        }
        if let Some(handle) = handle {
            let result = handle
                .join()
                .map_err(|e| OTelSdkError::InternalFailure(format!("writer thread panicked during shutdown: {e:?}")))?;
            result.map_err(OTelSdkError::InternalFailure)?;
        }

        if worker_poisoned {
            return Err(OTelSdkError::InternalFailure("worker mutex poisoned during shutdown".to_owned()));
        }

        if !sent {
            return Err(OTelSdkError::InternalFailure(
                "writer thread stopped before shutdown completed".to_owned(),
            ));
        }
        flush_ack_result(ack)
    }

    fn set_resource(&mut self, resource: &Resource) {
        // The worker reads no record before this resource arrives, so the call does not wait.
        let _ = self.inner.send_control(ControlMessage::SetResource(resource.clone()));
    }
}

fn flush_ack_result(result: Result<Result<(), String>, ChannelError>) -> OTelSdkResult {
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(OTelSdkError::InternalFailure(err)),
        Err(error) if error.is_timeout() => Err(OTelSdkError::InternalFailure(
            "force_flush timed out waiting for writer thread ACK".to_owned(),
        )),
        Err(error) => {
            debug_assert!(error.is_closed());
            Err(OTelSdkError::InternalFailure(
                "writer thread stopped before flush completed".to_owned(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::thread;

    use performables::sync::channel::{Receiver, bounded, unbounded};

    use super::*;

    /// Receivers of a worker that never answers requests.
    struct UnresponsiveWorker {
        records: Receiver<QueuedLog>,
        requests: Receiver<ControlMessage>,
        wakes: Receiver<()>,
    }

    /// The record queue of the worker holds `queue_capacity` records.
    fn processor_with_unresponsive_worker(
        queue_capacity: usize,
        flush_ack_timeout: Duration,
    ) -> (BackgroundLogProcessor, UnresponsiveWorker) {
        let (log_tx, log_rx) = bounded(queue_capacity);
        let (control_tx, control_rx) = unbounded();
        let (wake_tx, wake_rx) = bounded(1);
        let inner = Arc::new(BackgroundWriterInner {
            log_tx,
            control_tx,
            wake_tx,
            worker_waiting: Arc::new(AtomicBool::new(false)),
            flush_ack_timeout,
            is_shutdown: AtomicBool::new(false),
            worker: Mutex::new(None),
            dropped_event_count: Arc::new(AtomicU64::new(0)),
        });
        let worker = UnresponsiveWorker {
            records: log_rx,
            requests: control_rx,
            wakes: wake_rx,
        };

        (BackgroundLogProcessor { inner }, worker)
    }

    /// The worker inputs are closed, as after the worker stopped.
    fn processor_without_worker(flush_ack_timeout: Duration) -> BackgroundLogProcessor {
        processor_with_unresponsive_worker(1, flush_ack_timeout).0
    }

    fn emit_record(processor: &BackgroundLogProcessor) {
        use opentelemetry::logs::{Logger as _, LoggerProvider as _};
        use opentelemetry_sdk::logs::SdkLoggerProvider;

        let mut record = SdkLoggerProvider::builder().build().logger("test").create_log_record();
        processor.emit(&mut record, &InstrumentationScope::builder("test").build());
    }

    #[test]
    fn records_wake_the_worker_only_while_it_waits() {
        let (processor, worker) = processor_with_unresponsive_worker(2, Duration::ZERO);

        // A busy or pausing worker reads the queue again without a wake.
        emit_record(&processor);
        assert!(worker.wakes.is_empty());
        worker.records.try_recv().unwrap();

        // Only the first record for a waiting worker wakes it.
        processor.inner.worker_waiting.store(true, Ordering::Relaxed);
        emit_record(&processor);
        worker.wakes.try_recv().unwrap();
        worker.records.try_recv().unwrap();
        emit_record(&processor);
        assert!(worker.wakes.is_empty());
    }

    #[test]
    fn records_that_fill_the_queue_or_find_it_full_wake_the_worker() {
        let (processor, worker) = processor_with_unresponsive_worker(1, Duration::ZERO);

        // The worker does not wait, but a full queue must end a pause of the worker.
        emit_record(&processor);
        worker.wakes.try_recv().unwrap();
        emit_record(&processor);
        worker.wakes.try_recv().unwrap();

        // No concurrent worker uses the counter in this fixture.
        assert_eq!(processor.inner.dropped_event_count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn unanswered_requests_wake_the_worker_and_time_out() {
        let (processor, worker) = processor_with_unresponsive_worker(1, Duration::ZERO);

        let error = processor.force_flush().unwrap_err();

        assert!(matches!(error, OTelSdkError::InternalFailure(message) if message.contains("timed out")));
        assert!(matches!(worker.requests.try_recv(), Ok(ControlMessage::Flush(_))));
        worker.wakes.try_recv().unwrap();

        let error = processor.shutdown_with_timeout(Duration::ZERO).unwrap_err();

        // An expired shutdown wait reports the caller's timeout, not a worker failure.
        assert!(matches!(error, OTelSdkError::Timeout(timeout) if timeout.is_zero()));
        assert!(matches!(worker.requests.try_recv(), Ok(ControlMessage::Shutdown(_))));
        worker.wakes.try_recv().unwrap();
    }

    #[test]
    fn flush_ack_timeout_result_returns_error() {
        let (_sender, receiver) = oneshot::<Result<(), String>>();
        let err = flush_ack_result(receiver.recv_timeout(Duration::ZERO)).expect_err("flush should fail");

        match err {
            OTelSdkError::InternalFailure(message) => {
                assert!(message.contains("timed out"));
            }
            other => panic!("expected timeout InternalFailure, got {other:?}"),
        }
    }

    #[test]
    fn flush_ack_preserves_writer_failure_and_detects_disconnection() {
        let error = flush_ack_result(Ok(Err("disk full".to_owned()))).unwrap_err();
        assert!(matches!(error, OTelSdkError::InternalFailure(message) if message.contains("disk full")));

        let (sender, receiver) = oneshot::<Result<(), String>>();
        drop(sender);
        let error = flush_ack_result(receiver.recv()).unwrap_err();
        assert!(matches!(error, OTelSdkError::InternalFailure(message) if message.contains("stopped")));
    }

    #[test]
    fn disconnected_writer_drops_records_and_rejects_flush() {
        use opentelemetry::logs::{LogRecord as _, Logger as _, LoggerProvider as _};
        use opentelemetry_sdk::logs::SdkLoggerProvider;

        let processor = processor_without_worker(Duration::ZERO);
        let provider = SdkLoggerProvider::builder()
            .with_resource(Resource::builder_empty().build())
            .build();
        let logger = provider.logger("disconnected-writer");
        let mut record = logger.create_log_record();
        record.set_body("discarded".into());
        processor.emit(&mut record, &InstrumentationScope::builder("test").build());
        // No concurrent worker uses the counter in this fixture.
        assert_eq!(processor.inner.dropped_event_count.load(Ordering::Relaxed), 1);
        assert!(processor.force_flush().is_err());

        let error = processor.shutdown().unwrap_err();
        assert!(matches!(error, OTelSdkError::InternalFailure(message) if message.contains("stopped before shutdown completed")));
        processor.shutdown().unwrap();
        processor.force_flush().unwrap();
        processor.emit(&mut record, &InstrumentationScope::builder("test").build());
        assert_eq!(processor.inner.dropped_event_count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn shutdown_reports_worker_panic_after_joining() {
        let processor = processor_without_worker(Duration::ZERO);
        *processor.inner.worker.lock() = Some(thread::spawn(|| panic!("writer failed")));

        let error = processor.shutdown().unwrap_err();

        assert!(matches!(error, OTelSdkError::InternalFailure(message) if message.contains("panicked")));
        assert!(processor.inner.worker.lock().is_none());
    }

    #[test]
    fn shutdown_returns_error_when_worker_mutex_is_poisoned() {
        let processor = processor_without_worker(Duration::from_secs(5));

        let inner = Arc::clone(&processor.inner);
        let _ = catch_unwind(AssertUnwindSafe(move || {
            let _guard = inner.worker.lock();
            panic!("poison worker mutex");
        }));

        let error = processor.shutdown().expect_err("shutdown should report poisoned worker mutex");

        match error {
            OTelSdkError::InternalFailure(message) => {
                assert!(message.contains("poisoned"));
            }
            other => panic!("expected poison InternalFailure, got {other:?}"),
        }
    }
}

#[derive(Debug)]
pub(super) struct BackgroundWriterInner {
    pub(super) log_tx: Sender<QueuedLog>,
    pub(super) control_tx: Sender<ControlMessage>,
    pub(super) wake_tx: Sender<()>,
    /// Set while the worker waits for records, so that the next record wakes it.
    pub(super) worker_waiting: Arc<AtomicBool>,
    pub(super) flush_ack_timeout: Duration,
    pub(super) is_shutdown: AtomicBool,
    pub(super) worker: Mutex<Option<JoinHandle<Result<(), String>>>>,
    pub(super) dropped_event_count: Arc<AtomicU64>,
}

impl BackgroundWriterInner {
    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "Mutant 28a04dd84e88 drops control requests, so cold runs hang in tests that stop a real worker before disconnected_writer_drops_records_and_rejects_flush detects it.")]
    fn send_control(&self, message: ControlMessage) -> Result<(), ChannelError<ControlMessage>> {
        self.control_tx.send(message)?;
        self.wake_worker();
        Ok(())
    }

    /// Wakes the worker if it waits for records.
    ///
    /// A busy or pausing worker reads the queue again without a wake. So most
    /// records skip the wake, and with it the system calls that wake a thread.
    fn wake_waiting_worker(&self) {
        // Pairs with the fence in `Worker::wait_for_record`. Either the worker sees the
        // record that this thread queued, or this thread sees that the worker waits.
        // #[gamma::skip(stmt.delete_call, reason = "The fence orders the queued record against the waiting flag that the worker sets at the same time. Only a concurrency model checker can observe a missing fence.")]
        fence(Ordering::SeqCst);
        // The load skips the write while the worker does not wait. The swap lets
        // only one producer wake the worker. The fences and the wake channel order
        // everything else, so the flag needs no stronger ordering.
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "The load only saves the write of the swap while the worker does not wait. The swap alone wakes the same worker.")]
        if self.worker_waiting.load(Ordering::Relaxed) && self.worker_waiting.swap(false, Ordering::Relaxed) {
            self.wake_worker();
        }
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "The mutant never wakes the worker, so cold runs stall in tests that wait for a real worker before unanswered_requests_wake_the_worker_and_time_out detects it.")]
    fn wake_worker(&self) {
        let _ = self.wake_tx.try_send(());
    }
}
