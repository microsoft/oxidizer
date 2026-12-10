# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

<#
.SYNOPSIS
    Show the deployment and VM states without changing Azure resources.

.PARAMETER SubscriptionId, ResourceGroupName, NamePrefix
    See deploy.ps1 for defaults.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SubscriptionId,
    [string]$ResourceGroupName = 'loadtests',
    [string]$NamePrefix = 'oxld'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$exists = & az group exists --subscription $SubscriptionId --name $ResourceGroupName
if ($exists -ne 'true') {
    Write-Host "Resource group '$ResourceGroupName' does not exist."
    return
}

Write-Host "Resource group '$ResourceGroupName' exists."
& az vm list --subscription $SubscriptionId --resource-group $ResourceGroupName `
    --show-details --query "sort_by([?starts_with(name, '$NamePrefix-')], &name)[].{Name:name,State:powerState,Size:hardwareProfile.vmSize}" `
    --output table
