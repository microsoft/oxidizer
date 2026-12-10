# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# ============================================================================
# Engine.
#
# Orchestrates a resolved run plan: for each run it allocates a ScenarioId and
# output file, expands the sweep, selects eligible clients per combination, and
# runs them. It also renders the plan for -DryRun and the preset catalog for
# -ListPresets without allocating any GUIDs, directories or files.
# ============================================================================

#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Show-PresetCatalog {
    [CmdletBinding()]
    param([hashtable]$Catalog = (Get-PresetCatalog))

    Write-Host 'Available presets:'
    Write-Host ''
    foreach ($name in ($Catalog.Keys | Sort-Object)) {
        $preset = $Catalog[$name]
        Write-Host ("  {0}" -f $name) -ForegroundColor Cyan
        Write-Host ("      {0}" -f $preset.Description)
        if ($preset.ContainsKey('Vary')) {
            Write-Host ("      Varies {0}: {1}" -f $preset.Vary.Key, ($preset.Vary.Values -join ', '))
        }
    }
    Write-Host ''
    Write-Host 'Run one with:  ./client.ps1 -Server <url> -Preset <name>'
}

function Format-CommandForDisplay {
    [CmdletBinding()]
    param([Parameter(Mandatory)][pscustomobject]$Command)

    $render = { param($token) if ($token -match '\s') { '"' + $token + '"' } else { $token } }
    $parts = @($Command.FileName) + @($Command.ArgumentList | ForEach-Object { & $render $_ })
    $parts -join ' '
}

# An empty extension is required for executable names on Linux.
function Get-ClientExecutablePath {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][pscustomobject]$Client,
        [Parameter(Mandatory)][string]$BinDir,
        [Parameter(Mandatory)][AllowEmptyString()][string]$ExeExtension,
        [hashtable]$BinaryOverrides = @{}
    )
    if ($BinaryOverrides.ContainsKey($Client.Binary)) {
        return $BinaryOverrides[$Client.Binary]
    }
    Join-Path $BinDir ("{0}{1}" -f $Client.Binary, $ExeExtension)
}

function Write-RunDryRun {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][pscustomobject]$Spec,
        [Parameter(Mandatory)][array]$Clients,
        [Parameter(Mandatory)][string]$BinDir,
        [Parameter(Mandatory)][AllowEmptyString()][string]$ExeExtension,
        [hashtable]$BinaryOverrides = @{}
    )

    $combos = Expand-RunCombos -Spec $Spec
    $execution = if ($Spec.ExecutionMode -eq 'duration') { "duration $($Spec.Duration)s" } else { "requests-per-task $($Spec.RequestsPerTask)" }

    $firstCombo = $combos[0]
    $affinity = Get-AffinityPlan -Workers $firstCombo.Workers -Processors $Spec.Processors

    Write-Host ("=== {0} ===" -f $Spec.Name) -ForegroundColor Yellow
    Write-Host ("  Workers      : {0}..{1} step {2}" -f $Spec.WorkersMin, $Spec.WorkersMax, $Spec.WorkersStep)
    if ($null -eq $Spec.Rate) {
        Write-Host ("  Concurrency  : {0}..{1} step {2}" -f $Spec.ConcurrencyMin, $Spec.ConcurrencyMax, $Spec.ConcurrencyStep)
    }
    else {
        Write-Host ("  Offered rate : {0} requests/sec" -f $Spec.Rate)
    }
    Write-Host ("  Examples     : {0}" -f ($Spec.Example -join ', '))
    Write-Host ("  Execution    : {0}, warmup {1}s, timeout {2}s, repeat {3}" -f $execution, $Spec.Warmup, $Spec.TimeoutSeconds, $Spec.Repeat)
    Write-Host ("  Sharing      : {0} | Pipeline: {1} | Compression: {2} | Protocol: {3}" -f $Spec.ClientSharing, $Spec.Pipeline, $Spec.Compression, $Spec.Protocol)
    Write-Host ("  Affinity     : {0}" -f $affinity.Display)
    Write-Host ("  Server stats : {0}" -f $(if ($Spec.MeasureServer) { 'included' } else { 'not requested' }))
    Write-Host ("  Invocations  : {0} combos x eligible clients" -f $combos.Count)

    foreach ($client in $Clients) {
        $reason = Get-ClientSkipReason -Client $client -Server $Spec.Server -Protocol $Spec.Protocol -Pipeline $Spec.Pipeline -Compression $Spec.Compression -ClientSharing $Spec.ClientSharing -Example $firstCombo.Example -Rate $Spec.Rate -MeasureServer $Spec.MeasureServer
        if ($reason) {
            Write-Host ("  - {0}: SKIP ({1})" -f $client.Name, $reason) -ForegroundColor DarkYellow
            continue
        }
        $exe = Get-ClientExecutablePath -Client $client -BinDir $BinDir -ExeExtension $ExeExtension -BinaryOverrides $BinaryOverrides
        $command = New-ClientCommand -Spec $Spec -Combo $firstCombo -Client $client -ExecutablePath $exe -ScenarioId '<scenario-id>' -AffinityWrapper $affinity.LinuxWrapper
        $suffix = if ($affinity.WindowsProcessors.Count -gt 0) { "   [Job Object affinity: $($Spec.Processors)]" } else { '' }
        Write-Host ("  - {0}:" -f $client.Name) -ForegroundColor Green
        Write-Host ("      {0} --csv-output <output>{1}" -f (Format-CommandForDisplay -Command $command), $suffix)
    }

    $null = Write-CapabilityFilterWarning -Report (Get-RunCapabilityReport -Spec $Spec -Clients $Clients -Combos $combos)
    Write-Host ''
}

# Evaluates the capability matrix for every (client, combination) pair and
# reports, per client, how many combinations it will run versus skip and why.
# The engine uses this to warn the operator up front (and again at the end)
# whenever the matrix filters anything out, so a shorter-than-expected result set
# is never a silent surprise.
function Get-RunCapabilityReport {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][pscustomobject]$Spec,
        [Parameter(Mandatory)][array]$Clients,
        [Parameter(Mandatory)][array]$Combos
    )

    foreach ($client in $Clients) {
        $ran = 0
        $skipped = 0
        $reasons = [ordered]@{}
        foreach ($combo in $Combos) {
            $reason = Get-ClientSkipReason -Client $client -Server $Spec.Server -Protocol $Spec.Protocol -Pipeline $Spec.Pipeline -Compression $Spec.Compression -ClientSharing $Spec.ClientSharing -Example $combo.Example -Rate $Spec.Rate -MeasureServer $Spec.MeasureServer
            if ($reason) {
                $skipped++
                $reasons[$reason] = $true
            }
            else {
                $ran++
            }
        }
        [pscustomobject]@{
            Name    = $client.Name
            Ran     = $ran
            Skipped = $skipped
            Total   = $Combos.Count
            Reasons = @($reasons.Keys)
        }
    }
}

# Emits a clear warning block for any client the capability matrix filters out.
# Returns the total number of skipped (client, combination) pairs so callers can
# reiterate the count at the end of a run.
function Write-CapabilityFilterWarning {
    [CmdletBinding()]
    param([Parameter(Mandatory)][array]$Report)

    $affected = @($Report | Where-Object { $_.Skipped -gt 0 })
    if ($affected.Count -eq 0) { return 0 }

    Write-Warning 'Capability filter: the following clients cannot honour part of the requested configuration and will be skipped:'
    foreach ($item in $affected) {
        $reasonText = $item.Reasons -join '; '
        if ($item.Ran -eq 0) {
            Write-Warning ("  {0}: EXCLUDED from this run (0/{1} combos) - {2}" -f $item.Name, $item.Total, $reasonText)
        }
        else {
            Write-Warning ("  {0}: {1}/{2} combos skipped - {3}" -f $item.Name, $item.Skipped, $item.Total, $reasonText)
        }
    }

    ($affected | Measure-Object -Property Skipped -Sum).Sum
}

function Invoke-SingleRun {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][pscustomobject]$Spec,
        [Parameter(Mandatory)][array]$Clients,
        [Parameter(Mandatory)][string]$BinDir,
        [Parameter(Mandatory)][AllowEmptyString()][string]$ExeExtension,
        [Parameter(Mandatory)][string]$ResultsRoot,
        [hashtable]$BinaryOverrides = @{}
    )

    $combos = Expand-RunCombos -Spec $Spec
    $capabilityReport = @(Get-RunCapabilityReport -Spec $Spec -Clients $Clients -Combos $combos)
    $runnablePairs = ($capabilityReport | Measure-Object -Property Ran -Sum).Sum

    if ($runnablePairs -eq 0) {
        Write-Host ("=== {0} ===" -f $Spec.Name) -ForegroundColor Yellow
        $null = Write-CapabilityFilterWarning -Report $capabilityReport
        Write-Warning ("No client can honour any requested combination in run '{0}'." -f $Spec.Name)
        Write-Host ''
        return 1
    }

    $scenarioId = [Guid]::NewGuid().ToString()
    $outputFile = New-OutputFile -ResultsRoot $ResultsRoot -Name $Spec.Name -ScenarioId $scenarioId

    Write-Host ("=== {0} ===" -f $Spec.Name) -ForegroundColor Yellow
    Write-Host ("  Server      : {0}" -f $Spec.Server)
    Write-Host ("  Output      : {0}" -f $outputFile)
    Write-Host ("  Scenario ID : {0}" -f $scenarioId)
    if (-not [string]::IsNullOrWhiteSpace($Spec.Processors)) {
        $headerAffinity = Get-AffinityPlan -Workers $combos[0].Workers -Processors $Spec.Processors
        Write-Host ("  Processors  : {0}" -f $headerAffinity.Display)
    }
    if ($Spec.MeasureServer) {
        $without = @($Clients | Where-Object { -not $_.SupportsServerMeasurement })
        Write-Host '  Server stats: included'
        if ($without.Count -gt 0) {
            Write-Warning ("Server stats unsupported by {0}; those rows report server columns as n/a." -f (($without.Name) -join ', '))
        }
    }
    Write-Host '-------------------------------------------'

    # Report capability-based skips once, up front, so a filtered-down result set
    # is visible before any time is spent running.
    $capabilitySkips = Write-CapabilityFilterWarning -Report $capabilityReport

    $failures = 0

    foreach ($combo in $combos) {
        $affinity = Get-AffinityPlan -Workers $combo.Workers -Processors $Spec.Processors
        Write-Host ("[W:{0} C:{1} E:{2} #{3}] Running..." -f $combo.Workers, $combo.Concurrency, $combo.Example, $combo.RepeatIndex)

        foreach ($client in $Clients) {
            # Capability skips were already reported by the up-front summary above,
            # so here we simply pass over the incompatible combinations quietly.
            $reason = Get-ClientSkipReason -Client $client -Server $Spec.Server -Protocol $Spec.Protocol -Pipeline $Spec.Pipeline -Compression $Spec.Compression -ClientSharing $Spec.ClientSharing -Example $combo.Example -Rate $Spec.Rate -MeasureServer $Spec.MeasureServer
            if ($reason) { continue }

            $exe = Get-ClientExecutablePath -Client $client -BinDir $BinDir -ExeExtension $ExeExtension -BinaryOverrides $BinaryOverrides
            if (-not (Test-Path -LiteralPath $exe)) {
                Write-Warning ("Skipping {0}: binary not found at {1}" -f $client.Name, $exe)
                $failures++
                continue
            }

            $command = New-ClientCommand -Spec $Spec -Combo $combo -Client $client -ExecutablePath $exe -ScenarioId $scenarioId -AffinityWrapper $affinity.LinuxWrapper
            Write-Host ("  > {0}..." -f $client.Name) -NoNewline
            $ok = Invoke-ClientProcess -Command $command -SharedCsvPath $outputFile -TimeoutSeconds $Spec.TimeoutSeconds -WindowsProcessors $affinity.WindowsProcessors -Name $Spec.Name
            if (-not $ok) { $failures++ }
        }
    }

    Write-Host ("Completed {0}. Results: {1}" -f $Spec.Name, $outputFile)
    if ($capabilitySkips -gt 0) {
        Write-Warning ("Capability filter skipped {0} client/combination pair(s) in run '{1}' (see summary above)." -f $capabilitySkips, $Spec.Name)
    }
    Write-Host ''
    $failures
}

function Invoke-LoadPlan {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][array]$Plan,
        [Parameter(Mandatory)][string]$BinDir,
        [Parameter(Mandatory)][string]$BaseDir,
        [string]$ResultsRoot,
        [hashtable]$BinaryOverrides = @{},
        [switch]$DryRun
    )

    $exeExtension = Get-ExeExtension
    $resultsRoot = if ($ResultsRoot) { $ResultsRoot } else { Get-ResultsRoot -BaseDir $BaseDir }
    $totalFailures = 0

    foreach ($spec in $Plan) {
        $clients = @(Select-Clients -RequestedNames $spec.Clients)
        if ($clients.Count -eq 0) {
            Write-Warning ("No eligible clients for run '{0}' on this platform." -f $spec.Name)
            # A run that never executes any client is a failure, not a silent success:
            # count it so the aggregate exit status reflects that nothing ran.
            if (-not $DryRun) { $totalFailures++ }
            continue
        }

        if ($DryRun) {
            Write-RunDryRun -Spec $spec -Clients $clients -BinDir $BinDir -ExeExtension $exeExtension -BinaryOverrides $BinaryOverrides
        }
        else {
            $totalFailures += Invoke-SingleRun -Spec $spec -Clients $clients -BinDir $BinDir -ExeExtension $exeExtension -ResultsRoot $resultsRoot -BinaryOverrides $BinaryOverrides
        }
    }

    if (-not $DryRun -and $totalFailures -gt 0) {
        Write-Warning ("{0} client invocation(s) failed. See output above." -f $totalFailures)
    }

    $totalFailures
}
