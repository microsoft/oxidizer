# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# ============================================================================
# Sweep expansion.
#
# Expands a single run specification into the concrete combinations it exercises:
# the cartesian product of the worker range, the concurrency range and the
# example list, repeated Repeat times. Each combination becomes one client
# invocation per eligible client.
#
# Repeat is the outermost loop, so every distinct configuration runs once before
# any is repeated (100, 200, 300, 100, 200, 300 rather than 100, 100, 200, 200,
# 300, 300). Spreading repeats of the same configuration apart in time gives
# transient background load a better chance of averaging out across attempts
# instead of skewing a single configuration's back-to-back runs.
# ============================================================================

#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Expand-RunCombos {
    [CmdletBinding()]
    param([Parameter(Mandatory)][pscustomobject]$Spec)

    $combos = @()
    for ($r = 1; $r -le $Spec.Repeat; $r++) {
        for ($w = $Spec.WorkersMin; $w -le $Spec.WorkersMax; $w += $Spec.WorkersStep) {
            for ($c = $Spec.ConcurrencyMin; $c -le $Spec.ConcurrencyMax; $c += $Spec.ConcurrencyStep) {
                foreach ($example in $Spec.Example) {
                    $combos += [pscustomobject]@{
                        Workers     = $w
                        Concurrency = $c
                        Example     = $example
                        RepeatIndex = $r
                    }
                }
            }
        }
    }

    , $combos
}
