// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Control protocol for measuring an explicit workload boundary under a live
//! `vtune` collection, mirroring [`crate::perf`]'s Linux `perf` integration.
//!
//! Unlike `perf`, which is driven through a pair of FIFOs the worker polls
//! asynchronously, the `VTune` command-line interface exposes external
//! pause/resume control as its own synchronous subcommands run against a
//! result directory (`vtune -command pause|resume -r <result-dir>`; see
//! Intel's `VTune` Profiler CLI documentation and its collection-control
//! guidance at
//! <https://www.intel.com/content/www/us/en/docs/vtune-profiler/user-guide/current/command-line-interface.html>
//! and the ITT/JIT collection-control API docs at
//! <https://intel.github.io/ittapi/src/ittapi/collection-control-api.html>).
//! `runner::launch_vtune_worker` starts the collection with `--start-paused`
//! so nothing is measured until this module's [`begin`] resumes it, and this
//! module's [`Guard::drop`] pauses it again the instant the selected
//! workload returns.
//!
//! # Sampling limitations
//!
//! `VTune`'s hardware-event collection is a statistical sampler, not an exact
//! event counter: only the single native probe invocation that first calls
//! [`begin`] is measured (the `MEASURED` flag admits exactly one resume per
//! process), and unlike the exact per-invocation counts `perf` produces,
//! `VTune`'s reported counts are sampling estimates whose accuracy improves
//! with a longer-running workload. A workload short enough to complete
//! between sampler ticks can therefore report zero events for a metric it
//! genuinely exercises. Additionally, [`Guard::drop`]'s synchronous
//! `vtune -command pause` call is issued after the workload returns, so the
//! measured window extends slightly beyond the workload itself to include
//! that pause round-trip. Callers who need exact, per-invocation counts
//! should prefer the Linux `perf` engine (see [`crate::perf`]).

use std::env;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use offspring::{Launcher, Stdin, Stdio};

use crate::error::Error;

pub(crate) const RESULT_DIR_ENV: &str = "METABENCH_INTERNAL_VTUNE_RESULT_DIR";

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ERROR: Mutex<Option<Error>> = Mutex::new(None);
static MEASURED: AtomicBool = AtomicBool::new(false);

pub struct Guard {
    result_dir: Option<std::path::PathBuf>,
    launcher: Launcher,
}

#[expect(
    clippy::missing_fields_in_debug,
    reason = "the private launcher must not change the existing public Guard Debug output"
)]
impl std::fmt::Debug for Guard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guard").field("result_dir", &self.result_dir).finish()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(result_dir) = self.result_dir.take()
            && let Err(error) = run_command(&self.launcher, &result_dir, "pause")
        {
            // #[gamma::skip(call_result.default, reason = "record_error returns unit and default_after preserves the stored error")]
            record_error(error);
        }
    }
}

#[inline]
#[doc(hidden)]
pub fn begin() -> Option<Guard> {
    begin_with(vtune_environment, vtune_launcher())
}

fn begin_with(environment: impl FnOnce(&str) -> Option<std::ffi::OsString>, launcher: Launcher) -> Option<Guard> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    // Validate before claiming the one measurement slot.
    let Some(result_dir) = environment(RESULT_DIR_ENV) else {
        // #[gamma::skip(call_result.default, reason = "record_error returns unit and default_after preserves the stored error")]
        record_error(Error::VtuneControl(std::io::Error::other(
            "METABENCH_INTERNAL_VTUNE_RESULT_DIR was unset after vtune::begin's environment was primed",
        )));
        return None;
    };
    if MEASURED.swap(true, Ordering::Relaxed) {
        return None;
    }
    let result_dir = std::path::PathBuf::from(result_dir);
    match run_command(&launcher, &result_dir, "resume") {
        Ok(()) => Some(Guard {
            result_dir: Some(result_dir),
            launcher,
        }),
        Err(error) => {
            // #[gamma::skip(call_result.default, reason = "record_error returns unit and default_after preserves the stored error")]
            record_error(error);
            None
        }
    }
}

/// Enables collection after validating a `VTune` worker's token and mode.
///
/// Initialize the collector before a private probe invokes its workload,
/// as in [`crate::perf::prime`].
#[cfg_attr(coverage_nightly, coverage(off))] // not exercised by the instrumented test binary; see prime()'s doc comment
pub(crate) fn prime() {
    // #[gamma::skip(call_result.default, reason = "prime_with returns unit and default_after preserves the activation store")]
    prime_with(vtune_environment);
}

fn prime_with(environment: impl FnOnce(&str) -> Option<std::ffi::OsString>) {
    ACTIVE.store(environment(RESULT_DIR_ENV).is_some(), Ordering::Relaxed);
}

pub(crate) fn finish_worker() -> Result<(), Error> {
    let error = ERROR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some(error) = error {
        return Err(error);
    }
    if !MEASURED.load(Ordering::Relaxed) {
        return Err(Error::VtuneWorkloadNotMeasured);
    }
    Ok(())
}

fn record_error(error: Error) {
    let mut stored = ERROR.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if stored.is_none() {
        *stored = Some(error);
    }
}

fn vtune_environment(name: &str) -> Option<std::ffi::OsString> {
    #[cfg(test)]
    if let Some(environment) = TEST_VTUNE_ENVIRONMENT.get() {
        return environment(name);
    }
    env::var_os(name)
}

fn vtune_launcher() -> Launcher {
    #[cfg(test)]
    if let Some(launcher) = TEST_VTUNE_LAUNCHER.with_borrow(Clone::clone) {
        return launcher;
    }
    Launcher::new()
}

#[cfg(test)]
type TestEnvironment = fn(&str) -> Option<std::ffi::OsString>;

#[cfg(test)]
thread_local! {
    static TEST_VTUNE_ENVIRONMENT: std::cell::Cell<Option<TestEnvironment>> = const { std::cell::Cell::new(None) };
    static TEST_VTUNE_LAUNCHER: std::cell::RefCell<Option<Launcher>> = const { std::cell::RefCell::new(None) };
}

/// Runs `vtune -command <command> -r <result_dir>` with the console of this
/// process, as `std::process::Command::status` does.
fn run_command(launcher: &Launcher, result_dir: &Path, command: &str) -> Result<(), Error> {
    let output = launcher
        .cmd("vtune")
        .args(["-command", command, "-r"])
        .arg(result_dir)
        .stdin(Stdin::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .run()
        .map_err(|error| Error::VtuneControl(into_io_error(error)))?;
    let status = into_std_status(output.status());
    if status.success() {
        Ok(())
    } else {
        Err(Error::VtuneControl(std::io::Error::other(format!(
            "vtune -command {command} exited with status {status}"
        ))))
    }
}

/// Converts an Offspring error to an I/O error with the kind that
/// `std::process::Command` returns for the same failure.
fn into_io_error(error: offspring::Error) -> std::io::Error {
    let kind = match error.kind() {
        offspring::ErrorKind::ProgramNotFound | offspring::ErrorKind::WorkingDirectoryNotFound => std::io::ErrorKind::NotFound,
        _ => std::error::Error::source(&error)
            .and_then(|source| source.downcast_ref::<std::io::Error>())
            .map_or(std::io::ErrorKind::Other, std::io::Error::kind),
    };
    std::io::Error::new(kind, error)
}

/// Converts an Offspring status, so that messages keep the standard library format.
#[cfg(unix)]
fn into_std_status(status: offspring::ExitStatus) -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;

    // A wait status holds an exit code in bits 8 to 15 and a signal in bits 0 to 6.
    let raw = status
        .code()
        .map_or_else(|| status.signal().unwrap_or_default() & 0x7f, |code| (code & 0xff) << 8);
    std::process::ExitStatus::from_raw(raw)
}

/// Converts an Offspring status, so that messages keep the standard library format.
#[cfg(windows)]
fn into_std_status(status: offspring::ExitStatus) -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;

    // Windows has no signals, so a child that a signal stopped reports exit code 1.
    std::process::ExitStatus::from_raw(status.code().map_or(1, i32::cast_unsigned))
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use offspring::{FakeLauncher, FakeResponse};

    use super::*;

    fn args(command: &str, result_dir: &str) -> Vec<OsString> {
        ["-command", command, "-r", result_dir].map(OsString::from).to_vec()
    }

    fn invocation_args(fake: &FakeLauncher) -> Vec<Vec<OsString>> {
        fake.invocations().iter().map(|invocation| invocation.args().to_vec()).collect()
    }

    /// Makes `prime` and `begin` on this thread read `environment` and run commands on a fake.
    struct TestSources(Option<TestEnvironment>, Option<Launcher>);

    impl TestSources {
        fn install(environment: TestEnvironment, fake: &FakeLauncher) -> Self {
            Self(
                TEST_VTUNE_ENVIRONMENT.replace(Some(environment)),
                TEST_VTUNE_LAUNCHER.replace(Some(Launcher::fake(fake))),
            )
        }
    }

    impl Drop for TestSources {
        fn drop(&mut self) {
            TEST_VTUNE_ENVIRONMENT.set(self.0);
            TEST_VTUNE_LAUNCHER.set(self.1.take());
        }
    }

    #[test]
    fn actual_vtune_entrypoints_preserve_activation_resume_pause_and_native_command_errors_without_processes() {
        let _lock = STATE_LOCK.lock().unwrap();
        let _reset = ResetVtuneState;
        ACTIVE.store(false, Ordering::Relaxed);
        MEASURED.store(false, Ordering::Relaxed);
        let fake = FakeLauncher::new();
        fake.respond("vtune", FakeResponse::new());
        let sources = TestSources::install(
            |name| {
                assert_eq!(name, RESULT_DIR_ENV);
                Some("declared result directory".into())
            },
            &fake,
        );
        prime();
        assert!(ACTIVE.load(Ordering::Relaxed));
        let guard = begin().expect("authorized first workload must retain its live guard");
        assert_eq!(guard.result_dir.as_deref(), Some(Path::new("declared result directory")));
        drop(guard);
        assert_eq!(
            invocation_args(&fake),
            [
                args("resume", "declared result directory"),
                args("pause", "declared result directory")
            ]
        );
        for invocation in fake.invocations() {
            assert_eq!(invocation.program(), "vtune");
            assert_eq!(invocation.stdin_mode(), Stdin::inherit());
        }
        finish_worker().unwrap();
        MEASURED.store(false, Ordering::Relaxed);
        fake.respond("vtune", FakeResponse::new().fails_to_spawn(std::io::ErrorKind::PermissionDenied));
        assert!(begin().is_none());
        assert!(matches!(finish_worker(), Err(Error::VtuneControl(error)) if error.kind() == std::io::ErrorKind::PermissionDenied));
        drop(sources);
        let _sources = TestSources::install(|_| None, &fake);
        prime();
        assert!(!ACTIVE.load(Ordering::Relaxed));
    }

    #[test]
    fn owned_vtune_guard_drop_pauses_once_and_records_the_exact_error() {
        let _lock = STATE_LOCK.lock().unwrap();
        let _reset = ResetVtuneState;
        for failed in [false, true] {
            let fake = FakeLauncher::new();
            fake.respond("vtune", FakeResponse::new().exit_code(if failed { 3 } else { 0 }));
            let guard = Guard {
                result_dir: Some("owned result directory".into()),
                launcher: Launcher::fake(&fake),
            };
            assert!(fake.invocations().is_empty());
            assert_eq!(format!("{guard:?}"), "Guard { result_dir: Some(\"owned result directory\") }");
            drop(guard);
            assert_eq!(invocation_args(&fake), [args("pause", "owned result directory")]);
            let error = ERROR.lock().unwrap().take();
            match error {
                None => assert!(!failed),
                Some(Error::VtuneControl(error)) => {
                    assert!(failed);
                    assert!(error.to_string().starts_with("vtune -command pause exited with status "));
                }
                Some(error) => panic!("unexpected pause error: {error}"),
            }
        }
    }

    #[test]
    fn vtune_activation_admits_one_resume_and_one_pause() {
        let _lock = STATE_LOCK.lock().unwrap();
        let _reset = ResetVtuneState;
        MEASURED.store(false, Ordering::Relaxed);
        for present in [false, true] {
            prime_with(|name| {
                assert_eq!(name, RESULT_DIR_ENV);
                present.then(|| "result directory".into())
            });
            assert_eq!(ACTIVE.load(Ordering::Relaxed), present);
        }
        let fake = FakeLauncher::new();
        fake.respond("vtune", FakeResponse::new());
        let guard = begin_with(
            |name| {
                assert_eq!(name, RESULT_DIR_ENV);
                Some("result directory".into())
            },
            Launcher::fake(&fake),
        )
        .unwrap();
        assert_eq!(invocation_args(&fake), [args("resume", "result directory")]);
        assert_eq!(guard.result_dir.as_deref(), Some(Path::new("result directory")));
        assert!(MEASURED.load(Ordering::Relaxed));
        assert!(begin_with(|_| Some("result directory".into()), Launcher::fake(&fake)).is_none());
        drop(guard);
        assert_eq!(
            invocation_args(&fake),
            [args("resume", "result directory"), args("pause", "result directory")]
        );
        finish_worker().unwrap();
    }

    #[test]
    fn vtune_missing_activation_and_control_failures_preserve_error_state() {
        let _lock = STATE_LOCK.lock().unwrap();
        let _reset = ResetVtuneState;
        ACTIVE.store(false, Ordering::Relaxed);
        MEASURED.store(false, Ordering::Relaxed);
        let fake = FakeLauncher::new();
        assert!(begin_with(|_| panic!("inactive collector"), Launcher::fake(&fake)).is_none());
        assert!(!MEASURED.load(Ordering::Relaxed));
        ACTIVE.store(true, Ordering::Relaxed);
        assert!(begin_with(|_| None, Launcher::fake(&fake)).is_none());
        assert!(!MEASURED.load(Ordering::Relaxed));
        assert!(matches!(finish_worker(), Err(Error::VtuneControl(error))
            if error.to_string() == "METABENCH_INTERNAL_VTUNE_RESULT_DIR was unset after vtune::begin's environment was primed"));
        assert!(fake.invocations().is_empty());
        fake.respond("vtune", FakeResponse::new().exit_code(2));
        assert!(begin_with(|_| Some("result directory".into()), Launcher::fake(&fake)).is_none());
        assert!(MEASURED.load(Ordering::Relaxed));
        assert!(matches!(finish_worker(), Err(Error::VtuneControl(error))
            if error.to_string().starts_with("vtune -command resume exited with status ")));
        drop(Guard {
            result_dir: Some("result directory".into()),
            launcher: Launcher::fake(&fake),
        });
        assert!(matches!(finish_worker(), Err(Error::VtuneControl(error))
            if error.to_string().starts_with("vtune -command pause exited with status ")));
        assert_eq!(
            invocation_args(&fake),
            [args("resume", "result directory"), args("pause", "result directory")]
        );
    }

    #[test]
    fn vtune_control_commands_keep_argv_and_propagate_status_errors() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt as _;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt as _;
        use std::process::ExitStatus;

        let result_dir = Path::new("result directory");
        for action in ["resume", "pause"] {
            let fake = FakeLauncher::new();
            fake.respond("vtune", FakeResponse::new());
            run_command(&Launcher::fake(&fake), result_dir, action).unwrap();
            assert_eq!(invocation_args(&fake), [args(action, "result directory")]);
            fake.respond("vtune", FakeResponse::new().exit_code(3));
            #[cfg(windows)]
            let failed = ExitStatus::from_raw(3);
            #[cfg(unix)]
            let failed = ExitStatus::from_raw(3 << 8);
            assert!(matches!(run_command(&Launcher::fake(&fake), result_dir, action),
                Err(Error::VtuneControl(error)) if error.to_string() == format!("vtune -command {action} exited with status {failed}")));
        }
        let fake = FakeLauncher::new();
        fake.respond("vtune", FakeResponse::new().exit_signal(9));
        #[cfg(windows)]
        let stopped = ExitStatus::from_raw(1);
        #[cfg(unix)]
        let stopped = ExitStatus::from_raw(9);
        assert!(matches!(run_command(&Launcher::fake(&fake), result_dir, "pause"),
            Err(Error::VtuneControl(error)) if error.to_string() == format!("vtune -command pause exited with status {stopped}")));
        fake.respond("vtune", FakeResponse::new().fails_to_spawn(std::io::ErrorKind::PermissionDenied));
        assert!(matches!(run_command(&Launcher::fake(&fake), result_dir, "resume"),
            Err(Error::VtuneControl(error)) if error.kind() == std::io::ErrorKind::PermissionDenied));
        fake.remove_program("vtune");
        assert!(matches!(run_command(&Launcher::fake(&fake), result_dir, "resume"),
            Err(Error::VtuneControl(error)) if error.kind() == std::io::ErrorKind::NotFound));
    }

    static STATE_LOCK: Mutex<()> = Mutex::new(());

    struct ResetVtuneState;

    impl Drop for ResetVtuneState {
        fn drop(&mut self) {
            *ERROR.lock().unwrap() = None;
            MEASURED.store(false, Ordering::Relaxed);
        }
    }

    #[test]
    fn first_control_error_and_measured_finish() {
        let _lock = STATE_LOCK.lock().unwrap();
        let _reset = ResetVtuneState;
        assert!(ERROR.lock().unwrap().is_none());
        record_error(Error::VtuneControl(std::io::Error::other("first")));
        record_error(Error::VtuneControl(std::io::Error::other("second")));
        assert!(matches!(finish_worker(), Err(Error::VtuneControl(error)) if error.to_string() == "first"));
        MEASURED.store(true, Ordering::Relaxed);
        finish_worker().unwrap();
    }

    #[test]
    fn finish_worker_reports_workload_not_measured_when_never_measured() {
        let _lock = STATE_LOCK.lock().unwrap();
        assert!(matches!(finish_worker(), Err(Error::VtuneWorkloadNotMeasured)));
    }
}
