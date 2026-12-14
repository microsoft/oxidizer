# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

<#
.SYNOPSIS
    Read load-test environment credentials from the Key Vault.

.DESCRIPTION
    Two modes:
      - Default: copy the Windows admin password for `oxuser` to the clipboard.
      - `-Output SshKey`: restore the SSH private key to a local file (for
        Connect-Vm.ps1 / direct ssh use). Will not overwrite either the private
        key or its public companion unless `-Force` is given.

    Caller must be a member of the operators AAD group (see deploy.ps1
    docstring) and `az login`'d to the selected Azure subscription.

.PARAMETER Output
    `Password` (default) copies the Windows admin password to clipboard.
    `SshKey` writes the SSH private key (and .pub) to disk.

.PARAMETER SshPrivateKeyFile
    Where to restore the SSH private key. The default path matches deploy.ps1.

.PARAMETER Force
    When `-Output SshKey`, permits replacing either the private-key output or
    its `.pub` companion.

.PARAMETER SubscriptionId, ResourceGroupName, NamePrefix
    See deploy.ps1 for defaults.
#>
[CmdletBinding()]
param(
    [ValidateSet('Password', 'SshKey')]
    [string]$Output             = 'Password',
    [AllowNull()][string]$SshPrivateKeyFile,
    [switch]$Force,
    [Parameter(Mandatory)][string]$SubscriptionId,
    [string]$ResourceGroupName  = 'loadtests',
    [string]$NamePrefix         = 'oxld'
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

function Resolve-LiteralFilePath {
    param([Parameter(Mandatory)][string]$Path)

    $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
}

if (-not $PSBoundParameters.ContainsKey('SshPrivateKeyFile')) {
    $SshPrivateKeyFile = Get-DefaultSshPrivateKeyFile -Subscription $SubscriptionId `
        -ResourceGroup $ResourceGroupName -Prefix $NamePrefix
}
$SshPrivateKeyFile = Resolve-LiteralFilePath -Path $SshPrivateKeyFile
$SshPublicKeyFile = "$SshPrivateKeyFile.pub"

& az account set --subscription $SubscriptionId | Out-Null

$vault = Get-KvName -Prefix $NamePrefix -Sub $SubscriptionId -Rg $ResourceGroupName

switch ($Output) {
    'Password' {
        try {
            $pwd = & az keyvault secret show --vault-name $vault --name 'oxuser-windows-password' --query value -o tsv
        } catch {
            throw "Could not read 'oxuser-windows-password' from $vault. Check your Key Vault RBAC access."
        }
        if (-not $pwd) { throw "'oxuser-windows-password' in $vault is empty." }
        $pwd | Set-Clipboard
        Write-Host "oxuser Windows password copied to clipboard." -ForegroundColor Green
    }
    'SshKey' {
        $existingOutputs = @(
            $SshPrivateKeyFile, $SshPublicKeyFile |
                Where-Object { Test-Path -LiteralPath $_ }
        )
        if ($existingOutputs.Count -gt 0 -and -not $Force) {
            throw "SSH key output exists at $($existingOutputs -join ', '). Re-run with -Force to replace the private and public outputs."
        }
        $dir = Split-Path -LiteralPath $SshPrivateKeyFile
        if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
        # `az keyvault secret download` writes the value straight to the file,
        # avoiding the string-array capture that an `-o tsv` round-trip would
        # otherwise collapse into an unparseable single line. On Windows the PEM
        # line endings land as CRLF, which OpenSSH accepts. The -Force gate above
        # already enforces the overwrite policy, so --overwrite is always safe.
        try {
            & az keyvault secret download --vault-name $vault --name 'oxuser-ssh-private' --file $SshPrivateKeyFile        --overwrite
            & az keyvault secret download --vault-name $vault --name 'oxuser-ssh-public'  --file $SshPublicKeyFile  --overwrite
        } catch {
            throw "Could not read SSH key secrets from $vault. Check your Key Vault RBAC access."
        }
        if ((Get-Item -LiteralPath $SshPrivateKeyFile).Length -eq 0) { throw "SSH private key secret in $vault is empty." }
        if ($IsWindows) {
            icacls.exe $SshPrivateKeyFile /inheritance:r /grant:r "$($env:USERNAME):F" | Out-Null
        }
        Write-Host "SSH private key restored to $SshPrivateKeyFile" -ForegroundColor Green
    }
}
