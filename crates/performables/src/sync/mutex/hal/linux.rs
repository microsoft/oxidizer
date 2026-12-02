// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::atomic::AtomicU32;
use std::time::Duration;

#[cfg(test)]
use crate::sync::effects::record_wake_dispatch;

pub(super) type AtomicLockWord = AtomicU32;
pub(super) type LockWord = u32;

// These wait queues never cross process boundaries.
const WAIT_PRIVATE: libc::c_int = libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG;
const WAKE_PRIVATE: libc::c_int = libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG;

#[cfg(test)]
type TestWait = fn(&AtomicU32, u32, Option<&libc::timespec>) -> bool;
#[cfg(test)]
type TestWake = fn(&AtomicU32, libc::c_int) -> libc::c_long;

#[cfg(test)]
thread_local! {
    static TEST_FUTEX_WAIT: std::cell::Cell<Option<TestWait>> = const { std::cell::Cell::new(None) };
    static TEST_FUTEX_WAKE: std::cell::Cell<Option<TestWake>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn with_test_wait(wait: TestWait, run: impl FnOnce()) {
    struct Reset(Option<TestWait>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_FUTEX_WAIT.set(self.0);
        }
    }
    let _reset = Reset(TEST_FUTEX_WAIT.replace(Some(wait)));
    run();
}

pub(super) fn wait_lock(state: &AtomicLockWord, expected: LockWord) {
    // #[gamma::skip(call_result.default, reason = "default_after still parks on the word and wait_lock discards the timeout result")]
    wait_condition(state, expected, None);
}

pub(super) fn wake_lock(state: &AtomicLockWord) {
    #[cfg(test)]
    record_wake_dispatch();
    wake(state, 1);
}

pub(super) fn wait_condition(state: &AtomicU32, expected: u32, timeout: Option<Duration>) -> bool {
    let timeout = timeout.map(|duration| libc::timespec {
        tv_sec: duration.as_secs().try_into().unwrap_or(libc::time_t::MAX),
        // Duration's subsecond value fits a signed 32-bit integer.
        tv_nsec: libc::c_long::from(duration.subsec_nanos().cast_signed()),
    });
    #[cfg(test)]
    if let Some(wait) = TEST_FUTEX_WAIT.get() {
        return wait(state, expected, timeout.as_ref());
    }

    // SAFETY: AtomicU32 supplies an aligned live word, and the optional relative
    // timeout remains alive. FUTEX_WAIT compares and parks atomically.
    let result = unsafe {
        libc::syscall(
            libc::SYS_futex,
            state.as_ptr(),
            WAIT_PRIVATE,
            expected,
            timeout.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
        )
    };
    wait_result(result, std::io::Error::last_os_error)
}

fn wait_result(result: libc::c_long, last_error: impl FnOnce() -> std::io::Error) -> bool {
    if result == 0 {
        return false;
    }
    let error = last_error();
    match error.raw_os_error() {
        Some(libc::EAGAIN | libc::EINTR) => false,
        Some(libc::ETIMEDOUT) => true,
        _ => super::failed("condition address wait", &error),
    }
}

pub(super) fn wake_condition_one(state: &AtomicU32) {
    wake(state, 1);
}

pub(super) fn wake_condition_all(state: &AtomicU32) {
    #[cfg(test)]
    record_wake_dispatch();
    wake(state, libc::c_int::MAX);
}

fn wake(state: &AtomicU32, count: libc::c_int) {
    // SAFETY: the aligned word remains live; wake only inspects its wait queue.
    let dispatch = || unsafe { libc::syscall(libc::SYS_futex, state.as_ptr(), WAKE_PRIVATE, count) };
    #[cfg(test)]
    let result = TEST_FUTEX_WAKE.get().map_or_else(dispatch, |wake| wake(state, count));
    #[cfg(not(test))]
    let result = dispatch();
    wake_result(result, std::io::Error::last_os_error);
}

fn wake_result(result: libc::c_long, last_error: impl FnOnce() -> std::io::Error) {
    if result == -1 {
        super::failed("address wake", &last_error());
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::Ordering;

    use super::*;

    #[test]
    fn condition_wait_passes_the_expected_word_and_relative_timeout() {
        thread_local! {
            static CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        fn inspect_wait(state: &AtomicU32, expected: u32, timeout: Option<&libc::timespec>) -> bool {
            assert_eq!(state.load(Ordering::Relaxed), 19);
            assert_eq!(expected, 7);
            CALLS.set(CALLS.get() + 1);
            if let Some(timeout) = timeout {
                assert_eq!((timeout.tv_sec, timeout.tv_nsec), (2, 43));
                true
            } else {
                false
            }
        }

        let state = AtomicU32::new(19);
        with_test_wait(inspect_wait, || {
            assert!(wait_condition(&state, 7, Some(Duration::new(2, 43))));
            super::super::wait_on_address(&state, 7);
            wait_lock(&state, 7);
        });
        assert_eq!(CALLS.take(), 3);
    }

    #[test]
    fn condition_wakes_one_or_all_waiters_as_requested() {
        thread_local! {
            static COUNTS: RefCell<Vec<libc::c_int>> = const { RefCell::new(Vec::new()) };
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_FUTEX_WAKE.set(None);
            }
        }
        let _reset = Reset;
        TEST_FUTEX_WAKE.set(Some(|state, count| {
            assert_eq!(state.load(Ordering::Relaxed), 19);
            COUNTS.with_borrow_mut(|counts| counts.push(count));
            0
        }));

        let state = AtomicU32::new(19);
        wake_lock(&state);
        wake_condition_one(&state);
        wake_condition_all(&state);

        assert_eq!(COUNTS.take(), [1, 1, libc::c_int::MAX]);
    }

    #[test]
    fn native_wake_dispatch_failure_cannot_be_ignored() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_FUTEX_WAKE.set(None);
            }
        }
        let _reset = Reset;
        TEST_FUTEX_WAKE.set(Some(|_, _| -1));
        let error = std::panic::catch_unwind(|| wake_condition_one(&AtomicU32::new(19))).unwrap_err();
        assert!(error.downcast_ref::<String>().unwrap().starts_with("address wake failed:"));
    }

    #[test]
    fn wait_statuses_distinguish_retryable_wakes_and_timeout() {
        assert_eq!(
            (
                wait_result(0, || panic!("successful wait must not read errno")),
                wait_result(-1, || std::io::Error::from_raw_os_error(libc::EAGAIN)),
                wait_result(-1, || std::io::Error::from_raw_os_error(libc::EINTR)),
                wait_result(-1, || std::io::Error::from_raw_os_error(libc::ETIMEDOUT)),
            ),
            (false, false, false, true)
        );
    }

    #[test]
    #[should_panic(expected = "condition address wait failed:")]
    fn unexpected_wait_error_is_not_swallowed() {
        wait_result(-1, || std::io::Error::other("unexpected kernel failure"));
    }

    #[test]
    fn successful_wake_does_not_read_errno() {
        wake_result(0, || panic!("successful wake must not read errno"));
    }

    #[test]
    #[should_panic(expected = "address wake failed:")]
    fn unexpected_wake_error_is_not_swallowed() {
        wake_result(-1, || std::io::Error::other("unexpected kernel failure"));
    }
}
