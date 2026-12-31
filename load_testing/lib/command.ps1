# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# ============================================================================
# Command construction.
#
# Builds the launch command for one (client, combination) pair as a structured
# FileName + ArgumentList pair. Passing arguments as an explicit token list (not
# a joined string) avoids all quoting and whitespace hazards, including for the
# Linux affinity wrapper and for verbatim operator -ExtraArgs.
#
# The --csv-output flag is intentionally omitted here: the process runner owns
# output redirection so each retry attempt writes to its own file.
# ============================================================================

#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function New-ClientCommand {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][pscustomobject]$Spec,
        [Parameter(Mandatory)][pscustomobject]$Combo,
        [Parameter(Mandatory)][pscustomobject]$Client,
        [Parameter(Mandatory)][string]$ExecutablePath,
        [Parameter(Mandatory)][string]$ScenarioId,
        [AllowNull()]$AffinityWrapper
    )

    $argList = [System.Collections.Generic.List[string]]::new()
    $argList.Add($Spec.Server)
    $argList.Add('--workers');       $argList.Add([string]$Combo.Workers)
    if ($null -eq $Spec.Rate) {
        $argList.Add('--concurrency'); $argList.Add([string]$Combo.Concurrency)
    }
    else {
        $argList.Add('--rate'); $argList.Add([string]$Spec.Rate)
    }

    if ($Spec.ExecutionMode -eq 'duration') {
        $argList.Add('--duration');  $argList.Add([string]$Spec.Duration)
    }
    else {
        $argList.Add('--requests-per-task'); $argList.Add([string]$Spec.RequestsPerTask)
    }

    $argList.Add('--warmup');        $argList.Add([string]$Spec.Warmup)
    $argList.Add('--example');       $argList.Add([string]$Combo.Example)
    $argList.Add('--client-sharing'); $argList.Add($Spec.ClientSharing)
    $argList.Add('--pipeline');      $argList.Add($Spec.Pipeline)
    $argList.Add('--compression');   $argList.Add($Spec.Compression)
    $argList.Add('--protocol');      $argList.Add($Spec.Protocol)
    $argList.Add('--scenario-id');   $argList.Add($ScenarioId)

    if ($Client.ClientFlag) { $argList.Add('--client'); $argList.Add($Client.ClientFlag) }
    if ($Spec.MeasureServer -and $Client.SupportsServerMeasurement) { $argList.Add('--measure-server') }

    foreach ($extra in $Spec.ExtraArgs) { $argList.Add([string]$extra) }

    if ($AffinityWrapper) {
        $wrapped = [System.Collections.Generic.List[string]]::new()
        foreach ($prefix in $AffinityWrapper.PrefixArgs) { $wrapped.Add([string]$prefix) }
        $wrapped.Add($ExecutablePath)
        foreach ($token in $argList) { $wrapped.Add($token) }
        return [pscustomobject]@{ FileName = $AffinityWrapper.FileName; ArgumentList = $wrapped.ToArray() }
    }

    [pscustomobject]@{ FileName = $ExecutablePath; ArgumentList = $argList.ToArray() }
}
