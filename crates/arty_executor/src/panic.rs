// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::Any;
use std::convert::Infallible;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// A panic captured while executing or disposing an executor task.
pub type TaskPanicPayload = Box<dyn Any + Send + 'static>;

/// Aborts the process after consecutive payload destructor panics exhaust the retry limit.
#[cold]
#[cfg_attr(coverage_nightly, coverage(off))] // Immediately aborts the process, so in-process coverage cannot observe it.
fn abort_after_disposal_limit(panic: TaskPanicPayload) -> ! {
    // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "Immediately followed by std::process::abort(), which terminates the process without unwinding or running Drop on panic.")]
    std::mem::forget(panic);
    std::process::abort()
}

/// Drops a captured task panic without allowing its destructor to unwind.
///
/// Cancellation and result delivery sometimes discard a panic payload. A payload
/// destructor is user code and can panic. This function catches each replacement
/// payload. It aborts the process after a limited number of consecutive destructor
/// panics. The limit prevents an endless replacement chain during executor cleanup.
pub fn discard_task_panic_payload(panic: TaskPanicPayload) {
    discard_task_panic_payload_with(panic, |panic| abort_after_disposal_limit(panic));
}

/// The largest consecutive panic-payload replacement chain the executor can dispose.
const MAX_DISPOSAL_ATTEMPTS: usize = 32;

fn discard_task_panic_payload_with(mut panic: TaskPanicPayload, abort: impl FnOnce(TaskPanicPayload) -> Infallible) {
    for _ in 0..MAX_DISPOSAL_ATTEMPTS {
        match catch_unwind(AssertUnwindSafe(|| drop(panic))) {
            Ok(()) => return,
            Err(secondary) => panic = secondary,
        }
    }
    #[expect(unreachable_code, reason = "abort diverges by returning Infallible")]
    match abort(panic) {}
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn repeated_payload_disposal_requests_abort_after_exactly_32_attempts() {
        struct Repeats {
            /// Atomics keep the panic payload `Send`; all reads, writes, and drops happen on the test thread.
            attempts: Arc<AtomicUsize>,
            keep_panicking: Arc<std::sync::atomic::AtomicBool>,
        }

        impl Drop for Repeats {
            fn drop(&mut self) {
                // The independent cap stops runaway unwinds if the production disposal limit regresses.
                if self.keep_panicking.load(Ordering::Relaxed) && self.attempts.load(Ordering::Relaxed) <= MAX_DISPOSAL_ATTEMPTS {
                    self.attempts.fetch_add(1, Ordering::Relaxed);
                    std::panic::panic_any(Self {
                        attempts: Arc::clone(&self.attempts),
                        keep_panicking: Arc::clone(&self.keep_panicking),
                    });
                }
            }
        }

        let attempts = Arc::new(AtomicUsize::new(0));
        let keep_panicking = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let retained_payload = Arc::new(Mutex::new(None));
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let retained_payload = Arc::clone(&retained_payload);
            discard_task_panic_payload_with(
                Box::new(Repeats {
                    attempts: Arc::clone(&attempts),
                    keep_panicking: Arc::clone(&keep_panicking),
                }),
                move |panic| {
                    *retained_payload.lock().unwrap() = Some(panic);
                    panic!("abort requested")
                },
            );
        }));
        let requested_abort = outcome
            .as_ref()
            .is_err_and(|panic| panic.downcast_ref::<&str>() == Some(&"abort requested"));
        keep_panicking.store(false, Ordering::Relaxed);
        assert!(requested_abort);
        assert_eq!(attempts.load(Ordering::Relaxed), 32);
        drop(retained_payload.lock().unwrap().take());
    }
}
