// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Returns the total number of processor cycles consumed by the current process.
///
/// On Windows this calls `QueryProcessCycleTime`. On other platforms it returns 0
/// because there is no portable equivalent API.
pub(crate) fn query_process_cycle_time() -> u64 {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::GetCurrentProcess;
        use windows::Win32::System::WindowsProgramming::QueryProcessCycleTime;

        let mut cycles: u64 = 0;

        // SAFETY: `GetCurrentProcess` returns a pseudo-handle that is always valid.
        let process = unsafe { GetCurrentProcess() };

        // SAFETY: `QueryProcessCycleTime` writes to a properly aligned `u64`
        // via a valid process pseudo-handle.
        let result = unsafe { QueryProcessCycleTime(process, &raw mut cycles) };

        if result.is_ok() { cycles } else { 0 }
    }

    #[cfg(not(windows))]
    {
        0
    }
}
