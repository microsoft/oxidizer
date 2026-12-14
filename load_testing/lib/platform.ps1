# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# ============================================================================
# Platform helpers.
#
# Pure functions that describe the host and translate an affinity request into
# the platform-appropriate mechanism. Two modes are supported:
#
#   * Automatic (no -Processors): on Linux the launcher pins the process to the
#     first <worker-count> processor IDs allowed by the process's effective
#     affinity via a `taskset` prefix. On Windows the
#     launcher imposes nothing: the Rust clients size their runtime from --workers
#     and let the OS schedule those threads across the host, while the .NET client
#     self-limits to the worker count by relaunching into its own Job Object.
#   * Explicit (-Processors "0-9"): confine the process to exactly that set. On
#     Linux this is `taskset --cpu-list <set>`; on Windows the process runner starts
#     the client inside a Job Object whose per-group affinity confines it to that
#     set, spanning multiple processor groups when the set exceeds 64 processors.
#     The .NET client is told (via DOTNET_EXTERNAL_AFFINITY) to skip its own
#     self-limiting and defer to this set; the Rust clients size to --workers and
#     the OS schedules within it. Keep --workers within the pinned set (a larger
#     sweep is warned about).
# ============================================================================

#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Get-ExeExtension {
    [CmdletBinding()]
    param()
    if ($IsWindows) { '.exe' } else { '' }
}

# Resolves the architecture directory populated by build.ps1 on the current host.
function Get-HostArchitectureName {
    [CmdletBinding()]
    param()

    switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture) {
        X64 { 'x64' }
        Arm64 { 'arm64' }
        default { throw "Unsupported host architecture: $_" }
    }
}

# Resolves the platform-specific executable directory while keeping shared scripts at bin root.
function Get-PlatformBinDir {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Root)

    Join-Path (Join-Path $Root 'bin') (Get-HostArchitectureName)
}

function Get-ProcessorCount {
    [CmdletBinding()]
    param()

    # PowerShell 7.6 runs on .NET 9+, where a Windows process spans all processor
    # groups by default and [Environment]::ProcessorCount is the machine-wide total
    # across groups. That matches the flat index space the Job Object affinity
    # mapping uses.
    [Environment]::ProcessorCount
}

# Parses a processor-set specification into a sorted, de-duplicated list of
# processor indices. Accepts singletons and inclusive ranges in any mix, e.g.
# "0-9", "3", or "0-3,8,10-11".
function ConvertTo-ProcessorList {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Spec)

    $set = [System.Collections.Generic.SortedSet[int]]::new()
    foreach ($part in ($Spec -split ',')) {
        $trimmed = $part.Trim()
        if (-not $trimmed) { continue }

        if ($trimmed -match '^\d+$') {
            [void]$set.Add([int]$trimmed)
        }
        elseif ($trimmed -match '^(\d+)\s*-\s*(\d+)$') {
            $low = [int]$Matches[1]
            $high = [int]$Matches[2]
            if ($high -lt $low) { throw "Invalid processor range '$trimmed': start is greater than end." }
            for ($i = $low; $i -le $high; $i++) { [void]$set.Add($i) }
        }
        else {
            throw "Invalid processor specification '$trimmed'. Use forms like '0-9', '3', or '0-3,8,10-11'."
        }
    }

    if ($set.Count -eq 0) { throw "Processor specification '$Spec' selects no processors." }
    , ([int[]]$set)
}

# Rejects a processor index that does not exist on this host. Windows Job Object
# affinity spans multiple processor groups (via JobObjectGroupInformationEx), so a
# flat index is validated against the machine-wide logical processor count rather
# than a single group. Under PowerShell 7.6 (.NET 9+) the process spans every
# processor group by default, so [Environment]::ProcessorCount is that machine-wide
# total.
function Assert-ProcessorsWithinHost {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][int[]]$Processors,
        [int]$ProcessorCount = (Get-ProcessorCount)
    )

    foreach ($p in $Processors) {
        if ($p -lt 0) { throw "Processor index $p is negative." }
        if ($p -ge $ProcessorCount) {
            throw "Processor index $p is out of range; this host has $ProcessorCount logical processor(s) (valid indices 0-$($ProcessorCount - 1))."
        }
    }
}

# Reads the processor IDs available to this Linux process from procfs.
function Get-AllowedLinuxProcessors {
    [CmdletBinding()]
    param()

    $statusPath = "/proc/$PID/status"
    $allowedLine = Select-String -LiteralPath $statusPath -Pattern '^Cpus_allowed_list:\s*(.+)$' -List
    if (-not $allowedLine -or [string]::IsNullOrWhiteSpace($allowedLine.Matches[0].Groups[1].Value)) {
        throw "Cannot determine the Linux processor IDs allowed to process $PID."
    }

    ConvertTo-ProcessorList -Spec $allowedLine.Matches[0].Groups[1].Value
}

# Returns a processor-affinity wrapper for the given worker count, or $null when
# the host needs none. The wrapper is @{ FileName; PrefixArgs = @(...) } and is
# prepended to the real command (FileName + its own arguments) at launch time.
function Get-AffinityWrapper {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][int]$Workers,
        [int]$ProcessorCount = (Get-ProcessorCount)
    )

    if ($IsWindows) {
        # Automatic mode adds no launcher-side Windows pinning: the Rust clients
        # size their runtime from --workers, and the .NET client self-limits to the
        # worker count via its own Job Object. Either way there is no wrapper.
        return $null
    }

    # The effective affinity can be restricted to a noncontiguous or non-zero-based
    # CPU set by the parent process or a cpuset. Select concrete IDs from that set
    # instead of deriving IDs from the processor count.
    [int[]]$allowedProcessors = Get-AllowedLinuxProcessors
    $selectedCount = [Math]::Min($Workers, $allowedProcessors.Count)
    if ($selectedCount -lt 1) {
        throw 'Cannot select a Linux processor for automatic affinity.'
    }
    if ($Workers -gt $allowedProcessors.Count) {
        Write-Warning "Requested $Workers workers but only $($allowedProcessors.Count) processor(s) are allowed to this process; pinning to the allowed set."
    }
    $cpuList = ($allowedProcessors | Select-Object -First $selectedCount) -join ','

    @{
        FileName   = 'taskset'
        PrefixArgs = @('--cpu-list', $cpuList)
    }
}

# Resolves the affinity for one process launch into a platform-neutral plan:
#
#   @{
#     LinuxWrapper      = @{ FileName; PrefixArgs } | $null  # command prefix (Linux)
#     WindowsProcessors = [int[]]                            # Job Object set (Windows); empty = none
#     Display           = '<human-readable>'                 # for -DryRun
#   }
#
# When -Processors is supplied the process is confined to exactly that set on both
# platforms and -Workers is not used for pinning. Otherwise the automatic behavior
# is used: a taskset prefix for the first -Workers processors on Linux, and no
# Windows pinning (so -Workers is only consulted for Linux automatic mode).
function Get-AffinityPlan {
    [CmdletBinding()]
    param(
        [int]$Workers = 0,
        [AllowNull()][AllowEmptyString()][string]$Processors,
        [int]$ProcessorCount = (Get-ProcessorCount)
    )

    if (-not [string]::IsNullOrWhiteSpace($Processors)) {
        $list = ConvertTo-ProcessorList -Spec $Processors
        $count = $list.Count
        $noun = if ($count -eq 1) { 'processor' } else { 'processors' }
        if ($IsWindows) {
            Assert-ProcessorsWithinHost -Processors $list -ProcessorCount $ProcessorCount
            return @{ LinuxWrapper = $null; WindowsProcessors = $list; Display = "$Processors ($count $noun, Windows Job Object)" }
        }
        return @{
            LinuxWrapper      = @{ FileName = 'taskset'; PrefixArgs = @('--cpu-list', ($list -join ',')) }
            WindowsProcessors = @()
            Display           = "$Processors ($count $noun, taskset)"
        }
    }

    if ($IsWindows) {
        return @{ LinuxWrapper = $null; WindowsProcessors = @(); Display = 'auto (no launcher pinning; client-managed)' }
    }

    $wrapper = Get-AffinityWrapper -Workers $Workers -ProcessorCount $ProcessorCount
    @{ LinuxWrapper = $wrapper; WindowsProcessors = @(); Display = "auto ($($wrapper.PrefixArgs[-1]))" }
}
