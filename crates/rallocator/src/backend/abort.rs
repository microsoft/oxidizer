// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(all(test, target_os = "windows"))]
const WINDOWS_ABORT_WITNESS: &[u8] = b"\nrallocator: entering process::abort\n";

pub(crate) fn abort() -> ! {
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
    // Write directly to the captured pipe, bypassing libtest's in-process buffer.
    #[cfg(all(test, target_os = "windows"))]
    std::io::Write::write_all(&mut std::io::stderr(), WINDOWS_ABORT_WITNESS).unwrap();
    std::process::abort()
}

#[inline]
pub(crate) fn require(success: bool) {
    if !success {
        abort();
    }
}

#[cfg(test)]
pub(crate) fn assert_aborts(name: &str, action: impl FnOnce()) {
    const CASE: &str = "RALLOCATOR_ABORT_CASE";
    const BASELINE: &str = "RALLOCATOR_ABORT_BASELINE";
    if std::env::var_os(CASE).as_deref() == Some(std::ffi::OsStr::new(name)) {
        #[cfg(target_os = "windows")]
        crate::backend::snmalloc::disable_test_crash_reporting();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // SAFETY: RLIMIT_CORE accepts this live limits structure; only this subprocess is changed.
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_CORE, &raw const limit) }, 0);
        }
        if std::env::var_os(BASELINE).is_some() {
            abort();
        }
        action();
        return;
    }
    let executable = std::env::current_exe().unwrap();
    let baseline = std::process::Command::new(&executable)
        .args(["--exact", name])
        .env(CASE, name)
        .env(BASELINE, "1")
        .output()
        .unwrap();
    assert!(!baseline.status.success());
    let actual = std::process::Command::new(executable)
        .args(["--exact", name])
        .env(CASE, name)
        .env_remove(BASELINE)
        .output()
        .unwrap();
    #[cfg(target_os = "windows")]
    for output in [&baseline, &actual] {
        assert!(
            is_windows_abort(output),
            "fatal path must reach allocator abort and terminate: {output:?}"
        );
    }
    #[cfg(not(target_os = "windows"))]
    assert_eq!(
        actual.status, baseline.status,
        "fatal path must terminate exactly like process::abort"
    );
}

#[cfg(all(test, target_os = "windows"))]
fn is_windows_abort(output: &std::process::Output) -> bool {
    // Azure Watson can replace the native fast-fail status with 0xDEAD.
    matches!(output.status.code().map(i32::cast_unsigned), Some(0xC0000409 | 0xDEAD))
        && output
            .stderr
            .windows(WINDOWS_ABORT_WITNESS.len())
            .any(|bytes| bytes == WINDOWS_ABORT_WITNESS)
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
        assert_aborts("backend::abort::tests::subprocess_oracle_accepts_genuine_abort", || abort());
        require(true);
    }

    #[test]
    fn failed_invariant_aborts_without_unwinding() {
        assert_aborts("backend::abort::tests::failed_invariant_aborts_without_unwinding", || {
            require(false);
        });
    }

    #[test]
    fn subprocess_oracle_rejects_unwinding() {
        let outcome = std::panic::catch_unwind(|| {
            assert_aborts("backend::abort::tests::subprocess_oracle_rejects_unwinding", || {
                panic!("not an allocator abort")
            });
        });
        if std::env::var_os("RALLOCATOR_ABORT_CASE").is_some() {
            std::panic::resume_unwind(outcome.unwrap_err());
        }
        assert!(outcome.is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn subprocess_oracle_rejects_unwitnessed_reporter_exit() {
        let outcome = std::panic::catch_unwind(|| {
            assert_aborts("backend::abort::tests::subprocess_oracle_rejects_unwitnessed_reporter_exit", || {
                std::process::exit(0xDEAD)
            });
        });
        assert!(outcome.is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn subprocess_oracle_rejects_unwitnessed_native_abort() {
        let outcome = std::panic::catch_unwind(|| {
            assert_aborts("backend::abort::tests::subprocess_oracle_rejects_unwitnessed_native_abort", || {
                std::process::abort()
            });
        });
        assert!(outcome.is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_reporter_normalization_requires_real_abort_evidence() {
        use std::os::windows::process::ExitStatusExt;

        const NAME: &str = "backend::abort::tests::subprocess_oracle_accepts_genuine_abort";
        let mut output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env("RALLOCATOR_ABORT_CASE", NAME)
            .env_remove("RALLOCATOR_ABORT_BASELINE")
            .output()
            .unwrap();
        assert!(is_windows_abort(&output), "genuine allocator abort must be witnessed: {output:?}");
        for code in [0xC0000409, 0xDEAD] {
            output.status = std::process::ExitStatus::from_raw(code);
            assert!(is_windows_abort(&output));
        }
        for code in [0, 1, 101, 0xC0000005] {
            output.status = std::process::ExitStatus::from_raw(code);
            assert!(!is_windows_abort(&output));
        }
        output.stderr.clear();
        for code in [0xC0000409, 0xDEAD] {
            output.status = std::process::ExitStatus::from_raw(code);
            assert!(!is_windows_abort(&output));
        }
    }
}
