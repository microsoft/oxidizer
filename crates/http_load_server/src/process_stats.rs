// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Whole-process resource measurement for the load server's control plane.
//!
//! The server is measured as a process rather than per-task because its I/O subsystems use
//! background threads whose cost must be included, and because tasks move between threads freely.

use std::time::Duration;

/// A point-in-time reading of the server process's resource consumption.
///
/// Counters are cumulative since process start; a measurement window is the difference between
/// two readings. Memory values are levels rather than counters, so they are reported as-is.
///
/// Processor time comes from the platform's scheduler accounting, which on Windows advances in
/// 15.625 ms steps. A window that consumes only a few milliseconds of processor time therefore
/// reads as zero; [`ProcessStats::cycles`] has no such floor and is the better signal for short
/// or lightly loaded windows.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ProcessStats {
    /// Processor time consumed across all threads, user plus kernel.
    pub(crate) processor_time: Duration,

    /// Processor cycles consumed across all threads, when the platform exposes the counter.
    pub(crate) cycles: Option<u64>,

    /// Resident memory at the time of the reading.
    pub(crate) working_set_bytes: u64,

    /// Highest resident memory since process start.
    ///
    /// This platform level cannot be reset, so it spans the process lifetime rather than the
    /// measurement window.
    pub(crate) peak_working_set_bytes: u64,

    /// Committed private memory at the time of the reading.
    pub(crate) private_bytes: u64,
}

/// Reads the current process's resource consumption.
///
/// Unsupported counters are absent rather than reported as measured zeros.
pub(crate) fn capture() -> ProcessStats {
    platform::capture()
}

#[cfg(all(windows, not(miri)))]
mod platform {
    use std::time::Duration;

    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    use windows::Win32::System::WindowsProgramming::QueryProcessCycleTime;

    use crate::process_stats::ProcessStats;

    const fn to_duration(time: FILETIME) -> Duration {
        // `FILETIME` counts 100-nanosecond intervals.
        let ticks = ((time.dwHighDateTime as u64) << 32) | (time.dwLowDateTime as u64);
        Duration::from_nanos(ticks.saturating_mul(100))
    }

    pub(super) fn capture() -> ProcessStats {
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle that is always valid.
        let process = unsafe { GetCurrentProcess() };

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();

        // SAFETY: the process pseudo-handle is valid and all four out-parameters are properly
        // aligned `FILETIME` values living for the duration of the call.
        let times = unsafe {
            GetProcessTimes(
                process,
                &raw mut creation,
                &raw mut exit,
                &raw mut kernel,
                &raw mut user,
            )
        };

        let processor_time = if times.is_ok() {
            to_duration(kernel).saturating_add(to_duration(user))
        } else {
            Duration::ZERO
        };

        let mut cycles: u64 = 0;

        // SAFETY: writes a properly aligned `u64` via a valid process pseudo-handle.
        let cycles = unsafe { QueryProcessCycleTime(process, &raw mut cycles) }
            .is_ok()
            .then_some(cycles);

        let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS_EX>())
            .expect("the counter struct is far smaller than u32::MAX");

        // SAFETY: `PROCESS_MEMORY_COUNTERS_EX` starts with the fields of
        // `PROCESS_MEMORY_COUNTERS`, which is what the API contract asks for when `cb` reports
        // the larger size. The pointer is valid and aligned for the duration of the call.
        let memory_ok =
            unsafe { K32GetProcessMemoryInfo(process, (&raw mut counters).cast(), size) }.as_bool();

        if !memory_ok {
            counters = PROCESS_MEMORY_COUNTERS_EX::default();
        }

        ProcessStats {
            processor_time,
            cycles,
            working_set_bytes: u64::try_from(counters.WorkingSetSize).unwrap_or(u64::MAX),
            peak_working_set_bytes: u64::try_from(counters.PeakWorkingSetSize).unwrap_or(u64::MAX),
            private_bytes: u64::try_from(counters.PrivateUsage).unwrap_or(u64::MAX),
        }
    }
}

#[cfg(all(target_os = "linux", not(miri)))]
mod platform {
    use std::fs;
    use std::time::Duration;

    use crate::process_stats::ProcessStats;

    fn clock_ticks_per_second() -> Option<u64> {
        // SAFETY: `sysconf` has no pointer arguments and `_SC_CLK_TCK` is valid on Linux.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        u64::try_from(ticks).ok().filter(|ticks| *ticks > 0)
    }

    fn ticks_to_duration(ticks: u64, ticks_per_second: u64) -> Duration {
        let seconds = ticks / ticks_per_second;
        let remainder = ticks % ticks_per_second;
        let nanos = (u128::from(remainder) * 1_000_000_000) / u128::from(ticks_per_second);

        Duration::from_secs(seconds).saturating_add(Duration::from_nanos(
            u64::try_from(nanos).expect("a fractional second is less than one billion nanos"),
        ))
    }

    /// Sums the `utime` and `stime` fields of `/proc/self/stat`.
    ///
    /// The fields are positional, and the second field (the executable name) may itself contain
    /// spaces, so parsing starts after the closing parenthesis.
    fn processor_time() -> Duration {
        let Ok(stat) = fs::read_to_string("/proc/self/stat") else {
            return Duration::ZERO;
        };
        let Some(after_name) = stat.rsplit_once(')') else {
            return Duration::ZERO;
        };

        let fields: Vec<&str> = after_name.1.split_whitespace().collect();

        // `utime` and `stime` are fields 14 and 15 of the record; the first field after the
        // executable name is field 3, so they land at offsets 11 and 12 here.
        let utime = fields.get(11).and_then(|v| v.parse::<u64>().ok());
        let stime = fields.get(12).and_then(|v| v.parse::<u64>().ok());

        match (utime, stime, clock_ticks_per_second()) {
            (Some(utime), Some(stime), Some(ticks_per_second)) => {
                ticks_to_duration(utime.saturating_add(stime), ticks_per_second)
            }
            _ => Duration::ZERO,
        }
    }

    /// Reads a `/proc/self/status` field reported in kibibytes.
    fn status_bytes(status: &str, key: &str) -> u64 {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|rest| rest.trim_start_matches(':').split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .map_or(0, |kib| kib.saturating_mul(1024))
    }

    pub(super) fn capture() -> ProcessStats {
        let status = fs::read_to_string("/proc/self/status").unwrap_or_default();

        ProcessStats {
            processor_time: processor_time(),
            // No portable per-process cycle counter exists on Linux.
            cycles: None,
            working_set_bytes: status_bytes(&status, "VmRSS"),
            peak_working_set_bytes: status_bytes(&status, "VmHWM"),
            private_bytes: status_bytes(&status, "VmData"),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn process_ticks_use_the_host_frequency() {
            assert_eq!(ticks_to_duration(150, 100), Duration::from_millis(1_500));
            assert_eq!(ticks_to_duration(375, 250), Duration::from_millis(1_500));
        }
    }
}

#[cfg(any(miri, not(any(windows, target_os = "linux"))))]
mod platform {
    use crate::process_stats::ProcessStats;

    pub(super) fn capture() -> ProcessStats {
        ProcessStats::default()
    }
}
