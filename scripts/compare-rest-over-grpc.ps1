# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

param(
    [Parameter(Mandatory)][string]$Base,
    [Parameter(Mandatory)][string]$Candidate
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Read-Instructions([string]$Prefix, [int]$Run) {
    $counts = @{}
    foreach ($bench in 'rog_router', 'rog_transcode', 'rog_workloads') {
        $report = Get-Content -Raw -LiteralPath "$Prefix-$bench-$Run.json" | ConvertFrom-Json -AsHashtable
        foreach ($entry in $report.entries) {
            $count = $entry.results.'gungraun.callgrind'.metrics.Ir.value
            if ($count -le 0) { throw "Invalid instruction count for $($entry.identity)" }
            $counts.Add($entry.identity, $count)
        }
    }
    return $counts
}

$runs = @(
    Read-Instructions $Base 1
    Read-Instructions $Base 2
    Read-Instructions $Candidate 1
    Read-Instructions $Candidate 2
)
$regressions = @()
foreach ($case in @(
    'rog_router/generated/shallow'
    'rog_router/generated/deep'
    'rog_router/generated/miss'
    'rog_transcode/request/unary/flat_query'
    'rog_transcode/request/unary/body_overlay'
    'rog_workloads/framing/encode/json_medium_128'
)) {
    $counts = foreach ($run in $runs) {
        if (!$run.ContainsKey($case)) { throw "Missing benchmark: $case" }
        $run[$case]
    }
    $high = [Math]::Max($counts[0], $counts[1])
    $low = [Math]::Min($counts[2], $counts[3])
    Write-Host "$case base=$($counts[0]),$($counts[1]) candidate=$($counts[2]),$($counts[3])"
    # Even the smallest candidate must exceed the largest baseline.
    if ($low -gt 1.10 * $high) { $regressions += $case }
}
if ($regressions.Count) {
    throw "Instruction count increased by more than 10%: $($regressions -join ', ')"
}
