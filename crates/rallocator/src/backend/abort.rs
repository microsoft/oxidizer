// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Private test utility builds write this line before they abort.
#[cfg(feature = "private-test-util")]
const ABORT_MARKER: &[u8] = b"rallocator test build: abort() reached\n";

pub(crate) fn abort() -> ! {
    #[cfg(feature = "private-test-util")]
    write_abort_marker();
    #[cfg(all(any(test, feature = "private-test-util"), coverage_nightly))]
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

#[cfg(feature = "private-test-util")]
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
#[cfg(feature = "private-test-util")]
pub(crate) fn ended_through_abort(succeeded: bool, stderr: &[u8]) -> bool {
    !succeeded && stderr.windows(ABORT_MARKER.len()).any(|bytes| bytes == ABORT_MARKER)
}

#[cfg(all(test, feature = "private-test-util"))]
mod tests {
    use super::*;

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
}
