# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# ============================================================================
# Process runner.
#
# Launches a single client command with retries. For each attempt it redirects
# stdout and stderr and begins draining both asynchronously *before* waiting, so
# a child that fills a pipe buffer can never deadlock. On timeout the whole
# process tree is killed and drained.
#
# Each attempt writes its CSV to its own temporary file. Only a fully successful
# attempt's rows are appended to the shared run file, so a killed or failed
# attempt never leaves a partial row behind.
#
# When an explicit processor set is requested (-Processors), the runner confines
# the client *process* inside a Windows Job Object whose per-group affinity limits
# it to that set (across processor groups when the set spans more than one). The
# Rust clients size their runtime from --workers and let the OS schedule those
# threads within the confined set, so they need no further coordination. The .NET
# client, lacking a way to cap its worker threads directly, otherwise self-limits
# on Windows by relaunching itself into its own worker-count Job Object; the
# launcher sets the environment variable below to tell it the process is already
# externally confined so it skips that self-relaunch and defers to our set.
# ============================================================================

# Environment variable telling the .NET client that its process is already confined
# to a processor set externally (by the Job Object below), so it must skip its own
# Windows self-relaunch into a worker-count Job Object. The Rust clients do not
# self-pin and ignore it.
#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$script:ExternalAffinityEnvVar = 'DOTNET_EXTERNAL_AFFINITY'

# Compiles the Job Object interop type once per session. The per-group affinity
# masks are built in C# so processor-index shifting uses native unsigned 64-bit
# math and the machine's processor-group topology is queried directly. The applied
# confinement is read back and verified before use.
function Add-JobObjectType {
    [CmdletBinding()]
    param()

    if (([System.Management.Automation.PSTypeName]'HlcJobObject').Type) { return }

    Add-Type -Language CSharp -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class HlcJobObject
{
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true, EntryPoint = "CreateJobObjectW")]
    private static extern IntPtr CreateJobObject(IntPtr lpJobAttributes, string lpName);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetInformationJobObject(IntPtr hJob, int infoClass, IntPtr lpInfo, uint cbInfo);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool QueryInformationJobObject(IntPtr hJob, int infoClass, IntPtr lpInfo, uint cbInfo, out uint returnLength);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr hObject);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern ushort GetActiveProcessorGroupCount();

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint GetActiveProcessorCount(ushort groupNumber);

    // JOBOBJECTINFOCLASS values. Class 11 controls which processor GROUPS the job's
    // processes may run in; class 14 refines the per-group processor mask within the
    // groups the job is assigned to.
    private const int JobObjectGroupInformation = 11;
    private const int JobObjectGroupInformationEx = 14;

    [StructLayout(LayoutKind.Sequential)]
    private struct GROUP_AFFINITY
    {
        public UIntPtr Mask;
        public ushort Group;
        public ushort Reserved0;
        public ushort Reserved1;
        public ushort Reserved2;
    }

    // Creates a Job Object confined to the given processors, expressed as flat
    // machine-wide logical processor indices (group 0's processors first, then
    // group 1's, and so on). The indices are mapped onto Windows processor groups
    // (each group holds up to 64 processors), and the job is confined in two steps:
    // its group MEMBERSHIP is limited to only the groups that contain a selected
    // processor (JobObjectGroupInformation), then the exact per-group processor mask
    // is applied within those groups (JobObjectGroupInformationEx). A set that spans
    // more than 64 processors (multiple groups) is therefore confined correctly.
    //
    // Both are set before any process is assigned, which is the sequence the API
    // requires (setting group affinity after assignment fails with
    // ERROR_INVALID_PARAMETER). The applied limits are then read back and verified,
    // so a host that does not honor the request fails loudly here rather than
    // silently running the process unconfined.
    public static IntPtr CreateAffinedJob(int[] processors)
    {
        if (processors == null || processors.Length == 0) { throw new ArgumentException("Processor set is empty."); }

        int groupCount = GetActiveProcessorGroupCount();
        if (groupCount <= 0) { throw new InvalidOperationException("The host reported no active processor groups (error " + Marshal.GetLastWin32Error() + ")."); }

        var sizes = new int[groupCount];
        var offsets = new int[groupCount];
        int total = 0;
        for (int g = 0; g < groupCount; g++)
        {
            offsets[g] = total;
            int count = (int)GetActiveProcessorCount((ushort)g);
            if (count <= 0) { throw new InvalidOperationException("GetActiveProcessorCount reported no processors for group " + g + " (error " + Marshal.GetLastWin32Error() + ")."); }
            sizes[g] = count;
            total += count;
        }

        var masks = new ulong[groupCount];
        foreach (int p in processors)
        {
            if (p < 0 || p >= total)
            {
                throw new ArgumentOutOfRangeException("processors", "Processor index " + p + " is outside the host range 0-" + (total - 1) + ".");
            }

            int group = 0;
            while (group < groupCount - 1 && p >= offsets[group] + sizes[group]) { group++; }
            masks[group] |= (1UL << (p - offsets[group]));
        }

        // Only the groups that actually contain a selected processor. Membership is
        // limited to exactly these, so the process cannot run in any other group.
        var selectedGroups = new List<int>();
        for (int g = 0; g < groupCount; g++) { if (masks[g] != 0UL) { selectedGroups.Add(g); } }

        IntPtr job = CreateJobObject(IntPtr.Zero, null);
        if (job == IntPtr.Zero) { throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateJobObject failed"); }

        try
        {
            SetGroupMembership(job, selectedGroups);
            SetGroupAffinity(job, selectedGroups, masks);
            VerifyGroupMembership(job, selectedGroups);
            VerifyGroupAffinity(job, selectedGroups, masks);
        }
        catch
        {
            CloseHandle(job);
            throw;
        }

        return job;
    }

    // Restricts the job's processor-group membership to exactly the given groups.
    private static void SetGroupMembership(IntPtr job, List<int> groups)
    {
        int size = sizeof(ushort) * groups.Count;
        IntPtr buffer = Marshal.AllocHGlobal(size);
        try
        {
            for (int i = 0; i < groups.Count; i++)
            {
                Marshal.WriteInt16(buffer, i * sizeof(ushort), unchecked((short)(ushort)groups[i]));
            }

            if (!SetInformationJobObject(job, JobObjectGroupInformation, buffer, (uint)size))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "SetInformationJobObject(JobObjectGroupInformation) failed");
            }
        }
        finally
        {
            Marshal.FreeHGlobal(buffer);
        }
    }

    // Applies the per-group processor mask within the (already restricted) groups.
    private static void SetGroupAffinity(IntPtr job, List<int> groups, ulong[] masks)
    {
        int entrySize = Marshal.SizeOf<GROUP_AFFINITY>();
        IntPtr buffer = Marshal.AllocHGlobal(entrySize * groups.Count);
        try
        {
            for (int i = 0; i < groups.Count; i++)
            {
                var affinity = new GROUP_AFFINITY { Mask = (UIntPtr)masks[groups[i]], Group = (ushort)groups[i] };
                Marshal.StructureToPtr(affinity, IntPtr.Add(buffer, entrySize * i), false);
            }

            if (!SetInformationJobObject(job, JobObjectGroupInformationEx, buffer, (uint)(entrySize * groups.Count)))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "SetInformationJobObject(JobObjectGroupInformationEx) failed");
            }
        }
        finally
        {
            Marshal.FreeHGlobal(buffer);
        }
    }

    // Confirms the job's group membership is exactly the requested set. A mismatch
    // means the host silently widened the confinement, so we treat it as a failure.
    private static void VerifyGroupMembership(IntPtr job, List<int> groups)
    {
        int capacity = groups.Count + 8;
        IntPtr buffer = Marshal.AllocHGlobal(sizeof(ushort) * capacity);
        try
        {
            uint returnLength;
            if (!QueryInformationJobObject(job, JobObjectGroupInformation, buffer, (uint)(sizeof(ushort) * capacity), out returnLength))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "QueryInformationJobObject(JobObjectGroupInformation) failed");
            }

            int returned = (int)(returnLength / sizeof(ushort));
            var seen = new HashSet<int>();
            for (int i = 0; i < returned; i++)
            {
                seen.Add((ushort)Marshal.ReadInt16(buffer, i * sizeof(ushort)));
            }

            if (seen.Count != groups.Count)
            {
                throw new InvalidOperationException("Job group-membership readback lists " + seen.Count + " group(s) but " + groups.Count + " were requested; the host did not confine the job to the requested processor groups.");
            }
            foreach (int g in groups)
            {
                if (!seen.Contains(g))
                {
                    throw new InvalidOperationException("Job group-membership readback is missing group " + g + "; the host did not confine the job to the requested processor groups.");
                }
            }
        }
        finally
        {
            Marshal.FreeHGlobal(buffer);
        }
    }

    // Confirms each selected group carries exactly the requested mask and that no
    // other group carries a nonzero mask (which would let the process leak onto
    // unselected processors).
    private static void VerifyGroupAffinity(IntPtr job, List<int> groups, ulong[] masks)
    {
        int entrySize = Marshal.SizeOf<GROUP_AFFINITY>();
        int capacity = groups.Count + 8;
        IntPtr buffer = Marshal.AllocHGlobal(entrySize * capacity);
        try
        {
            uint returnLength;
            if (!QueryInformationJobObject(job, JobObjectGroupInformationEx, buffer, (uint)(entrySize * capacity), out returnLength))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "QueryInformationJobObject(JobObjectGroupInformationEx) failed");
            }

            int returned = (int)(returnLength / entrySize);
            var seen = new Dictionary<int, ulong>();
            for (int i = 0; i < returned; i++)
            {
                var affinity = Marshal.PtrToStructure<GROUP_AFFINITY>(IntPtr.Add(buffer, entrySize * i));
                seen[affinity.Group] = (ulong)affinity.Mask;
            }

            foreach (int g in groups)
            {
                ulong applied;
                if (!seen.TryGetValue(g, out applied) || applied != masks[g])
                {
                    string got = seen.ContainsKey(g) ? ("0x" + applied.ToString("X")) : "absent";
                    throw new InvalidOperationException("Job affinity readback for group " + g + " is " + got + " but 0x" + masks[g].ToString("X") + " was requested; the host did not honor the requested processor confinement.");
                }
            }
            foreach (var entry in seen)
            {
                if (entry.Value != 0UL && !groups.Contains(entry.Key))
                {
                    throw new InvalidOperationException("Job affinity readback shows unexpected processors in group " + entry.Key + " (0x" + entry.Value.ToString("X") + "); the host did not confine the process as requested.");
                }
            }
        }
        finally
        {
            Marshal.FreeHGlobal(buffer);
        }
    }

    public static void AssignProcess(IntPtr job, IntPtr process)
    {
        if (!AssignProcessToJobObject(job, process))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "AssignProcessToJobObject failed");
        }
    }

    public static void Close(IntPtr job)
    {
        if (job != IntPtr.Zero) { CloseHandle(job); }
    }
}
'@
}

function Invoke-ClientProcess {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][pscustomobject]$Command,
        [Parameter(Mandatory)][string]$SharedCsvPath,
        [Parameter(Mandatory)][int]$TimeoutSeconds,
        [Parameter(Mandatory)][AllowEmptyString()][string]$Name,
        [int]$MaxAttempts = 3,
        [int[]]$WindowsProcessors = @()
    )

    $usesJobObject = $IsWindows -and $WindowsProcessors.Count -gt 0
    if ($usesJobObject) { Add-JobObjectType }

    $attempt = 1
    while ($attempt -le $MaxAttempts) {
        $attemptCsv = Join-Path ([System.IO.Path]::GetTempPath()) ("hlc_" + [Guid]::NewGuid().ToString('N') + ".csv")
        $process = $null
        $jobHandle = [IntPtr]::Zero
        try {
            $startInfo = [System.Diagnostics.ProcessStartInfo]::new()
            $startInfo.FileName = $Command.FileName
            foreach ($token in $Command.ArgumentList) { $startInfo.ArgumentList.Add([string]$token) }
            $startInfo.ArgumentList.Add('--csv-output')
            $startInfo.ArgumentList.Add($attemptCsv)
            $startInfo.UseShellExecute = $false
            $startInfo.RedirectStandardOutput = $true
            $startInfo.RedirectStandardError = $true
            $startInfo.CreateNoWindow = $true
            if ($usesJobObject) {
                $startInfo.EnvironmentVariables[$script:ExternalAffinityEnvVar] = '1'
            }

            # Build and self-verify the affinity job before the process exists, so a
            # host that does not honor the requested confinement fails here (before any
            # work runs) and the process is never started unconfined.
            if ($usesJobObject) {
                $jobHandle = [HlcJobObject]::CreateAffinedJob($WindowsProcessors)
            }

            $process = [System.Diagnostics.Process]::new()
            $process.StartInfo = $startInfo
            $process.Start() | Out-Null

            # Assign to the pre-built job immediately after start. Any startup work in
            # the tiny Start->Assign window is absorbed by the warmup phase.
            if ($usesJobObject) {
                [HlcJobObject]::AssignProcess($jobHandle, $process.Handle)
            }

            # Begin draining both pipes before waiting to avoid buffer deadlock.
            $stdoutTask = $process.StandardOutput.ReadToEndAsync()
            $stderrTask = $process.StandardError.ReadToEndAsync()

            $exited = $process.WaitForExit($TimeoutSeconds * 1000)
            if (-not $exited) {
                try { $process.Kill($true) } catch { }
                $process.WaitForExit()
            }

            $stderr = $stderrTask.GetAwaiter().GetResult()
            $null = $stdoutTask.GetAwaiter().GetResult()

            if ($exited -and $process.ExitCode -eq 0) {
                $addedResult = Add-CsvResult -SharedPath $SharedCsvPath -TempPath $attemptCsv -Name $Name
                if ($addedResult) {
                    Write-Host 'done'
                    return $true
                }
                Write-Host "empty result (attempt $attempt)..." -NoNewline
            }
            elseif (-not $exited) {
                Write-Host "timeout (attempt $attempt)..." -NoNewline
            }
            else {
                Write-Host "failed (exit $($process.ExitCode), attempt $attempt)..." -NoNewline
                if ($stderr.Trim()) {
                    Write-Host ''
                    Write-Host "    $($stderr.Trim())" -ForegroundColor Red
                    Write-Host '    ' -NoNewline
                }
            }
        }
        catch {
            Write-Host "error (attempt $attempt): $($_.Exception.Message)..." -NoNewline
        }
        finally {
            if ($jobHandle -ne [IntPtr]::Zero) { [HlcJobObject]::Close($jobHandle) }
            if ($process) {
                # Guard against leaving an unconfined process running if an exception
                # (for example a Job Object assignment failure) escaped after start.
                try { if (-not $process.HasExited) { $process.Kill($true); $process.WaitForExit() } } catch { }
                $process.Dispose()
            }
            if (Test-Path -LiteralPath $attemptCsv) { Remove-Item -LiteralPath $attemptCsv -Force -ErrorAction SilentlyContinue }
        }

        $attempt++
    }

    Write-Host "failed after $MaxAttempts attempts"
    $false
}

# Runs a single foreground process to completion, optionally confined to a Windows
# processor set via a Job Object. Unlike Invoke-ClientProcess this is for long-lived
# interactive processes (for example the load server): output streams straight to
# the inherited console, Ctrl+C reaches the child, and there are no retries, output
# capture, or timeout. Returns the child's exit code.
#
# When a processor set is requested on Windows, the job is built and self-verified
# before the process starts (so a host that does not honor the confinement fails
# before any work runs), and the process is assigned to it immediately after start.
# Every platform uses the same ProcessStartInfo launch path; only Windows Job Object
# confinement is conditional.
function Invoke-AffinedProcess {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [string[]]$ArgumentList = @(),
        [int[]]$WindowsProcessors = @()
    )

    $usesJobObject = $IsWindows -and $WindowsProcessors.Count -gt 0
    if ($usesJobObject) { Add-JobObjectType }

    $startInfo = [System.Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $FilePath
    foreach ($token in $ArgumentList) { $startInfo.ArgumentList.Add([string]$token) }
    # No redirection: the child inherits this console so its output streams live and
    # Ctrl+C is delivered to it. UseShellExecute must be false when assigning a Job
    # Object, and using the same launch path everywhere keeps exit-code behavior aligned.
    $startInfo.UseShellExecute = $false

    $process = $null
    $jobHandle = [IntPtr]::Zero
    try {
        if ($usesJobObject) {
            $jobHandle = [HlcJobObject]::CreateAffinedJob($WindowsProcessors)
        }

        $process = [System.Diagnostics.Process]::new()
        $process.StartInfo = $startInfo
        $process.Start() | Out-Null

        if ($usesJobObject) {
            [HlcJobObject]::AssignProcess($jobHandle, $process.Handle)
        }

        $process.WaitForExit()
        return $process.ExitCode
    }
    finally {
        if ($jobHandle -ne [IntPtr]::Zero) { [HlcJobObject]::Close($jobHandle) }
        if ($process) {
            # Guard against leaving an unconfined process running if an exception
            # (for example a Job Object assignment failure) escaped after start.
            try { if (-not $process.HasExited) { $process.Kill($true); $process.WaitForExit() } } catch { }
            $process.Dispose()
        }
    }
}
