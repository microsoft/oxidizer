# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$script:CloudBlobRoleId = 'ba92f5b4-2d11-453d-a403-e96b0029c9fe'

# Rejects characters that can change the meaning of an az.cmd command line.
function Assert-AzureCliValue {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$Value
    )

    if ($Value -match '[&|^<>%"\r\n]') {
        throw "Invalid $Name. The value cannot contain Azure CLI command-shell metacharacters."
    }
}

# Runs Azure CLI while keeping command output separate from diagnostics.
function Invoke-AzProcess {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string[]]$Arguments)

    $azCommand = @(Get-Command 'az' -CommandType Application -ErrorAction Stop)[0].Source
    $stderrPath = Join-Path ([IO.Path]::GetTempPath()) (
        'ox-az-stderr-' + [Guid]::NewGuid().ToString('N') + '.txt'
    )
    $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
    try {
        $skipArgumentValidation = $false
        foreach ($argument in $Arguments) {
            if ($skipArgumentValidation) {
                $skipArgumentValidation = $false
                continue
            }

            Assert-AzureCliValue -Name 'Azure CLI argument' -Value $argument
            if ($argument -eq '--query') {
                $skipArgumentValidation = $true
            }
        }

        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $stdout = & $azCommand @Arguments 2> $stderrPath
            $exitCode = $LASTEXITCODE
        }
        finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }

        $stderr = if (Test-Path -LiteralPath $stderrPath -PathType Leaf) {
            Get-Content -LiteralPath $stderrPath -Raw
        }
        else {
            ''
        }
    }
    finally {
        Remove-Item -LiteralPath $stderrPath -Force -ErrorAction SilentlyContinue
    }

    [pscustomobject]@{
        ExitCode = $exitCode
        Stdout   = ($stdout | Out-String).TrimEnd()
        Stderr   = ([string]$stderr).TrimEnd()
        Output   = ($stdout | Out-String).TrimEnd()
    }
}

# Creates the single padding-free value that Azure RunShellScript passes as $1.
function ConvertTo-RunCommandPayload {
    [CmdletBinding()]
    param([Parameter(Mandatory)][hashtable]$Parameters)

    $json = $Parameters | ConvertTo-Json -Compress -Depth 12
    $base64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($json))
    "payload=$($base64.TrimEnd('='))"
}

# Runs Azure CLI and fails when it returns a nonzero exit code.
function Invoke-Az {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string[]]$Arguments)

    $result = Invoke-AzProcess -Arguments $Arguments
    if ($result.ExitCode -ne 0) {
        $details = @($result.Stderr, $result.Stdout) |
            Where-Object { $_ } |
            Join-String -Separator "`n"
        throw "Azure CLI failed (exit $($result.ExitCode)): az $($Arguments -join ' ')`n$details"
    }

    $result.Output
}

# Runs Azure CLI without throwing on a nonzero exit code.
function Invoke-AzOptional {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string[]]$Arguments)

    Invoke-AzProcess -Arguments $Arguments
}

# Selects a subscription and confirms that the signed-in principal can manage RBAC.
function Initialize-AzureCloudContext {
    [CmdletBinding()]
    param([string]$SubscriptionId)

    if ($SubscriptionId) {
        Assert-AzureCliValue -Name 'subscription ID' -Value $SubscriptionId
    }

    $accountJson = $null
    try {
        $accountJson = Invoke-Az -Arguments @('account', 'show', '--output', 'json')
    }
    catch {
        if ($_ -match 'az login|not logged in|Please run .az login.|AADSTS') {
            throw "Azure CLI is not signed in. Run 'az login' and retry.`n$_"
        }
        throw "Azure CLI could not query the active account.`n$_"
    }

    try {
        $account = $accountJson | ConvertFrom-Json
    }
    catch {
        throw "Azure CLI account output is not valid JSON.`n$accountJson`n$_"
    }

    if ($SubscriptionId) {
        Invoke-Az -Arguments @('account', 'set', '--subscription', $SubscriptionId) | Out-Null
        $account = Invoke-Az -Arguments @('account', 'show', '--output', 'json') | ConvertFrom-Json
    }

    if (-not $account.id) {
        throw 'Azure CLI did not report an active subscription.'
    }
    Assert-AzureCliValue -Name 'resolved subscription ID' -Value ([string]$account.id)

    $user = Invoke-Az -Arguments @('ad', 'signed-in-user', 'show', '--output', 'json') | ConvertFrom-Json
    Assert-AzureCliValue -Name 'signed-in user ID' -Value ([string]$user.id)
    $assignments = Invoke-Az -Arguments @(
        'role', 'assignment', 'list',
        '--assignee', [string]$user.id,
        '--scope', "/subscriptions/$($account.id)",
        '--include-groups',
        '--include-inherited',
        '--output', 'json'
    ) | ConvertFrom-Json

    $rbacRoles = @($assignments | Where-Object {
            $_.roleDefinitionName -in @(
                'Owner',
                'User Access Administrator',
                'Role Based Access Control Administrator'
            )
        })
    if ($rbacRoles.Count -eq 0) {
        throw @"
The signed-in principal cannot create the required role assignments at subscription scope.
Sign in as a principal with Owner, User Access Administrator, or Role Based Access Control Administrator access.
"@
    }

    [pscustomobject]@{
        SubscriptionId = [string]$account.id
        Subscription   = [string]$account.name
        UserId         = [string]$user.id
        UserName       = if ($user.userPrincipalName) {
            [string]$user.userPrincipalName
        }
        else {
            [string]$user.id
        }
    }
}

# Retries Azure Blob operations that can fail while storage RBAC propagates.
function Invoke-AzStorageBlob {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string[]]$Arguments,
        [int]$DeadlineSeconds = 180
    )

    $deadline = [DateTime]::UtcNow.AddSeconds($DeadlineSeconds)
    $delaySeconds = 1

    while ($true) {
        $result = Invoke-AzOptional -Arguments (@('storage', 'blob') + $Arguments)
        if ($result.ExitCode -eq 0) {
            return $result.Output
        }

        $diagnostics = @($result.Stderr, $result.Stdout) |
            Where-Object { $_ } |
            Join-String -Separator "`n"
        $conditionalConflict = $diagnostics -match '412|BlobAlreadyExists|ConditionNotMet'
        if ($conditionalConflict) {
            throw "Azure Blob operation failed: $diagnostics"
        }

        $transient = $diagnostics -match '403|401|408|429|5\d\d|AuthorizationPermissionMismatch'
        if (-not $transient -or [DateTime]::UtcNow -ge $deadline) {
            throw "Azure Blob operation failed: $diagnostics"
        }

        Write-Host "Azure Blob operation is not ready. Retrying in $delaySeconds second(s)."
        Start-Sleep -Seconds $delaySeconds
        $delaySeconds = [Math]::Min($delaySeconds * 2, 30)
    }
}

# Uploads one local file to a private Blob container with the storage retry policy.
function Invoke-AzBlobUploadWithRetry {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$StorageAccount,
        [Parameter(Mandatory)][string]$Container,
        [Parameter(Mandatory)][string]$BlobName,
        [Parameter(Mandatory)][string]$Path
    )

    Assert-AzureCliValue -Name 'storage account name' -Value $StorageAccount
    Assert-AzureCliValue -Name 'blob container name' -Value $Container
    Assert-AzureCliValue -Name 'blob name' -Value $BlobName
    Assert-AzureCliValue -Name 'file path' -Value $Path

    Invoke-AzStorageBlob -Arguments @(
        'upload',
        '--account-name', $StorageAccount,
        '--container-name', $Container,
        '--name', $BlobName,
        '--file', $Path,
        '--auth-mode', 'login',
        '--overwrite', 'true',
        '--output', 'none'
    ) | Out-Null
}

# Runs a guest script and requires its exit-code sentinel to prove remote success.
function Invoke-VmRunCommand {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$SubscriptionId,
        [Parameter(Mandatory)][string]$ResourceGroup,
        [Parameter(Mandatory)][string]$VmName,
        [Parameter(Mandatory)][string]$ScriptPath,
        [AllowNull()][string[]]$Parameters = @()
    )

    Assert-AzureCliValue -Name 'subscription ID' -Value $SubscriptionId
    Assert-AzureCliValue -Name 'resource group name' -Value $ResourceGroup
    Assert-AzureCliValue -Name 'VM name' -Value $VmName
    Assert-AzureCliValue -Name 'scripts file path' -Value "@$ScriptPath"

    if (-not (Test-Path -LiteralPath $ScriptPath -PathType Leaf)) {
        throw "Guest script does not exist: $ScriptPath"
    }

    $arguments = @(
        'vm', 'run-command', 'invoke',
        '--subscription', $SubscriptionId,
        '--resource-group', $ResourceGroup,
        '--name', $VmName,
        '--command-id', 'RunShellScript',
        '--scripts', "@$ScriptPath",
        '--output', 'json'
    )
    if ($null -ne $Parameters -and $Parameters.Count -gt 0) {
        $arguments += @('--parameters') + $Parameters
    }

    $result = Invoke-Az -Arguments $arguments | ConvertFrom-Json
    $message = [string]$result.value[0].message
    $sentinelMatches = [regex]::Matches($message, '(?m)__OX_EXIT_CODE__=(\d+)\s*$')
    if ($sentinelMatches.Count -eq 0) {
        throw "Guest script on '$VmName' did not report an exit code.`n$message"
    }

    $exitCode = [int]$sentinelMatches[$sentinelMatches.Count - 1].Groups[1].Value
    if ($exitCode -ne 0) {
        throw "Guest script on '$VmName' failed with exit code $exitCode.`n$message"
    }

    $message
}

# Requires resource-group ownership tags before a destructive action.
function Assert-CloudResourceGroupOwnership {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$SubscriptionId,
        [Parameter(Mandatory)][string]$ResourceGroup,
        [Parameter(Mandatory)][string]$RunId
    )

    Assert-AzureCliValue -Name 'subscription ID' -Value $SubscriptionId
    Assert-AzureCliValue -Name 'resource group name' -Value $ResourceGroup

    $group = Invoke-Az -Arguments @(
        'group', 'show',
        '--subscription', $SubscriptionId,
        '--name', $ResourceGroup,
        '--output', 'json'
    ) | ConvertFrom-Json
    $managedBy = [string]$group.tags.ManagedBy
    $taggedRunId = [string]$group.tags.RunId
    if ($managedBy -ne 'oxidizer-cloud-load-test' -or $taggedRunId -ne $RunId) {
        throw "Refusing to delete '$ResourceGroup'. Required ownership tags do not match run '$RunId'."
    }
}
