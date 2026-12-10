# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

<#
.SYNOPSIS
    Single entrypoint for running HTTP load tests.

.DESCRIPTION
    Resolves an optional named preset plus optional overrides into one or more
    load-test runs and executes them against a server. Presets live in
    lib/presets.ps1 and the engine lives under lib/; operators normally only
    interact with this file.

    The preset is optional: with no -Preset, the baseline defaults are used and
    any inline overrides (e.g. -Workers, -Concurrency, -Duration) are applied to
    a single run. Pass -Name to label that run so its output CSV is easy to
    identify (files are named result_<name>_<id>_<timestamp>.csv). The name is
    also written as a leading "name" column in every CSV row, so result files
    from different experiments stay attributable after they are merged.

    Pass -RustBin and/or -DotnetBin to run a specific client build instead of the
    copy in bin/ (handy for comparing builds). -RustBin covers every Rust client
    flavor because they share one binary.

    If -Clients is omitted, the client is fetch-with-tokio. On Windows,
    arty-with-winhttp is also available.

    Any tokens after a literal -- are passed verbatim to the load client via
    -ExtraArgs (engine-owned flags such as --duration are rejected).

    Run with no arguments (or -ListPresets) to list the available presets.

.EXAMPLE
    ./client.ps1

.EXAMPLE
    ./client.ps1 -ListPresets

.EXAMPLE
    ./client.ps1 -Server https://host:8080 -Preset concurrency -Clients fetch-with-tokio,reqwest

.EXAMPLE
    ./client.ps1 -Server https://host:8080 -Preset workers -Clients fetch-with-tokio,dotnet -DryRun

.EXAMPLE
    ./client.ps1 -Server https://host:8080 -Preset workers -Clients fetch-with-tokio -Processors 0-9

.EXAMPLE
    ./client.ps1 -Server https://host:8080 -Workers 8 -Concurrency 200 -Duration 15 -Clients reqwest -Name baseline-8w

.EXAMPLE
    ./client.ps1 -Server https://host:8080 -Preset workers -Clients fetch-with-tokio -Name pr123 -RustBin ..\target\release\http_load_client.exe

.EXAMPLE
    ./client.ps1 -Server https://host:8080 -Workers 8 -Concurrency 200 -Duration 15 -Clients fetch-with-tokio -- --task-spawn per-task
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [string]$Server,

    [string]$Preset,

    [int]$Workers,
    [int]$WorkersMin,
    [int]$WorkersMax,
    [int]$WorkersStep,

    [int]$Concurrency,
    [int]$ConcurrencyMin,
    [int]$ConcurrencyMax,
    [int]$ConcurrencyStep,

    [int]$Duration,
    [int]$RequestsPerTask,
    [double]$Rate,
    [int]$Warmup,

    [string[]]$Example,
    [string]$ClientSharing,
    [string]$Pipeline,
    [string]$Compression,
    [string]$Protocol,

    [int]$Repeat,
    [int]$TimeoutSeconds,
    [string]$Name,
    [string[]]$Clients,
    [string]$Processors,

    # Include server processor, memory and transport measurements in each result row.
    [switch]$MeasureServer,

    [string]$RustBin,
    [string]$DotnetBin,
    [string]$OutputDir,

    [switch]$DryRun,

    [switch]$ListPresets,

    [Parameter(ValueFromRemainingArguments)]
    [string[]]$ExtraArgs
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Load the engine. Every library file defines functions (plus one module-scoped
# constant) with no load-time side effects, so dot-source order does not matter.
$libDir = Join-Path $PSScriptRoot 'lib'
foreach ($module in Get-ChildItem -LiteralPath $libDir -Filter '*.ps1' | Sort-Object Name) {
    . $module.FullName
}

# With no arguments (or an explicit -ListPresets), show the catalog and exit.
if ($PSBoundParameters.Count -eq 0 -or $ListPresets) {
    Show-PresetCatalog
    return
}

if (-not $Server) {
    throw 'The -Server parameter is required. Run client.ps1 with no arguments (or -ListPresets) to list the available presets.'
}

# Collect only the overrides the operator actually supplied.
$overrideNames = @(
    'Workers', 'WorkersMin', 'WorkersMax', 'WorkersStep',
    'Concurrency', 'ConcurrencyMin', 'ConcurrencyMax', 'ConcurrencyStep',
    'Duration', 'RequestsPerTask', 'Rate', 'Warmup',
    'Example', 'ClientSharing', 'Pipeline', 'Compression', 'Protocol',
    'Repeat', 'TimeoutSeconds', 'Name', 'Clients', 'Processors', 'MeasureServer', 'ExtraArgs'
)
$overrides = @{}
foreach ($paramName in $overrideNames) {
    if ($PSBoundParameters.ContainsKey($paramName)) { $overrides[$paramName] = $PSBoundParameters[$paramName] }
}

$plan = Resolve-RunPlan -Server $Server -PresetName $Preset -Overrides $overrides

# Optionally point specific client binaries at a custom build (e.g. to compare
# builds without recopying into bin/). -RustBin covers every Rust flavour.
$binaryOverrides = Resolve-BinaryOverrides -RustBin $RustBin -DotnetBin $DotnetBin

$binDir = Get-PlatformBinDir -Root $PSScriptRoot
$resultsRoot = if ($OutputDir) { $OutputDir } else { Join-Path $PSScriptRoot 'results' }
$failures = Invoke-LoadPlan -Plan $plan -BinDir $binDir -BaseDir $PSScriptRoot `
    -ResultsRoot $resultsRoot -BinaryOverrides $binaryOverrides -DryRun:$DryRun

if ($failures -gt 0) { exit 1 }
