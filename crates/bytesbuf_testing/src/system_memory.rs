// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Provides target-specific host-memory queries for allocation test selection.

#[cfg(target_os = "linux")]
/// Adapts Linux's `sysinfo` report to the shared byte-count contract.
mod platform {
    use std::mem::MaybeUninit;

    /// Returns the total physical memory reported by the operating system, in bytes.
    ///
    /// This value is not the amount of memory currently available for allocation.
    ///
    /// # Panics
    ///
    /// Panics if the operating system query fails, a field cannot be represented as `usize`,
    /// or converting the reported amount to bytes overflows `usize`.
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[must_use]
    pub fn system_memory() -> usize {
        let mut sys_info: MaybeUninit<libc::sysinfo> = MaybeUninit::uninit();

        // SAFETY: `sysinfo` receives a pointer to writable storage for its result.
        let return_code = unsafe { libc::sysinfo(sys_info.as_mut_ptr()) };

        assert!(return_code == 0, "sysinfo syscall failed with return code {return_code}");

        // SAFETY: A successful `sysinfo` call initialized the structure.
        let sys_info = unsafe { sys_info.assume_init() };

        // Linux expresses memory amounts in `mem_unit` bytes. A zero unit retains the legacy
        // one-byte interpretation.
        let mem_unit = usize::try_from(sys_info.mem_unit).expect("mem_unit exceeds usize").max(1);

        usize::try_from(sys_info.totalram)
            .expect("total memory exceeds usize")
            .checked_mul(mem_unit)
            .expect("total memory in bytes overflows usize")
    }
}

#[cfg(target_os = "windows")]
/// Adapts Windows's system-information report to the shared byte-count contract.
mod platform {
    /// Returns the total physical memory reported by the operating system, in bytes.
    ///
    /// This value is not the amount of memory currently available for allocation.
    ///
    /// # Panics
    ///
    /// Panics if the operating system query fails or the reported amount cannot be represented
    /// as `usize`.
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[must_use]
    #[expect(clippy::panic, reason = "the host-memory probe cannot satisfy its contract after a failed syscall")]
    pub fn system_memory() -> usize {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let mut mem_status_ex = MEMORYSTATUSEX {
            dwLength: u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).expect("MEMORYSTATUSEX size exceeds u32"),
            ..Default::default()
        };

        // SAFETY: `GlobalMemoryStatusEx` receives a valid writable structure.
        let return_value = unsafe { GlobalMemoryStatusEx(&raw mut mem_status_ex) };

        if return_value == 0 {
            use windows_sys::Win32::Foundation::GetLastError;

            // SAFETY: `GetLastError` has no invalid input preconditions.
            let error = unsafe { GetLastError() };
            panic!("GlobalMemoryStatusEx syscall failed: {error}");
        }

        usize::try_from(mem_status_ex.ullTotalPhys).expect("total memory exceeds usize")
    }
}

pub use platform::system_memory;
