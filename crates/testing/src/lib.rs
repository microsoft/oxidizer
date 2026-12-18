// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Test-only helper crate: its utilities are exercised opportunistically by
// other crates' tests, so per-package line coverage is not a meaningful gate
// here. Exclude the whole crate from instrumentation (mirrors the codecov.yml
// `ignore` this replaces).
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

//! An unpublished crate containing testing utilities for use within this repo.

#![allow(clippy::panic, clippy::unwrap_used, missing_docs, reason = "Test code")]

use std::ffi::OsString;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::time::Duration;
use std::{env, process, thread};

mod io;
mod macro_expansion;
mod macros;
mod metrics;
pub mod tracing_logs;
mod yielding;

pub use io::*;
pub use macro_expansion::*;
#[doc(hidden)]
pub use macros::assert_error_message_impl;
pub use metrics::*;
pub use yielding::*;

#[cfg(test)]
crate::init_tracing!();

/// If something (whatever) does not happen in a test within this time, the test will fail.
///
/// We are conservative here and allow much time - this is only to break out of infinite loops, not for any
/// situations that are actually expected.
///
/// Miri and mutation runs disable this watchdog. Miri interpretation is slow enough
/// to exceed fixed deadlines, while Gamma must report its own timeout verdict.
/// Ordinary runs use the watchdog to stop a test that makes no progress.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(10);

#[must_use]
pub fn is_mutation_testing() -> bool {
    is_mutation_testing_with(|name| env::var_os(name))
}

/// Reports whether a test watchdog must remain disabled.
///
/// Miri needs to avoid deadlines because interpretation can add about 100x overhead.
/// Mutation testing needs to let Gamma report hangs as timeout verdicts.
#[must_use]
pub fn watchdogs_disabled() -> bool {
    cfg!(miri) || is_mutation_testing()
}

fn is_mutation_testing_with(get_env: impl Fn(&str) -> Option<OsString>) -> bool {
    get_env("CARGO_GAMMA").is_some() || mutation_testing_from(|name| get_env(name).and_then(|value| value.into_string().ok()))
}

fn mutation_testing_from(environment: impl FnOnce(&str) -> Option<String>) -> bool {
    environment("MUTATION_TESTING").as_deref() == Some("1")
}

/// Executes a thread-safe function on a background thread and abandons it if
/// it does not complete before the provided timeout.
///
/// Disables the watchdog under Miri and mutation testing.
///
/// # Panics
///
/// Panics if the test panics or the test timeout is exceeded.
#[must_use]
pub fn execute_or_abandon<F, R>(f: F) -> Option<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    execute_or_abandon_with(f, watchdogs_disabled, run_background)
}

fn run_background<F, R>(f: F) -> Option<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (sender, receiver) = mpsc::channel();

    // There are multiple ways for the called function to fail:
    // 1. It fails to finish in the allowed time span.
    // 2. It panics, so the result is never sent.
    //
    // In both cases, the channel will get closed and recv_timeout
    // will signal an error saying the channel is broken.
    thread::spawn(move || {
        let result = f();
        sender.send(result).unwrap();
    });

    receiver.recv_timeout(TEST_TIMEOUT).ok()
}

fn execute_or_abandon_with<F, R>(f: F, mutation_mode: impl FnOnce() -> bool, background: impl FnOnce(F) -> Option<R>) -> Option<R>
where
    F: FnOnce() -> R,
{
    if mutation_mode() {
        // Miri cannot rely on wall-clock deadlines during interpretation. Mutation
        // testing needs hangs to reach Gamma so it can report timeout verdicts.
        return Some(f());
    }

    background(f)
}

/// Executes a function on the current thread and sets up a watchdog timer that terminates the
/// process if the target function does not complete before the provided timeout.
///
/// This is a variant of `execute_or_abandon()` that can be used with single-threaded
/// logic that does not support being moved to a background thread.
///
/// Disables the watchdog under Miri and mutation testing.
///
/// # Panics
///
/// Panics if the test panics or the test timeout is exceeded.
pub fn execute_or_terminate_process<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    execute_or_terminate_with(f, watchdogs_disabled, || {
        let (sender, receiver) = mpsc::channel();

        let watchdog = start_watchdog(receiver);

        (move || sender.send(()).unwrap(), move || join_watchdog(watchdog))
    })
}

fn start_watchdog(receiver: mpsc::Receiver<()>) -> thread::JoinHandle<()> {
    watchdog_builder()
        .spawn(move || {
            let completion = receiver.recv_timeout(TEST_TIMEOUT);
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "Completion returns unit; default_after preserves timeout handling and termination.")]
            // #[gamma::skip(call.replace_with_default, stmt.delete_call, reason = "This native watchdog thread can terminate the test process on timeout; finish_watchdog tests exercise success, disconnect and timeout through an injected termination callback.")]
            complete_watchdog(completion);
        })
        .unwrap()
}

fn complete_watchdog(completion: Result<(), mpsc::RecvTimeoutError>) {
    // #[gamma::skip(call_result.default, reason = "finish_watchdog returns unit; default_after retains the timeout decision and exit side effects.")]
    finish_watchdog(completion, |code| terminate_watchdog(code));
}

#[expect(clippy::exit, reason = "the emergency watchdog must terminate a test process that cannot continue")]
fn terminate_watchdog(code: i32) -> ! {
    process::exit(code);
}

fn watchdog_builder() -> thread::Builder {
    thread::Builder::new().name("test watchdog".to_string())
}

fn join_watchdog(watchdog: thread::JoinHandle<()>) {
    watchdog.join().unwrap();
}

/// Receives a value or waits for the test watchdog to expire.
///
/// Miri and mutation testing wait without a timeout. Miri avoids spurious
/// deadlines from interpretation overhead, while Gamma can report a hang as a
/// timeout verdict. Ordinary test runs use [`TEST_TIMEOUT`] as a last-chance guard
/// against tests that do not make progress.
///
/// # Errors
///
/// Returns [`mpsc::RecvTimeoutError::Disconnected`] if every sender disconnects.
/// Returns [`mpsc::RecvTimeoutError::Timeout`] if the ordinary watchdog expires.
pub fn recv_with_watchdog<T>(rx: &mpsc::Receiver<T>) -> Result<T, mpsc::RecvTimeoutError> {
    recv_with_watchdog_with(watchdogs_disabled, || rx.recv(), |timeout| rx.recv_timeout(timeout))
}

fn recv_with_watchdog_with<T>(
    mutation_mode: impl FnOnce() -> bool,
    receive: impl FnOnce() -> Result<T, mpsc::RecvError>,
    receive_timeout: impl FnOnce(Duration) -> Result<T, mpsc::RecvTimeoutError>,
) -> Result<T, mpsc::RecvTimeoutError> {
    if mutation_mode() {
        // Miri cannot rely on wall-clock deadlines during interpretation, and
        // Gamma must distinguish a hang from an ordinary test failure.
        return receive().map_err(|_disconnected| mpsc::RecvTimeoutError::Disconnected);
    }

    receive_timeout(TEST_TIMEOUT)
}

fn execute_or_terminate_with<F, R, S, J>(f: F, mutation_mode: impl FnOnce() -> bool, start_watchdog: impl FnOnce() -> (S, J)) -> R
where
    F: FnOnce() -> R,
    S: FnOnce(),
    J: FnOnce(),
{
    if mutation_mode() {
        // Miri cannot rely on wall-clock deadlines during interpretation. Mutation
        // testing needs hangs to reach Gamma so it can report timeout verdicts.
        return f();
    }

    let (signal, join) = start_watchdog();

    let result = catch_unwind(AssertUnwindSafe(f));

    // We signal "done" no matter whether it panics or succeeds, all we care about is timeout.
    signal();

    // We must wait for this to finish, otherwise Miri leak detection will be angry at us.
    join();

    // This will re-raise any panic if one occurred.
    result.unwrap()
}

fn finish_watchdog(completion: Result<(), mpsc::RecvTimeoutError>, terminate: impl FnOnce(i32)) {
    if completion == Ok(()) {
    } else {
        eprintln!("Test timed out, terminating process.");
        terminate(112);
    }
}

/// Standard test data generator - a repeating sequence of bytes from 0 to 255.
pub fn repeating_incrementing_bytes() -> impl Iterator<Item = u8> {
    (0..=u8::MAX).cycle()
}

/// Standard test data generator - a repeating sequence of bytes from 255 to 0.
pub fn repeating_reverse_incrementing_bytes() -> impl Iterator<Item = u8> {
    (0..=u8::MAX).rev().cycle()
}

/// Executes an async function on the Miri-compatible `futures` async task runtime,
/// blocking until it completes and enforcing a test timeout.
pub fn async_test<F, FF>(f: F)
where
    F: FnOnce() -> FF + 'static,
    FF: Future<Output = ()>,
{
    execute_or_terminate_process(|| {
        // #[gamma::skip(call_result.default, reason = "run_async_test returns unit; default_after still constructs and polls the supplied future.")]
        run_async_test(f);
    });
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::is_mutation_testing_with;

    #[test]
    #[serial_test::serial]
    fn mutation_testing_recognizes_gamma_and_legacy_opt_in() {
        for (legacy, gamma, expected) in [
            (None, None, false),
            (Some("0"), None, false),
            (Some("1"), None, true),
            (None, Some("1"), true),
            (Some("0"), Some(""), true),
        ] {
            let actual = is_mutation_testing_with(|name| {
                let value = match name {
                    "MUTATION_TESTING" => legacy,
                    "CARGO_GAMMA" => gamma,
                    _ => panic!("unexpected environment variable: {name}"),
                };
                value.map(OsString::from)
            });
            assert_eq!(actual, expected, "MUTATION_TESTING={legacy:?}, CARGO_GAMMA={gamma:?}");
        }
    }
}

fn run_async_test<F, FF>(f: F)
where
    F: FnOnce() -> FF,
    FF: Future<Output = ()>,
{
    ::futures::executor::block_on(f());
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod harness_tests {
    #[test]
    #[serial_test::serial]
    fn public_execution_wrappers_return_the_callback_result() {
        assert_eq!(super::execute_or_abandon(|| 79), Some(79));
        assert_eq!(super::execute_or_terminate_process(|| 83), 83);
    }

    #[test]
    #[serial_test::serial]
    fn public_receive_wrapper_delivers_an_available_value() {
        let (sender, receiver) = mpsc::channel();
        sender.send(43).unwrap();
        assert_eq!(super::recv_with_watchdog(&receiver), Ok(43));
    }

    #[test]
    #[serial_test::serial]
    fn mutation_receive_waits_without_selecting_the_timed_path() {
        let timed = Cell::new(false);
        let result = recv_with_watchdog_with(
            || true,
            || Ok(41),
            |_| {
                timed.set(true);
                Err(mpsc::RecvTimeoutError::Timeout)
            },
        );
        assert_eq!(result, Ok(41));
        assert!(!timed.get());
    }

    #[test]
    #[serial_test::serial]
    fn mutation_mode_runs_the_callback_on_the_calling_thread_without_a_watchdog() {
        let owner = std::thread::current().id();
        let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = std::sync::Arc::clone(&runs);
        assert_eq!(
            super::execute_or_abandon_with(
                move || {
                    assert_eq!(std::thread::current().id(), owner);
                    observed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    79
                },
                || true,
                |_| panic!("mutation mode must not enter the background path"),
            ),
            Some(79)
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    #[serial_test::serial]
    fn native_watchdog_join_observes_an_actual_thread_failure_instead_of_detaching_it() {
        let watchdog = std::thread::spawn(|| panic!("round2 controlled watchdog failure"));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::join_watchdog(watchdog)));
        _ = result.unwrap_err();
    }

    #[test]
    #[serial_test::serial]
    fn native_abandon_wrapper_spawns_and_delivers_the_actual_thread_result() {
        let owner = std::thread::current().id();
        let (sent, received) = std::sync::mpsc::channel();
        let result = super::execute_or_abandon_with(
            move || {
                let executing = std::thread::current().id();
                sent.send(executing).unwrap();
                (executing, 47)
            },
            || false,
            run_background,
        );
        let executing = received.try_recv().unwrap();
        assert_ne!(executing, owner);
        assert_eq!(result, Some((executing, 47)));
    }

    use std::cell::{Cell, RefCell};
    use std::task::Poll;

    use super::*;

    #[test]
    #[serial_test::serial]
    fn abandon_decision_runs_exactly_one_foreground_or_background_path() {
        for mutation_mode in [false, true] {
            let runs = Cell::new(0);
            let background = Cell::new(0);
            let result = execute_or_abandon_with(
                || {
                    runs.set(runs.get() + 1);
                    37
                },
                || mutation_mode,
                |f| {
                    background.set(background.get() + 1);
                    Some(f())
                },
            );
            assert_eq!(result, Some(37));
            assert_eq!(runs.get(), 1);
            assert_eq!(background.get(), usize::from(!mutation_mode));
        }
    }

    #[test]
    #[serial_test::serial]
    fn watchdog_orchestration_signals_then_joins_after_success_or_panic() {
        assert!(format!("{:?}", watchdog_builder()).contains("test watchdog"));
        for mutation_mode in [false, true] {
            for panics in [false, true] {
                let operations = RefCell::new(Vec::new());
                let result = catch_unwind(AssertUnwindSafe(|| {
                    execute_or_terminate_with(
                        || {
                            operations.borrow_mut().push("run");
                            assert!(!panics, "round2 task panic");
                            41
                        },
                        || mutation_mode,
                        || {
                            operations.borrow_mut().push("start");
                            (|| operations.borrow_mut().push("signal"), || operations.borrow_mut().push("join"))
                        },
                    )
                }));
                if panics {
                    let panic = result.unwrap_err();
                    if mutation_mode {
                        assert_eq!(panic.downcast_ref::<&str>(), Some(&"round2 task panic"));
                    } else {
                        assert_eq!(
                            panic.downcast_ref::<String>().unwrap(),
                            "called `Result::unwrap()` on an `Err` value: Any { .. }"
                        );
                    }
                } else {
                    assert_eq!(result.unwrap(), 41);
                }
                assert_eq!(
                    operations.into_inner(),
                    if mutation_mode {
                        vec!["run"]
                    } else {
                        vec!["start", "run", "signal", "join"]
                    }
                );
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn mutation_mode_parses_only_one_from_the_exact_named_variable() {
        for value in [None, Some(""), Some("0"), Some("1"), Some("xyzzy"), Some(" 1"), Some("1 ")] {
            assert_eq!(
                mutation_testing_from(|name| {
                    assert_eq!(name, "MUTATION_TESTING");
                    value.map(str::to_owned)
                }),
                value == Some("1")
            );
        }
    }

    #[test]
    #[serial_test::serial]
    fn watchdog_terminates_only_unsuccessful_completion_with_the_exact_code() {
        for completion in [
            Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected),
        ] {
            let code = Cell::new(None);
            finish_watchdog(completion, |value| {
                assert!(code.replace(Some(value)).is_none());
            });
            assert_eq!(code.get(), if completion.is_ok() { None } else { Some(112) });
        }
    }

    #[test]
    #[serial_test::serial]
    fn ordinary_receive_uses_the_standard_watchdog_timeout() {
        let untimed = Cell::new(false);
        let result = recv_with_watchdog_with::<()>(
            || false,
            || {
                untimed.set(true);
                Err(mpsc::RecvError)
            },
            |timeout| {
                assert_eq!(timeout, TEST_TIMEOUT);
                Err(mpsc::RecvTimeoutError::Timeout)
            },
        );
        assert_eq!(result, Err(mpsc::RecvTimeoutError::Timeout));
        assert!(!untimed.get());
    }

    #[test]
    #[serial_test::serial]
    fn mutation_receive_maps_sender_disconnect_to_disconnected() {
        let result = recv_with_watchdog_with::<()>(
            || true,
            || Err(mpsc::RecvError),
            |_| panic!("mutation mode must not use the timed receive"),
        );
        assert_eq!(result, Err(mpsc::RecvTimeoutError::Disconnected));
    }

    #[test]
    #[serial_test::serial]
    fn async_execution_constructs_and_polls_through_pending_to_completion() {
        let constructed = Cell::new(false);
        let polls = Cell::new(0);
        let result = Cell::new(0);
        run_async_test(|| {
            constructed.set(true);
            futures::future::poll_fn(|cx| {
                let count = polls.get() + 1;
                polls.set(count);
                if count == 1 {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    result.set(37);
                    Poll::Ready(())
                }
            })
        });
        assert!(constructed.get());
        assert_eq!(polls.get(), 2);
        assert_eq!(result.get(), 37);
    }
}
