# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Resolves the private state directory used by the cloud test entrypoint.
function Get-CloudStateDirectory {
    [CmdletBinding()]
    param()

    Join-Path (Split-Path -Parent $PSScriptRoot) '.state'
}

# Resolves the file that stores one cloud load test run.
function Get-CloudStatePath {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$RunId)

    if (
        $RunId -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$' -or
        $RunId.Contains('..')
    ) {
        throw "Invalid run ID '$RunId'. Use one path segment of at most 128 letters, digits, periods, underscores, or hyphens."
    }

    Join-Path (Get-CloudStateDirectory) "$RunId.json"
}

# Selects the only local run when the caller leaves -RunId unset.
function Resolve-CloudRunId {
    [CmdletBinding()]
    param([string]$RunId)

    if ($RunId) {
        return $RunId
    }

    $stateDirectory = Get-CloudStateDirectory
    $stateFiles = @(
        if (Test-Path -LiteralPath $stateDirectory -PathType Container) {
            Get-ChildItem -LiteralPath $stateDirectory -Filter '*.json' -File
        }
    )

    if ($stateFiles.Count -eq 1) {
        return [IO.Path]::GetFileNameWithoutExtension($stateFiles[0].Name)
    }

    if ($stateFiles.Count -eq 0) {
        throw 'No cloud load test state exists. Pass -RunId or run -Action Up.'
    }

    throw "Multiple cloud load test runs exist. Pass -RunId: $($stateFiles.BaseName -join ', ')."
}

# Atomically claims a run ID before Azure provisioning can begin.
function New-CloudState {
    [CmdletBinding()]
    param([Parameter(Mandatory)][object]$State)

    $stateDirectory = Get-CloudStateDirectory
    [void](New-Item -ItemType Directory -Path $stateDirectory -Force)
    $statePath = Get-CloudStatePath -RunId ([string]$State.runId)

    try {
        $stream = [IO.File]::Open(
            $statePath,
            [IO.FileMode]::CreateNew,
            [IO.FileAccess]::Write,
            [IO.FileShare]::None
        )
    }
    catch [IO.IOException] {
        if (Test-Path -LiteralPath $statePath -PathType Leaf) {
            throw "Cloud load test state already exists for run '$($State.runId)'. Choose another -RunId."
        }
        throw
    }

    $writer = $null
    try {
        $writer = [IO.StreamWriter]::new($stream, [Text.UTF8Encoding]::new($false))
        $json = $State | ConvertTo-Json -Depth 12
        $writer.Write($json)
        $writer.Dispose()
        $writer = $null
        $stream.Dispose()
        $stream = $null
    }
    catch {
        if ($null -ne $writer) {
            try {
                $writer.Dispose()
            }
            catch {
                Write-Warning "Could not close the cloud state writer: $_"
            }
        }
        if ($null -ne $stream) {
            try {
                $stream.Dispose()
            }
            catch {
                Write-Warning "Could not close the cloud state stream: $_"
            }
        }
        Remove-Item -LiteralPath $statePath -Force -ErrorAction SilentlyContinue
        throw
    }
}

# Atomically stores run state so a partial Azure deployment remains removable.
function Save-CloudState {
    [CmdletBinding()]
    param([Parameter(Mandatory)][object]$State)

    $stateDirectory = Get-CloudStateDirectory
    [void](New-Item -ItemType Directory -Path $stateDirectory -Force)
    $statePath = Get-CloudStatePath -RunId ([string]$State.runId)
    $temporaryPath = "$statePath.$PID.tmp"

    try {
        $State | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $temporaryPath -Encoding utf8NoBOM
        Move-Item -LiteralPath $temporaryPath -Destination $statePath -Force
    }
    finally {
        Remove-Item -LiteralPath $temporaryPath -Force -ErrorAction SilentlyContinue
    }
}

# Reads the state file for one run.
function Get-CloudState {
    [CmdletBinding()]
    param([string]$RunId)

    $resolvedRunId = Resolve-CloudRunId -RunId $RunId
    $statePath = Get-CloudStatePath -RunId $resolvedRunId
    if (-not (Test-Path -LiteralPath $statePath -PathType Leaf)) {
        throw "No cloud load test state exists for run '$resolvedRunId'."
    }

    Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
}

# Removes state only after the caller completes safe resource cleanup.
function Remove-CloudState {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$RunId)

    Remove-Item -LiteralPath (Get-CloudStatePath -RunId $RunId) -Force
}
