// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Diagnostics;
using System.Runtime.InteropServices;

namespace HttpLoad;

/// <summary>
/// Provides access to processor cycle counting for the current process.
/// </summary>
internal static class ProcessCycles
{
    /// <summary>
    /// Returns the total processor cycle count for the current process.
    /// Returns 0 on non-Windows platforms.
    /// </summary>
    public static ulong GetProcessCycleTime()
    {
        if (!OperatingSystem.IsWindows())
        {
            return 0;
        }

        using var process = Process.GetCurrentProcess();
        if (!NativeMethods.QueryProcessCycleTime(process.Handle, out var cycles))
        {
            return 0;
        }

        return cycles;
    }

    private static class NativeMethods
    {
        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool QueryProcessCycleTime(IntPtr processHandle, out ulong cycleTime);
    }
}
