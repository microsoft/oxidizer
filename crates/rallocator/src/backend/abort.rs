// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Test builds write this line to stderr just before they abort.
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

/// Asserts that `action` ends the process through [`abort`].
///
/// The named test reruns itself as a child process that performs `action`.
/// The child must fail and print [`ABORT_MARKER`]. Its exit status is not
/// compared with that of a genuine abort: crash reporters on Windows build
/// machines can replace the fast-fail status `0xC0000409` with `0xDEAD`.
#[cfg(test)]
pub(crate) fn assert_aborts(name: &str, action: impl FnOnce()) {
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
    let marked = output.stderr.windows(ABORT_MARKER.len()).any(|bytes| bytes == ABORT_MARKER);
    assert!(
        marked && !output.status.success(),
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
    fn subprocess_oracle_rejects_unwinding() {
        let unwinding_case = || {
            assert_aborts("backend::abort::tests::subprocess_oracle_rejects_unwinding", || {
                panic!("unwind instead of aborting");
            });
        };
        if std::env::var_os("RALLOCATOR_ABORT_CASE").is_some() {
            unwinding_case();
        } else {
            assert!(std::panic::catch_unwind(unwinding_case).is_err());
        }
    }

    #[test]
    fn subprocess_oracle_accepts_genuine_abort() {
        assert_aborts("backend::abort::tests::subprocess_oracle_accepts_genuine_abort", || abort());
        require(true);
    }

    #[test]
    fn subprocess_oracle_accepts_replaced_abort_status() {
        // Models a crash reporter that ends an aborting process with its own status.
        assert_aborts("backend::abort::tests::subprocess_oracle_accepts_replaced_abort_status", || {
            write_abort_marker();
            std::process::exit(0xDEAD);
        });
    }

    #[test]
    fn failed_invariant_aborts_without_unwinding() {
        assert_aborts("backend::abort::tests::failed_invariant_aborts_without_unwinding", || {
            require(false);
        });
    }
}
