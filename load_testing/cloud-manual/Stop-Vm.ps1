# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

<#
.SYNOPSIS
    Deallocate one or more load-test VMs (stops billing for compute).

.DESCRIPTION
    Wraps `az vm deallocate` for the named VM(s). Stopping vs deallocating: a
    plain `stop` still incurs compute charges. We always deallocate.

.PARAMETER VmName
    One or more VMs to stop. The `$NamePrefix` is prepended automatically when
    omitted, so `lin-1` and `oxld-lin-1` are equivalent. Pass several
    comma-separated names to deallocate all of them, e.g. `-VmName win-1, win-2`.
    Ignored when `-All` is given.

.PARAMETER All
    Deallocate every VM in the resource group. This is the usual cleanup after a
    load test, so no VM names are required.

.PARAMETER NoWait
    Return immediately without waiting for deallocation to complete.

.PARAMETER SubscriptionId, ResourceGroupName, NamePrefix
    See deploy.ps1 for defaults.
#>
[CmdletBinding()]
param(
    [string[]]$VmName,
    [switch]$All,
    [switch]$NoWait,
    [Parameter(Mandatory)][string]$SubscriptionId,
    [string]$ResourceGroupName = 'loadtests',
    [string]$NamePrefix        = 'oxld'
)

Set-StrictMode -Version Latest

$ErrorActionPreference = 'Stop'
# Any native command (az) that exits non-zero becomes a terminating error, so we
# don't need to check $LASTEXITCODE after each call.
$PSNativeCommandUseErrorActionPreference = $true

if (-not $All -and -not $VmName) {
    throw 'Specify one or more -VmName, or -All to deallocate every VM in the resource group.'
}

function Resolve-VmName {
    # Allow short names: prepend the environment prefix unless already present.
    param([string]$Name, [string]$Prefix)
    if ($Name -like "$Prefix-*") { return $Name }
    return "$Prefix-$Name"
}

& az account set --subscription $SubscriptionId | Out-Null

if ($All) {
    $resolvedNames = @(& az vm list --resource-group $ResourceGroupName --query '[].name' -o tsv)
    if (-not $resolvedNames) {
        Write-Host "No VMs found in '$ResourceGroupName'." -ForegroundColor Yellow
        return
    }
} else {
    $resolvedNames = @($VmName | ForEach-Object { Resolve-VmName -Name $_ -Prefix $NamePrefix })
}

foreach ($name in $resolvedNames) {
    $deallocArgs = @('vm', 'deallocate', '--resource-group', $ResourceGroupName, '--name', $name)
    if ($NoWait) { $deallocArgs += '--no-wait' }

    Write-Host "Deallocating $name..." -ForegroundColor Yellow
    & az @deallocArgs
    Write-Host "$name deallocated." -ForegroundColor Green
}
