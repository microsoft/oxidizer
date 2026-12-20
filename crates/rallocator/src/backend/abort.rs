// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Private test utility builds write this line before they abort.
#[cfg(test)]
const ABORT_MARKER: &[u8] = b"rallocator test build: abort() reached\n";

pub(crate) fn abort() -> ! {
    #[cfg(test)]
    write_abort_marker();
    #[cfg(all(test, coverage_nightly))]
    {
        unsafe extern "C" {
            fn __llvm_profile_write_file() -> std::ffi::c_int;
        }
        // Abort does not run the coverage runtime's normal exit handler.
        // SAFETY: Instrumented test binaries link this runtime entrypoint;
        // fatal-path subprocesses call it synchronously before genuine termination.
        let _profile_status = unsafe { __llvm_profile_write_file() };
    }
    std::process::abort()
}

#[inline]
pub(crate) fn require(success: bool) {
    if !success {
        abort();
    }
}

#[cfg(test)]
fn write_abort_marker() {
    // The test harness captures `eprintln!` output, and an abort discards it.
    // A failed write omits the marker, so the oracle fails instead of passing.
    let _marker_status = std::io::Write::write_all(&mut std::io::stderr(), ABORT_MARKER);
}

/// Returns whether a child process ended through [`abort`].
///
/// The child must fail and print [`ABORT_MARKER`]. Its exit status is not
/// compared with that of a genuine abort: crash reporters on Windows build
/// machines can replace the fast-fail status `0xC0000409` with `0xDEAD`.
#[cfg(test)]
pub(crate) fn ended_through_abort(succeeded: bool, stderr: &[u8]) -> bool {
    !succeeded && stderr.windows(ABORT_MARKER.len()).any(|bytes| bytes == ABORT_MARKER)
}

/// Asserts that `action` ends the process through [`abort`].
///
/// The named test reruns itself as a child process that performs `action`.
/// [`ended_through_abort`] then checks how the child ended.
#[cfg(test)]
pub(crate) fn assert_aborts<R>(name: &str, action: impl FnOnce() -> R) {
    const CASE: &str = "RALLOCATOR_ABORT_CASE";
    if std::env::var_os(CASE).as_deref() == Some(std::ffi::OsStr::new(name)) {
        #[cfg(target_os = "windows")]
        crate::backend::snmalloc::disable_test_crash_reporting();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // SAFETY: RLIMIT_CORE accepts this live limits structure; only this subprocess is changed.
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_CORE, &raw const limit) }, 0);
        }
        action();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env(CASE, name)
        .output()
        .unwrap();
    assert!(
        ended_through_abort(output.status.success(), &output.stderr),
        "fatal path must end the process through abort()\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subprocess_oracle_rejects_normal_return() {
        let outcome = std::panic::catch_unwind(|| assert_aborts("backend::abort::tests::subprocess_oracle_rejects_normal_return", || {}));
        if std::env::var_os("RALLOCATOR_ABORT_CASE").is_some() {
            assert!(outcome.is_ok());
        } else {
            assert!(outcome.is_err());
        }
    }

    #[test]
    fn subprocess_oracle_accepts_genuine_abort() {
        assert_aborts("backend::abort::tests::subprocess_oracle_accepts_genuine_abort", abort);
        require(true);
    }

    #[test]
    fn oracle_accepts_failure_with_marker() {
        // Any failed status counts: a crash reporter can end an aborting child with 0xDEAD.
        // Output written before the marker, such as a panic message, must not hide it.
        let stderr = [
            b"thread 'main' panicked at src/lib.rs:1:1:\nunwind a combining action\n".as_slice(),
            ABORT_MARKER,
        ]
        .concat();
        assert!(ended_through_abort(false, &stderr));
    }

    #[test]
    fn oracle_rejects_failure_without_marker() {
        // A panic that unwinds instead of aborting fails the child without the marker.
        assert!(!ended_through_abort(
            false,
            b"thread 'main' panicked at src/lib.rs:1:1:\nunwind instead of aborting\n"
        ));
    }

    #[test]
    fn oracle_rejects_successful_exit_with_marker() {
        assert!(!ended_through_abort(true, ABORT_MARKER));
    }

    #[test]
    fn fatal_invariant_terminates_the_process() {
        assert_aborts("backend::abort::tests::fatal_invariant_terminates_the_process", || require(false));
    }

    #[test]
    fn poisoned_publication_copy_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::poisoned_publication_copy_terminates_the_process",
            crate::backend::snmalloc::fatal_poisoned_publication_copy,
        );
    }

    #[test]
    fn poisoned_publisher_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::poisoned_publisher_terminates_the_process",
            crate::backend::snmalloc::fatal_poisoned_publisher,
        );
    }

    #[test]
    fn generation_overflow_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::generation_overflow_terminates_the_process",
            crate::backend::snmalloc::fatal_generation_overflow,
        );
    }

    #[test]
    fn poisoned_pool_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::poisoned_pool_terminates_the_process",
            crate::backend::snmalloc::fatal_poisoned_pool,
        );
    }

    #[test]
    fn unwinding_combining_action_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::unwinding_combining_action_terminates_the_process",
            crate::backend::snmalloc::fatal_unwinding_action,
        );
    }

    #[test]
    fn consumed_combining_action_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::consumed_combining_action_terminates_the_process",
            crate::backend::snmalloc::fatal_consumed_action,
        );
    }

    #[test]
    fn missing_range_initialization_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::missing_range_initialization_terminates_the_process",
            crate::backend::snmalloc::fatal_missing_initialization,
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unexpected_linux_wake_error_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::unexpected_linux_wake_error_terminates_the_process",
            crate::backend::snmalloc::fatal_linux_unexpected_wake_error,
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unexpected_linux_wait_error_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::unexpected_linux_wait_error_terminates_the_process",
            crate::backend::snmalloc::fatal_linux_unexpected_wait_error,
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn timed_out_macos_wait_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::timed_out_macos_wait_terminates_the_process",
            crate::backend::snmalloc::fatal_macos_timed_out_wait,
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unexpected_macos_wait_error_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::unexpected_macos_wait_error_terminates_the_process",
            crate::backend::snmalloc::fatal_macos_unexpected_wait_error,
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unexpected_macos_wake_error_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::unexpected_macos_wake_error_terminates_the_process",
            crate::backend::snmalloc::fatal_macos_unexpected_wake_error,
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn missing_macos_wake_errno_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::missing_macos_wake_errno_terminates_the_process",
            crate::backend::snmalloc::fatal_macos_missing_wake_errno,
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn null_macos_wake_address_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::null_macos_wake_address_terminates_the_process",
            crate::backend::snmalloc::fatal_macos_null_wake_address,
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn misaligned_macos_wake_address_terminates_the_process() {
        assert_aborts(
            "backend::abort::tests::misaligned_macos_wake_address_terminates_the_process",
            crate::backend::snmalloc::fatal_macos_misaligned_wake_address,
        );
    }
}
