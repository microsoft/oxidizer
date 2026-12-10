// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;

namespace HttpLoad;

/// <summary>
/// Provides helpers for working with Windows Job Objects.
/// </summary>
internal static class WindowsJobObject
{
    private static IntPtr s_currentProcessJobHandle = IntPtr.Zero;

    static WindowsJobObject()
    {
        AppDomain.CurrentDomain.ProcessExit += static (_, _) => ReleaseCurrentProcessJobHandle();
    }

    /// <summary>
    /// Returns <c>true</c> when the current process is already associated with a Job Object.
    /// </summary>
    public static bool IsCurrentProcessInJob()
    {
        using var current = Process.GetCurrentProcess();
        if (!NativeMethods.IsProcessInJob(current.Handle, IntPtr.Zero, out var inJob))
        {
            ThrowWin32("IsProcessInJob");
        }

        return inJob;
    }

    /// <summary>
    /// Returns <c>true</c> when the current process is associated with a Job Object whose
    /// processor affinity matches the requested worker count.
    /// </summary>
    public static bool DoesCurrentJobHaveExpectedAffinity(int workers)
    {
        if (!IsCurrentProcessInJob())
        {
            return false;
        }

        return CurrentJobHasExpectedAffinity(workers);
    }

    /// <summary>
    /// Ensures the current process is constrained to the first <paramref name="workers"/>
    /// processor IDs via processor affinity.
    /// </summary>
    public static void ApplyCpuLimit(int workers)
    {
        using var current = Process.GetCurrentProcess();
        if (!NativeMethods.IsProcessInJob(current.Handle, IntPtr.Zero, out var inJob))
        {
            ThrowWin32("IsProcessInJob");
        }

        if (inJob && CurrentJobHasExpectedAffinity(workers))
        {
            return;
        }

        ReleaseCurrentProcessJobHandle();

        var jobHandle = CreateAndAssignJob(current.Handle, workers);
        s_currentProcessJobHandle = jobHandle;
    }

    /// <summary>
    /// Launches a suspended clone of the current process, assigns it to a processor-affined Job Object,
    /// resumes execution, and waits for completion.
    /// </summary>
    public static int RelaunchSelfWithJobObject(int workers)
    {
        var executablePath = Environment.ProcessPath ?? throw new InvalidOperationException("Process path is not available.");
        var arguments = Environment.GetCommandLineArgs().Skip(1).ToArray();
        var commandLine = BuildCommandLine(executablePath, arguments);

        var startupInfo = NativeMethods.STARTUPINFO.Create();
        if (!NativeMethods.CreateProcessW(
                executablePath,
                new StringBuilder(commandLine),
                IntPtr.Zero,
                IntPtr.Zero,
                true,
                NativeMethods.CREATE_SUSPENDED,
                IntPtr.Zero,
                Environment.CurrentDirectory,
                ref startupInfo,
                out var processInfo))
        {
            ThrowWin32("CreateProcessW");
        }

        IntPtr jobHandle = IntPtr.Zero;
        try
        {
            jobHandle = CreateAndAssignJob(processInfo.hProcess, workers);

            if (NativeMethods.ResumeThread(processInfo.hThread) == uint.MaxValue)
            {
                ThrowWin32("ResumeThread");
            }

            NativeMethods.CloseHandle(processInfo.hThread);
            processInfo.hThread = IntPtr.Zero;

            var waitResult = NativeMethods.WaitForSingleObject(processInfo.hProcess, NativeMethods.INFINITE);
            if (waitResult == NativeMethods.WAIT_FAILED)
            {
                ThrowWin32("WaitForSingleObject");
            }

            if (!NativeMethods.GetExitCodeProcess(processInfo.hProcess, out var exitCode))
            {
                ThrowWin32("GetExitCodeProcess");
            }

            return unchecked((int)exitCode);
        }
        finally
        {
            if (processInfo.hThread != IntPtr.Zero)
            {
                NativeMethods.CloseHandle(processInfo.hThread);
            }

            if (processInfo.hProcess != IntPtr.Zero)
            {
                NativeMethods.CloseHandle(processInfo.hProcess);
            }

            if (jobHandle != IntPtr.Zero)
            {
                NativeMethods.CloseHandle(jobHandle);
            }
        }
    }

    private static IntPtr CreateAndAssignJob(IntPtr processHandle, int workers)
    {
        if (workers <= 0)
        {
            throw new InvalidOperationException("Worker count must be positive when applying processor affinity.");
        }

        var totalCpus = Environment.ProcessorCount;
        var affinityMask = BuildAffinityMask(workers, totalCpus);

        var jobHandle = NativeMethods.CreateJobObjectW(IntPtr.Zero, null);
        if (jobHandle == IntPtr.Zero)
        {
            ThrowWin32("CreateJobObjectW");
        }

        try
        {
            var limitInfo = new NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION
            {
                BasicLimitInformation = new NativeMethods.JOBOBJECT_BASIC_LIMIT_INFORMATION
                {
                    LimitFlags = NativeMethods.JOB_OBJECT_LIMIT_AFFINITY |
                                 NativeMethods.JOB_OBJECT_LIMIT_BREAKAWAY_OK |
                                 NativeMethods.JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
                    Affinity = CreateAffinityPointer(affinityMask)
                }
            };

            var infoSize = Marshal.SizeOf<NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION>();
            var infoPtr = Marshal.AllocHGlobal(infoSize);
            try
            {
                Marshal.StructureToPtr(limitInfo, infoPtr, false);

                if (!NativeMethods.SetInformationJobObject(
                        jobHandle,
                        NativeMethods.JobObjectExtendedLimitInformation,
                        infoPtr,
                        (uint)infoSize))
                {
                    ThrowWin32("SetInformationJobObject");
                }
            }
            finally
            {
                Marshal.DestroyStructure<NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION>(infoPtr);
                Marshal.FreeHGlobal(infoPtr);
            }

            if (!NativeMethods.AssignProcessToJobObject(jobHandle, processHandle))
            {
                ThrowWin32("AssignProcessToJobObject");
            }

            return jobHandle;
        }
        catch
        {
            NativeMethods.CloseHandle(jobHandle);
            throw;
        }
    }

    private static bool CurrentJobHasExpectedAffinity(int workers)
    {
        if (!TryGetCurrentJobAffinity(out var affinityMask))
        {
            return false;
        }

        return HasExpectedAffinity(affinityMask, workers);
    }

    private static bool TryGetCurrentJobAffinity(out ulong affinityMask)
    {
        var infoSize = Marshal.SizeOf<NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION>();
        var infoPtr = Marshal.AllocHGlobal(infoSize);
        try
        {
            if (!NativeMethods.QueryInformationJobObject(
                    IntPtr.Zero,
                    NativeMethods.JobObjectExtendedLimitInformation,
                    infoPtr,
                    (uint)infoSize,
                    out _))
            {
                var error = Marshal.GetLastWin32Error();
                if (error == NativeMethods.ERROR_ACCESS_DENIED ||
                    error == NativeMethods.ERROR_INVALID_PARAMETER ||
                    error == NativeMethods.ERROR_NOT_SUPPORTED)
                {
                    affinityMask = 0;
                    return false;
                }

                ThrowWin32("QueryInformationJobObject");
            }

            var info = Marshal.PtrToStructure<NativeMethods.JOBOBJECT_EXTENDED_LIMIT_INFORMATION>(infoPtr)!;

            var hasAffinityFlag = (info.BasicLimitInformation.LimitFlags & NativeMethods.JOB_OBJECT_LIMIT_AFFINITY) != 0;
            if (!hasAffinityFlag)
            {
                affinityMask = 0;
                return false;
            }

            affinityMask = GetAffinityMask(info.BasicLimitInformation.Affinity);
            return true;
        }
        finally
        {
            Marshal.FreeHGlobal(infoPtr);
        }
    }

    private static bool HasExpectedAffinity(ulong currentMask, int workers)
    {
        var totalCpus = Environment.ProcessorCount;
        var expectedMask = BuildAffinityMask(workers, totalCpus);
        return currentMask == expectedMask;
    }

    private static ulong BuildAffinityMask(int workers, int totalCpus)
    {
        if (workers <= 0)
        {
            throw new InvalidOperationException("Worker count must be positive when computing affinity mask.");
        }

        if (workers > totalCpus)
        {
            throw new InvalidOperationException($"Requested {workers} workers but only {totalCpus} logical processors are available.");
        }

        var maxSupported = UIntPtr.Size * 8;
        if (workers > maxSupported)
        {
            throw new InvalidOperationException($"Processor affinity supports at most {maxSupported} processors on this platform.");
        }

        ulong mask = 0;
        for (var i = 0; i < workers; i++)
        {
            mask |= 1UL << i;
        }

        return mask;
    }

    private static UIntPtr CreateAffinityPointer(ulong mask)
    {
        if (UIntPtr.Size == 8)
        {
            return new UIntPtr(mask);
        }

        if (mask > uint.MaxValue)
        {
            throw new InvalidOperationException("Processor affinity mask exceeds 32-bit limits.");
        }

        return new UIntPtr((uint)mask);
    }

    private static ulong GetAffinityMask(UIntPtr affinity)
    {
        return UIntPtr.Size == 8 ? affinity.ToUInt64() : affinity.ToUInt32();
    }

    private static string BuildCommandLine(string executablePath, string[] arguments)
    {
        var builder = new StringBuilder();
        builder.Append(QuoteArgument(executablePath));

        foreach (var argument in arguments)
        {
            builder.Append(' ').Append(QuoteArgument(argument));
        }

        return builder.ToString();
    }

    private static string QuoteArgument(string argument)
    {
        if (string.IsNullOrEmpty(argument))
        {
            return "\"\"";
        }

        if (!argument.Any(ch => char.IsWhiteSpace(ch) || ch == '\\' || ch == '"'))
        {
            return argument;
        }

        var builder = new StringBuilder();
        builder.Append('"');

        var backslashCount = 0;
        foreach (var ch in argument)
        {
            if (ch == '\\')
            {
                backslashCount++;
                continue;
            }

            if (ch == '"')
            {
                builder.Append('\\', backslashCount * 2 + 1);
                builder.Append(ch);
                backslashCount = 0;
                continue;
            }

            if (backslashCount > 0)
            {
                builder.Append('\\', backslashCount);
                backslashCount = 0;
            }

            builder.Append(ch);
        }

        if (backslashCount > 0)
        {
            builder.Append('\\', backslashCount * 2);
        }

        builder.Append('"');
        return builder.ToString();
    }

    private static void ReleaseCurrentProcessJobHandle()
    {
        if (s_currentProcessJobHandle != IntPtr.Zero)
        {
            NativeMethods.CloseHandle(s_currentProcessJobHandle);
            s_currentProcessJobHandle = IntPtr.Zero;
        }
    }

    private static void ThrowWin32(string api)
    {
        var error = Marshal.GetLastWin32Error();
        throw new InvalidOperationException($"{api} failed with error code {error}");
    }

    private static class NativeMethods
    {
        public const int JobObjectExtendedLimitInformation = 9;

        public const uint JOB_OBJECT_LIMIT_AFFINITY = 0x00000010;
        public const uint JOB_OBJECT_LIMIT_BREAKAWAY_OK = 0x00000800;
        public const uint JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK = 0x00001000;
        public const uint CREATE_SUSPENDED = 0x00000004;
        public const uint INFINITE = 0xFFFFFFFF;
        public const uint WAIT_FAILED = 0xFFFFFFFF;
        public const int ERROR_ACCESS_DENIED = 5;
        public const int ERROR_INVALID_PARAMETER = 87;
        public const int ERROR_NOT_SUPPORTED = 50;

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        public struct STARTUPINFO
        {
            public uint cb;
            public string? lpReserved;
            public string? lpDesktop;
            public string? lpTitle;
            public uint dwX;
            public uint dwY;
            public uint dwXSize;
            public uint dwYSize;
            public uint dwXCountChars;
            public uint dwYCountChars;
            public uint dwFillAttribute;
            public uint dwFlags;
            public ushort wShowWindow;
            public ushort cbReserved2;
            public IntPtr lpReserved2;
            public IntPtr hStdInput;
            public IntPtr hStdOutput;
            public IntPtr hStdError;

            public static STARTUPINFO Create()
            {
                var info = new STARTUPINFO
                {
                    cb = (uint)Marshal.SizeOf<STARTUPINFO>()
                };
                return info;
            }
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct PROCESS_INFORMATION
        {
            public IntPtr hProcess;
            public IntPtr hThread;
            public uint dwProcessId;
            public uint dwThreadId;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct IO_COUNTERS
        {
            public ulong ReadOperationCount;
            public ulong WriteOperationCount;
            public ulong OtherOperationCount;
            public ulong ReadTransferCount;
            public ulong WriteTransferCount;
            public ulong OtherTransferCount;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct JOBOBJECT_BASIC_LIMIT_INFORMATION
        {
            public long PerProcessUserTimeLimit;
            public long PerJobUserTimeLimit;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSetSize;
            public UIntPtr MaximumWorkingSetSize;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint PriorityClass;
            public uint SchedulingClass;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        {
            public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
            public IO_COUNTERS IoInfo;
            public UIntPtr ProcessMemoryLimit;
            public UIntPtr JobMemoryLimit;
            public UIntPtr PeakProcessMemoryUsed;
            public UIntPtr PeakJobMemoryUsed;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true, EntryPoint = "CreateJobObjectW")]
        public static extern IntPtr CreateJobObjectW(IntPtr lpJobAttributes, string? lpName);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        public static extern bool CreateProcessW(
            string? lpApplicationName,
            StringBuilder lpCommandLine,
            IntPtr lpProcessAttributes,
            IntPtr lpThreadAttributes,
            bool bInheritHandles,
            uint dwCreationFlags,
            IntPtr lpEnvironment,
            string? lpCurrentDirectory,
            ref STARTUPINFO lpStartupInfo,
            out PROCESS_INFORMATION lpProcessInformation);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool QueryInformationJobObject(
            IntPtr hJob,
            int jobObjectInfoClass,
            IntPtr lpJobObjectInfo,
            uint cbJobObjectInfoLength,
            out uint lpReturnLength);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool SetInformationJobObject(
            IntPtr hJob,
            int jobObjectInfoClass,
            IntPtr lpJobObjectInfo,
            uint cbJobObjectInfoLength);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool CloseHandle(IntPtr hObject);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool IsProcessInJob(IntPtr processHandle, IntPtr jobHandle, out bool result);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern uint ResumeThread(IntPtr hThread);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);

        [DllImport("kernel32.dll", SetLastError = true)]
        public static extern bool GetExitCodeProcess(IntPtr processHandle, out uint exitCode);
    }
}
