# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

<#
.SYNOPSIS
    Tear down the HTTP load test environment.

.DESCRIPTION
    Deletes the entire `loadtests` resource group, which removes every resource
    provisioned by deploy.ps1 including the Key Vault.

    Soft-delete keeps the KV recoverable for 90 days; purge protection is OFF
    so re-running deploy.ps1 immediately afterwards reuses the same KV name
    (re-creation triggers KV recovery, which preserves the existing secrets!).

    Use `-Purge` to additionally purge the soft-deleted Key Vault and delete the
    local SSH key pair. With nothing left to recover, the next deploy.ps1 mints a
    fresh SSH key and admin password — i.e. a full re-key.

    Asks for explicit confirmation unless `-Force` is passed.

.PARAMETER Force
    Skip the confirmation prompt.

.PARAMETER Purge
    After deleting the resource group, purge the soft-deleted Key Vault and
    remove the local SSH key pair so secrets cannot be recovered on the next
    deploy (forces a re-key).

.PARAMETER SshPrivateKeyFile
    Local SSH private key to remove when `-Purge` is set. The default path
    matches deploy.ps1 for the selected deployment identity.

.PARAMETER SubscriptionId, ResourceGroupName, NamePrefix
    See deploy.ps1 for defaults.

.EXAMPLE
    # Recreate the environment with current first-boot payloads while preserving
    # the Windows password and SSH key:
    pwsh -File teardown.ps1 -SubscriptionId <subscription-id> `
        -ResourceGroupName loadtests -NamePrefix oxld
    pwsh -File deploy.ps1 -SubscriptionId <subscription-id> `
        -OperatorsGroupName <group-name> -ResourceGroupName loadtests -NamePrefix oxld

.EXAMPLE
    # Permanently discard the recoverable vault and local SSH key before a
    # subsequent deployment:
    pwsh -File teardown.ps1 -SubscriptionId <subscription-id> `
        -ResourceGroupName loadtests -NamePrefix oxld -Purge
#>
[CmdletBinding()]
param(
    [switch]$Force,
    [switch]$Purge,
    [AllowNull()][string]$SshPrivateKeyFile,
    [Parameter(Mandatory)][string]$SubscriptionId,
    [string]$ResourceGroupName = 'loadtests',
    [string]$NamePrefix        = 'oxld'
)

Set-StrictMode -Version Latest

$ErrorActionPreference = 'Stop'
# Any native command (az) that exits non-zero becomes a terminating error, so we
# don't need to check $LASTEXITCODE after each call.
$PSNativeCommandUseErrorActionPreference = $true

function Get-KvName {
    param([string]$Prefix, [string]$Sub, [string]$Rg)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes("$Sub/$Rg"))
    $hex = ([BitConverter]::ToString($bytes) -replace '-', '').ToLowerInvariant().Substring(0, 8)
    return "$Prefix-kv-$hex"
}

function Get-DefaultSshPrivateKeyFile {
    param(
        [Parameter(Mandatory)][string]$Subscription,
        [Parameter(Mandatory)][string]$ResourceGroup,
        [Parameter(Mandatory)][string]$Prefix
    )

    $sha = [System.Security.Cryptography.SHA256]::Create()
    $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes("$Subscription/$ResourceGroup"))
    $hash = ([BitConverter]::ToString($bytes) -replace '-', '').ToLowerInvariant().Substring(0, 8)
    $identity = ("${Prefix}_${ResourceGroup}_${hash}" -replace '[^A-Za-z0-9_.-]', '_')
    Join-Path $HOME ".ssh\${identity}_oxuser_id_ed25519"
}

if (-not $PSBoundParameters.ContainsKey('SshPrivateKeyFile')) {
    $SshPrivateKeyFile = Get-DefaultSshPrivateKeyFile -Subscription $SubscriptionId `
        -ResourceGroup $ResourceGroupName -Prefix $NamePrefix
}

& az account set --subscription $SubscriptionId | Out-Null

$exists = & az group exists --name $ResourceGroupName
if ($exists -ne 'true') {
    Write-Host "Resource group '$ResourceGroupName' does not exist." -ForegroundColor Yellow
}
elseif (-not $Force) {
    Write-Host "About to delete resource group '$ResourceGroupName' in subscription $SubscriptionId."
    Write-Host "This deletes every load test VM, the Bastion, the Key Vault (soft-delete) and the SSH key resource."
    $answer = Read-Host "Type the resource group name to confirm"
    if ($answer -ne $ResourceGroupName) {
        Write-Host "Cancelled." -ForegroundColor Yellow
        exit 1
    }
}

if ($Purge -and -not $Force) {
    Write-Host "Purge mode permanently deletes the soft-deleted Key Vault and the local SSH key pair." -ForegroundColor Yellow
    $answer = Read-Host "Type PURGE to confirm permanent deletion"
    if ($answer -ne 'PURGE') {
        Write-Host "Purge cancelled." -ForegroundColor Yellow
        exit 1
    }
}

if ($exists -eq 'true') {
    Write-Host "Deleting $ResourceGroupName..." -ForegroundColor Yellow
    & az group delete --name $ResourceGroupName --yes
}

if ($Purge) {
    $vault = Get-KvName -Prefix $NamePrefix -Sub $SubscriptionId -Rg $ResourceGroupName
    Write-Verbose "Resolved Key Vault name: $vault"
    $deletedVaults = @(
        & az keyvault list-deleted --query "[?name=='$vault']" -o json |
            ConvertFrom-Json
    )
    if ($deletedVaults.Count -gt 0) {
        Write-Host "Purging soft-deleted Key Vault '$vault'..." -ForegroundColor Yellow
        & az keyvault purge --name $vault
    }
    else {
        Write-Host "No soft-deleted Key Vault '$vault' was found. It is already absent or was never created." -ForegroundColor Yellow
    }

    foreach ($f in @($SshPrivateKeyFile, "$SshPrivateKeyFile.pub")) {
        if (Test-Path -LiteralPath $f) {
            Write-Verbose "Removing local key file $f"
            Remove-Item -LiteralPath $f -Force
        }
    }
    Write-Host "Purge complete. Next deploy.ps1 will mint a fresh key and password." -ForegroundColor Green
}

Write-Host "Done." -ForegroundColor Green
