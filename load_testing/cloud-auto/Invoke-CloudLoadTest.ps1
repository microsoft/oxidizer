# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('Up', 'Deploy', 'Run', 'Results', 'Status', 'List', 'Down', 'RunAll')]
    [string]$Action,

    [string]$RunId,
    [string]$SubscriptionId,
    [string]$Location = 'southcentralus',
    [ValidateSet('x64', 'arm64')]
    [string]$Architecture = 'x64',
    [string]$ServerVmSize = '',
    [string]$ClientVmSize = '',
    [bool]$EnableAcceleratedNetworking = $true,
    [string]$AutoShutdownTimeUtc = '2359',
    [ValidateRange(5, 10080)]
    [int]$AutoPoweroffMinutes = 240,
    [ValidateRange(1, 168)]
    [int]$ExpiresAfterHours = 24,
    [string]$Owner,

    [string]$WslDistribution,
    [string[]]$Components,
    [ValidateSet('Local', 'Remote')]
    [string]$BuildMode = 'Local',
    [switch]$SkipBuild,

    [string]$JobId,
    [string]$Label,
    [ValidateRange(1, 65535)]
    [int]$Port = 8080,
    [bool]$Tls = $true,
    [ValidateSet('rust', 'dotnet')]
    [string]$ServerRuntime = 'rust',
    [ValidateRange(0, [int]::MaxValue)]
    [int]$LogicalLatency = 100,
    [string]$Processors,
    [string]$Preset = 'validation',
    [string[]]$ClientArgs = @(),

    [switch]$NoWait
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$cloudRoot = $PSScriptRoot
. (Join-Path $cloudRoot 'lib\State.ps1')
. (Join-Path $cloudRoot 'lib\Azure.ps1')
. (Join-Path $cloudRoot 'lib\Bundle.ps1')

$script:ComponentsWereSpecified = $PSBoundParameters.ContainsKey('Components')

if ($BuildMode -eq 'Remote' -and $SkipBuild) {
    throw '-BuildMode Remote cannot be combined with -SkipBuild because the client VM must build the Rust bundle.'
}

# Enforces that an input remains one path segment throughout local result handling.
function Assert-CloudPathSegment {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Name,
        [AllowNull()][string]$Value
    )

    if (
        $null -eq $Value -or
        $Value -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$' -or
        $Value.Contains('..')
    ) {
        throw "Invalid $Name '$Value'. Use one path segment of at most 128 letters, digits, periods, underscores, or hyphens."
    }
}

foreach ($pathValue in @(
        [pscustomobject]@{ ParamName = 'RunId'; Name = 'run ID'; Value = $RunId }
        [pscustomobject]@{ ParamName = 'JobId'; Name = 'job ID'; Value = $JobId }
        [pscustomobject]@{ ParamName = 'Label'; Name = 'label'; Value = $Label }
    )) {
    if ($PSBoundParameters.ContainsKey($pathValue.ParamName)) {
        Assert-CloudPathSegment -Name $pathValue.Name -Value $pathValue.Value
    }
}

# Adds only the explicit and inferred components that the selected build needs.
function Resolve-CloudComponents {
    [CmdletBinding()]
    param()

    $resolved = @($Components)
    if ($BuildMode -eq 'Local' -and -not $script:ComponentsWereSpecified) {
        $resolved += @('http_load_client', 'http_load_server')
    }
    if ($ServerRuntime -eq 'dotnet') {
        $resolved += 'http_load_server_dotnet'
    }
    if (@($ClientArgs) -contains 'dotnet') {
        $resolved += 'http_load_client_dotnet'
    }
    @($resolved | Where-Object { $_ } | Select-Object -Unique)
}

$script:ResolvedComponents = @(Resolve-CloudComponents)

# Starts several guest commands in parallel because Azure Run Command locks are per VM.
function Invoke-ParallelVmCommands {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Subscription,
        [Parameter(Mandatory)][string]$ResourceGroup,
        [Parameter(Mandatory)][string[]]$VmNames,
        [Parameter(Mandatory)][string]$ScriptPath,
        [string[]]$Parameters = @(),
        [hashtable]$ParametersByVm = @{}
    )

    $jobs = foreach ($vmName in $VmNames) {
        $jobParameters = [string[]]@(if ($ParametersByVm.ContainsKey($vmName)) {
            [string[]]$ParametersByVm[$vmName]
        }
        else {
            $Parameters
        })
        $jobInput = [pscustomobject]@{
            CloudRoot     = $PSScriptRoot
            Subscription  = $Subscription
            ResourceGroup = $ResourceGroup
            VmName        = $vmName
            ScriptPath    = $ScriptPath
            Parameters    = $jobParameters
        }
        Start-Job -ArgumentList $jobInput -ScriptBlock {
            param($JobInput)
            . (Join-Path $JobInput.CloudRoot 'lib\Azure.ps1')
            $invokeArguments = @{
                SubscriptionId = $JobInput.Subscription
                ResourceGroup  = $JobInput.ResourceGroup
                VmName         = $JobInput.VmName
                ScriptPath     = $JobInput.ScriptPath
            }
            if ($null -ne $JobInput.Parameters -and $JobInput.Parameters.Count -gt 0) {
                $invokeArguments.Parameters = [string[]]@($JobInput.Parameters)
            }
            Invoke-VmRunCommand @invokeArguments
        }
    }

    try {
        foreach ($job in $jobs) {
            $null = Wait-Job -Job $job
            Receive-Job -Job $job -ErrorAction Stop | Out-Host
        }
    }
    finally {
        foreach ($job in $jobs) {
            Remove-Job -Job $job -Force -ErrorAction SilentlyContinue
        }
    }
}

# Resolves an active or explicitly selected subscription without changing stored run state.
function Resolve-SubscriptionId {
    [CmdletBinding()]
    param([string]$RequestedSubscriptionId)

    if ($RequestedSubscriptionId) {
        Assert-AzureCliValue -Name 'requested subscription ID' -Value $RequestedSubscriptionId
    }

    $arguments = @('account', 'show', '--output', 'json')
    $account = Invoke-Az -Arguments $arguments | ConvertFrom-Json
    if ($RequestedSubscriptionId) {
        Invoke-Az -Arguments @('account', 'set', '--subscription', $RequestedSubscriptionId) | Out-Null
        $account = Invoke-Az -Arguments $arguments | ConvertFrom-Json
    }
    $resolvedSubscriptionId = [string]$account.id
    Assert-AzureCliValue -Name 'resolved subscription ID' -Value $resolvedSubscriptionId
    $resolvedSubscriptionId
}

# Creates a short, safe identifier when the operator leaves the run ID unset.
function New-CloudRunId {
    [CmdletBinding()]
    param()

    "{0}-{1}" -f [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss'), [Guid]::NewGuid().ToString('N').Substring(0, 6)
}

# Creates the isolated VM pair and persists enough state to remove a partial deployment.
function Invoke-CloudUp {
    [CmdletBinding()]
    param(
        [string]$RequestedRunId,
        [ref]$StateWritten
    )

    $effectiveRunId = if ($RequestedRunId) { $RequestedRunId } else { New-CloudRunId }
    Assert-CloudPathSegment -Name 'run ID' -Value $effectiveRunId
    Assert-AzureCliValue -Name 'location' -Value $Location
    $sshKeygen = @(
        Get-Command 'ssh-keygen' -CommandType Application -ErrorAction Stop
    )[0].Source
    $statePath = Get-CloudStatePath -RunId $effectiveRunId
    if (Test-Path -LiteralPath $statePath -PathType Leaf) {
        throw "Cloud load test state already exists for run '$effectiveRunId'. Choose another -RunId."
    }

    $context = Initialize-AzureCloudContext -SubscriptionId $SubscriptionId
    $resourceGroup = "oxload-$($effectiveRunId.ToLowerInvariant())"
    Assert-AzureCliValue -Name 'resource group name' -Value $resourceGroup
    $existing = [System.Convert]::ToBoolean(
        (Invoke-Az -Arguments @(
            'group', 'exists',
            '--subscription', $context.SubscriptionId,
            '--name', $resourceGroup
        )).Trim().ToLowerInvariant()
    )
    if ($existing) {
        throw "Resource group '$resourceGroup' already exists. Choose another -RunId."
    }

    $createdUtc = [DateTime]::UtcNow
    $expiresUtc = $createdUtc.AddHours($ExpiresAfterHours)
    $effectiveOwner = if ($Owner) { $Owner } else { $context.UserName }
    Assert-AzureCliValue -Name 'run ID tag' -Value $effectiveRunId
    Assert-AzureCliValue -Name 'owner tag' -Value $effectiveOwner
    $state = [ordered]@{
        runId              = $effectiveRunId
        subscriptionId     = $context.SubscriptionId
        resourceGroup      = $resourceGroup
        location           = $Location
        architecture       = $Architecture
        createdUtc         = $createdUtc.ToString('O')
        expiresUtc         = $expiresUtc.ToString('O')
        owner              = $effectiveOwner
        serverVmName       = 'vm-server'
        clientVmName       = 'vm-client'
        deployedSha256     = $null
        latestJobId        = $null
        artifactsContainer = 'artifacts'
        resultsContainer   = 'results'
    }
    New-CloudState -State $state
    if ($null -ne $StateWritten) {
        $StateWritten.Value = $true
    }

    $temporaryDirectory = Join-Path ([IO.Path]::GetTempPath()) ("ox-cloud-key-" + [Guid]::NewGuid().ToString('N'))
    try {
        [void](New-Item -ItemType Directory -Path $temporaryDirectory -Force)
        $privateKeyPath = Join-Path $temporaryDirectory 'id_ed25519'
        & $sshKeygen -q -t ed25519 -N '' -f $privateKeyPath
        $publicKey = (Get-Content -LiteralPath "$privateKeyPath.pub" -Raw).Trim()

        Invoke-Az -Arguments @(
            'group', 'create',
            '--subscription', $context.SubscriptionId,
            '--name', $resourceGroup,
            '--location', $Location,
            '--tags',
            'Environment=NonProd',
            'Purpose=AutomatedLoadTest',
            'ManagedBy=oxidizer-cloud-load-test',
            "RunId=$effectiveRunId",
            "CreatedUtc=$($state.createdUtc)",
            "ExpiresUtc=$($state.expiresUtc)",
            "Owner=$effectiveOwner",
            '--output', 'none'
        ) | Out-Null

        $parametersPath = Join-Path $temporaryDirectory 'parameters.json'
        @{
            '$schema'      = 'https://schema.management.azure.com/schemas/2019-04-01/deploymentParameters.json#'
            contentVersion = '1.0.0.0'
            parameters     = @{
                location                   = @{ value = $Location }
                runId                      = @{ value = $effectiveRunId }
                createdUtc                 = @{ value = $state.createdUtc }
                expiresUtc                 = @{ value = $state.expiresUtc }
                owner                      = @{ value = $effectiveOwner }
                architecture               = @{ value = $Architecture }
                serverVmSize               = @{ value = $ServerVmSize }
                clientVmSize               = @{ value = $ClientVmSize }
                enableAcceleratedNetworking = @{ value = $EnableAcceleratedNetworking }
                autoShutdownTimeUtc        = @{ value = $AutoShutdownTimeUtc }
                autoPoweroffMinutes        = @{ value = $AutoPoweroffMinutes }
                sshPublicKey               = @{ value = $publicKey }
            }
        } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $parametersPath -Encoding utf8NoBOM

        $deploymentName = "deploy-$effectiveRunId"
        $templateFileArgument = Join-Path $cloudRoot 'lib\main.bicep'
        $parametersFileArgument = "@$parametersPath"
        Assert-AzureCliValue -Name 'template file path' -Value $templateFileArgument
        Assert-AzureCliValue -Name 'parameters file path' -Value $parametersFileArgument
        Invoke-Az -Arguments @(
            'deployment', 'group', 'create',
            '--subscription', $context.SubscriptionId,
            '--resource-group', $resourceGroup,
            '--name', $deploymentName,
            '--template-file', $templateFileArgument,
            '--parameters', $parametersFileArgument,
            '--output', 'json'
        ) | Out-Null

        $outputs = Invoke-Az -Arguments @(
            'deployment', 'group', 'show',
            '--subscription', $context.SubscriptionId,
            '--resource-group', $resourceGroup,
            '--name', $deploymentName,
            '--query', 'properties.outputs',
            '--output', 'json'
        ) | ConvertFrom-Json

        $state.storageAccountName = [string]$outputs.storageAccountName.value
        $state.serverPrivateIp = [string]$outputs.serverPrivateIp.value
        $state.clientPrivateIp = [string]$outputs.clientPrivateIp.value
        Assert-AzureCliValue -Name 'storage account name' -Value $state.storageAccountName
        Save-CloudState -State $state

        $storageResourceId = Invoke-Az -Arguments @(
            'storage', 'account', 'show',
            '--subscription', $context.SubscriptionId,
            '--resource-group', $resourceGroup,
            '--name', $state.storageAccountName,
            '--query', 'id',
            '--output', 'tsv'
        )
        Invoke-Az -Arguments @(
            'role', 'assignment', 'create',
            '--subscription', $context.SubscriptionId,
            '--assignee-object-id', $context.UserId,
            '--assignee-principal-type', 'User',
            '--role', $script:CloudBlobRoleId,
            '--scope', $storageResourceId.Trim(),
            '--output', 'none'
        ) | Out-Null

        Invoke-ParallelVmCommands `
            -Subscription $context.SubscriptionId `
            -ResourceGroup $resourceGroup `
            -VmNames @($state.serverVmName, $state.clientVmName) `
            -ScriptPath (Join-Path $cloudRoot 'lib\guest\cloud-init-wait.sh')
    }
    finally {
        Remove-Item -LiteralPath $temporaryDirectory -Recurse -Force -ErrorAction SilentlyContinue
    }

    Write-Host "Resource group: $resourceGroup"
    Write-Host "Server private IP: $($state.serverPrivateIp)"
    Write-Host "Client private IP: $($state.clientPrivateIp)"
    $defaultVmSize = if ($Architecture -eq 'arm64') { 'Standard_D8ps_v6' } else { 'Standard_D8s_v5' }
    Write-Host "Default VM size for ${Architecture}: $defaultVmSize. The estimate below applies to x64."
    Write-Host 'Estimated hourly cost with default x64 VM sizes: $0.83. Azure prices vary by region and time.'
    Write-Host "Run Down when finished: pwsh -NoProfile -File `"$PSCommandPath`" -Action Down -RunId $effectiveRunId"
    $state
}

# Resolves the .NET payloads that remote Rust builds must receive from the local host.
function Get-CloudRemoteDotnetComponents {
    [CmdletBinding()]
    param()

    $dotnetComponents = @(
        $script:ResolvedComponents |
            ForEach-Object { $_ -split ',' } |
            Where-Object { $_ -in @('http_load_client_dotnet', 'http_load_server_dotnet') }
    )
    if ($ServerRuntime -eq 'dotnet' -and 'http_load_server_dotnet' -notin $dotnetComponents) {
        $dotnetComponents += 'http_load_server_dotnet'
    }
    @($dotnetComponents | Select-Object -Unique)
}

# Deploys an already verified content-addressed bundle to both VMs.
function Invoke-CloudVerifiedBundleDeploy {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][object]$State,
        [Parameter(Mandatory)][string]$BlobName,
        [Parameter(Mandatory)][string]$Sha256
    )

    $State.deployedSha256 = $null
    Save-CloudState -State $State
    Invoke-ParallelVmCommands `
        -Subscription $State.subscriptionId `
        -ResourceGroup $State.resourceGroup `
        -VmNames @($State.serverVmName, $State.clientVmName) `
        -ScriptPath (Join-Path $cloudRoot 'lib\guest\deploy-bundle.sh') `
        -ParametersByVm @{
            $State.serverVmName = ConvertTo-RunCommandPayload -Parameters @{
                STORAGE_ACCOUNT   = [string]$State.storageAccountName
                CONTAINER         = [string]$State.artifactsContainer
                BLOB_NAME         = $BlobName
                EXPECTED_SHA256   = $Sha256
                SERVER_PRIVATE_IP = [string]$State.serverPrivateIp
                ROLE              = 'server'
            }
            $State.clientVmName = ConvertTo-RunCommandPayload -Parameters @{
                STORAGE_ACCOUNT   = [string]$State.storageAccountName
                CONTAINER         = [string]$State.artifactsContainer
                BLOB_NAME         = $BlobName
                EXPECTED_SHA256   = $Sha256
                SERVER_PRIVATE_IP = [string]$State.serverPrivateIp
                ROLE              = 'client'
            }
        }

    $State.deployedSha256 = $Sha256
    Save-CloudState -State $State
    Write-Host "Deployed SHA-256: $Sha256"
}

# Builds a verified source bundle on the client VM and returns its storage coordinates.
function New-CloudRemoteBundle {
    [CmdletBinding()]
    param([Parameter(Mandatory)][object]$State)

    $loadTestingRoot = Split-Path -Parent $cloudRoot
    $buildScript = Join-Path $loadTestingRoot 'build.ps1'
    $dotnetComponents = @(Get-CloudRemoteDotnetComponents)
    if ($dotnetComponents.Count -gt 0) {
        & $buildScript `
            -Platform "linux-$($State.architecture)" `
            -Components $dotnetComponents |
            Out-Host
    }

    $source = if ($dotnetComponents.Count -gt 0) {
        New-CloudSourceArchive -DotnetArchitecture $State.architecture
    }
    else {
        New-CloudSourceArchive
    }

    try {
        Invoke-AzBlobUploadWithRetry `
            -StorageAccount $State.storageAccountName `
            -Container $State.artifactsContainer `
            -BlobName $source.BlobName `
            -Path $source.Path

        $output = Invoke-VmRunCommand `
            -SubscriptionId $State.subscriptionId `
            -ResourceGroup $State.resourceGroup `
            -VmName $State.clientVmName `
            -ScriptPath (Join-Path $cloudRoot 'lib\guest\remote-build.sh') `
            -Parameters @(
                ConvertTo-RunCommandPayload -Parameters @{
                    STORAGE_ACCOUNT       = [string]$State.storageAccountName
                    CONTAINER             = [string]$State.artifactsContainer
                    SOURCE_BLOB           = [string]$source.BlobName
                    EXPECTED_SOURCE_SHA256 = [string]$source.Sha256
                    ARCHITECTURE          = [string]$State.architecture
                }
            )
        $output | Out-Host

        $shaMatches = [regex]::Matches(
            $output,
            '(?m)^__OX_BUNDLE_SHA256__=([0-9a-f]{64})\r?$'
        )
        $blobMatches = [regex]::Matches(
            $output,
            '(?m)^__OX_BUNDLE_BLOB__=(bundle-[0-9a-f]{64}\.tar\.gz)\r?$'
        )
        if ($shaMatches.Count -eq 0 -or $blobMatches.Count -eq 0) {
            throw "Remote build on '$($State.clientVmName)' did not report a bundle SHA-256 and blob name.`n$output"
        }

        $sha256 = $shaMatches[$shaMatches.Count - 1].Groups[1].Value
        $blobName = $blobMatches[$blobMatches.Count - 1].Groups[1].Value
        if ($blobName -ne "bundle-$sha256.tar.gz") {
            throw "Remote build reported inconsistent bundle coordinates: '$blobName' and '$sha256'."
        }

        [pscustomobject]@{
            BlobName = $blobName
            Sha256   = $sha256
        }
    }
    finally {
        Remove-Item -LiteralPath $source.Path -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath (Split-Path -Parent $source.Path) `
            -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# Builds and deploys one content-addressed bundle to both VMs.
function Invoke-CloudDeploy {
    [CmdletBinding()]
    param([string]$RequestedRunId)

    $state = Get-CloudState -RunId $RequestedRunId
    $null = Resolve-SubscriptionId -RequestedSubscriptionId $state.subscriptionId
    if ($BuildMode -eq 'Remote') {
        $bundle = New-CloudRemoteBundle -State $state
        Invoke-CloudVerifiedBundleDeploy `
            -State $state `
            -BlobName $bundle.BlobName `
            -Sha256 $bundle.Sha256
        return
    }

    $bundle = New-CloudLoadTestBundle `
        -Architecture $state.architecture `
        -WslDistribution $WslDistribution `
        -Components $script:ResolvedComponents `
        -SkipBuild:$SkipBuild
    try {
        Invoke-AzBlobUploadWithRetry `
            -StorageAccount $state.storageAccountName `
            -Container $state.artifactsContainer `
            -BlobName $bundle.BlobName `
            -Path $bundle.Path
        Invoke-CloudVerifiedBundleDeploy `
            -State $state `
            -BlobName $bundle.BlobName `
            -Sha256 $bundle.Sha256
    }
    finally {
        Remove-Item -LiteralPath $bundle.Path -Force -ErrorAction SilentlyContinue
    }
}

# Replaces local job results atomically and restores the previous directory on failure.
function Publish-CloudJobResultsDirectory {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$StagingDirectory,
        [Parameter(Mandatory)][string]$RunResultsRoot,
        [Parameter(Mandatory)][string]$CurrentJobId
    )

    [void](New-Item -ItemType Directory -Path $RunResultsRoot -Force)
    $runDirectory = [IO.DirectoryInfo]::new($RunResultsRoot)
    foreach ($existingDirectory in $runDirectory.GetDirectories()) {
        if (
            $existingDirectory.Name.Equals(
                $CurrentJobId,
                [StringComparison]::OrdinalIgnoreCase
            ) -and
            -not $existingDirectory.Name.Equals(
                $CurrentJobId,
                [StringComparison]::Ordinal
            )
        ) {
            throw "Refusing to replace job '$CurrentJobId' because '$($existingDirectory.Name)' already exists with different letter case."
        }
    }

    $jobDirectory = Join-Path $RunResultsRoot $CurrentJobId
    $backupDirectory = "${jobDirectory}.preexisting-" +
        [Guid]::NewGuid().ToString('N')
    $movedExisting = $false
    if (Test-Path -LiteralPath $jobDirectory -PathType Container) {
        [IO.Directory]::Move($jobDirectory, $backupDirectory)
        $movedExisting = $true
    }

    try {
        [IO.Directory]::Move($StagingDirectory, $jobDirectory)
    }
    catch {
        if ($movedExisting) {
            try {
                [IO.Directory]::Move($backupDirectory, $jobDirectory)
                $movedExisting = $false
            }
            catch {
                Write-Warning "Could not restore the previous results from '$backupDirectory': $_"
            }
        }
        throw
    }

    if ($movedExisting) {
        Remove-Item -LiteralPath $backupDirectory -Recurse -Force
    }
}

# Downloads every result blob for one job into an isolated local directory.
function Get-CloudJobResults {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][object]$State,
        [Parameter(Mandatory)][string]$CurrentJobId
    )

    Assert-CloudPathSegment -Name 'run ID' -Value ([string]$State.runId)
    Assert-CloudPathSegment -Name 'job ID' -Value $CurrentJobId

    $runResultsDirectory = Join-Path $cloudRoot "..\results\cloud\$($State.runId)"
    [void](New-Item -ItemType Directory -Path $runResultsDirectory -Force)
    $jobDirectory = Join-Path $runResultsDirectory $CurrentJobId
    $stagingDirectory = Join-Path $runResultsDirectory (
        ".staging-$CurrentJobId-" + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    )

    try {
        [void](New-Item -ItemType Directory -Path $stagingDirectory -Force)
        $stagingRoot = [IO.Path]::GetFullPath($stagingDirectory).TrimEnd(
            [IO.Path]::DirectorySeparatorChar,
            [IO.Path]::AltDirectorySeparatorChar
        ) + [IO.Path]::DirectorySeparatorChar

        $blobListJson = Invoke-AzStorageBlob -Arguments @(
            'list',
            '--account-name', $State.storageAccountName,
            '--container-name', $State.resultsContainer,
            '--prefix', "$CurrentJobId/",
            '--auth-mode', 'login',
            '--query', '[].name',
            '--output', 'json'
        )
        $blobNames = @($blobListJson | ConvertFrom-Json)
        if ($blobNames.Count -eq 0) {
            throw "No result blobs exist for job '$CurrentJobId'."
        }

        foreach ($blobNameValue in $blobNames) {
            $blobName = [string]$blobNameValue
            $prefix = "$CurrentJobId/"
            if (-not $blobName.StartsWith($prefix, [StringComparison]::Ordinal)) {
                throw "Result blob '$blobName' does not belong to job '$CurrentJobId'."
            }

            $relativePath = $blobName.Substring($prefix.Length)
            $pathSegments = @($relativePath -split '[\\/]')
            if (
                [string]::IsNullOrWhiteSpace($relativePath) -or
                [IO.Path]::IsPathRooted($relativePath) -or
                @(
                    $pathSegments | Where-Object {
                        $_ -in @('.', '..') -or
                        $_.Trim() -ne $_ -or
                        $_ -notmatch '^[A-Za-z0-9._ -]+$'
                    }
                ).Count -gt 0
            ) {
                throw "Result blob '$blobName' contains an invalid path."
            }

            $destination = Join-Path $stagingDirectory $relativePath
            $destinationPath = [string]$destination
            $normalizedDestination = [IO.Path]::GetFullPath($destination)
            if (
                -not $normalizedDestination.StartsWith(
                    $stagingRoot,
                    [StringComparison]::OrdinalIgnoreCase
                )
            ) {
                throw "Result blob '$blobName' escapes the staging directory."
            }

            [void](New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force)
            Assert-AzureCliValue -Name 'blob name' -Value $blobName
            Assert-AzureCliValue -Name 'destination path' -Value $destinationPath
            Invoke-AzStorageBlob -Arguments @(
                'download',
                '--account-name', $State.storageAccountName,
                '--container-name', $State.resultsContainer,
                '--name', $blobName,
                '--file', $destinationPath,
                '--auth-mode', 'login',
                '--overwrite', 'true',
                '--output', 'none'
            ) | Out-Null
        }

        $downloadedFiles = @(Get-ChildItem -LiteralPath $stagingDirectory -Recurse -File)
        if ($downloadedFiles.Count -eq 0) {
            throw "No result blobs were downloaded for job '$CurrentJobId'."
        }

        Publish-CloudJobResultsDirectory `
            -StagingDirectory $stagingDirectory `
            -RunResultsRoot $runResultsDirectory `
            -CurrentJobId $CurrentJobId
    }
    finally {
        Remove-Item -LiteralPath $stagingDirectory -Recurse -Force -ErrorAction SilentlyContinue
    }

    $jobDirectory
}

# Prints the benchmark measurements that matter for load-test comparisons.
function Show-CloudResultSummary {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$JobDirectory)

    $rows = @(
        foreach ($csvFile in Get-ChildItem -LiteralPath $JobDirectory -Filter '*.csv' -Recurse -File) {
            foreach ($row in Import-Csv -LiteralPath $csvFile.FullName) {
                [pscustomobject]@{
                    Client         = $row.client
                    Example        = $row.example
                    Protocol       = $row.protocol
                    Workers        = $row.workers
                    Concurrency    = $row.concurrency
                    'Throughput/RPS' = $row.completion_throughput
                    'Success%'     = $row.success_rate
                    'p50 ms'       = $row.lat_p50_ms
                    'p95 ms'       = $row.lat_p95_ms
                    'p99 ms'       = $row.lat_p99_ms
                    'Server CPU%'  = $row.srv_processor_usage_pct
                }
            }
        }
    )

    if ($rows.Count -eq 0) {
        Write-Warning "No CSV result rows were downloaded into '$JobDirectory'."
        return
    }

    $rows | Format-Table -AutoSize | Out-Host
}

# Runs one timed client job and always collects server logs before reporting failure.
function Invoke-CloudRun {
    [CmdletBinding()]
    param([string]$RequestedRunId)

    $state = Get-CloudState -RunId $RequestedRunId
    $null = Resolve-SubscriptionId -RequestedSubscriptionId $state.subscriptionId
    if (-not $state.deployedSha256) {
        throw "Run '$($state.runId)' has not been deployed. Run -Action Deploy first."
    }

    $safeLabel = if ($Label) { $Label } else { '' }
    $currentJobId = if ($JobId) {
        $JobId
    }
    else {
        @(
            [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss')
            [Guid]::NewGuid().ToString('N').Substring(0, 6)
            $safeLabel
        ) | Where-Object { $_ } | Join-String -Separator '-'
    }
    if (-not $currentJobId) {
        throw 'The selected job ID is empty. Use letters, digits, periods, underscores, or hyphens.'
    }
    Assert-CloudPathSegment -Name 'job ID' -Value $currentJobId

    $runResultsDirectory = Join-Path $cloudRoot "..\results\cloud\$($state.runId)"
    $localJobDirectory = Join-Path $runResultsDirectory $currentJobId
    if (Test-Path -LiteralPath $localJobDirectory -PathType Container) {
        throw "Local results already exist for job '$currentJobId'. Choose another -JobId."
    }
    $existingBlob = Invoke-AzStorageBlob -Arguments @(
        'list',
        '--account-name', $state.storageAccountName,
        '--container-name', $state.resultsContainer,
        '--prefix', "$currentJobId/",
        '--num-results', '1',
        '--auth-mode', 'login',
        '--query', '[0].name',
        '--output', 'tsv'
    )
    if (-not [string]::IsNullOrWhiteSpace([string]$existingBlob)) {
        throw "Remote results already exist for job '$currentJobId'. Choose another -JobId."
    }

    # Store reservations under a leading-dot prefix that Assert-ValidIdentifier rejects as a job ID,
    # so reservation blobs never collide with any "<job-id>/" results listing.
    try {
        Invoke-AzStorageBlob -Arguments @(
            'upload',
            '--if-none-match', '*',
            '--data', 'reserved',
            '--account-name', $state.storageAccountName,
            '--container-name', $state.resultsContainer,
            '--name', ".reservations/$currentJobId.reserved",
            '--auth-mode', 'login',
            '--output', 'none'
        ) | Out-Null
    }
    catch {
        if ($_ -match '412|BlobAlreadyExists|ConditionNotMet') {
            throw "Job ID '$currentJobId' is already reserved. Choose another -JobId."
        }
        throw
    }

    $state.latestJobId = $currentJobId
    Save-CloudState -State $state
    $scheme = if ($Tls) { 'https' } else { 'http' }
    $serverUrl = "${scheme}://$($state.serverPrivateIp):$Port"
    $resolvedClientArgs = @('-Server', $serverUrl)
    if ($Preset) {
        $resolvedClientArgs += @('-Preset', $Preset)
    }
    if ($safeLabel) {
        $resolvedClientArgs += @('-Name', $safeLabel)
    }
    $resolvedClientArgs += $ClientArgs
    $failure = $null
    $jobDirectory = $null
    try {
        Invoke-VmRunCommand `
            -SubscriptionId $state.subscriptionId `
            -ResourceGroup $state.resourceGroup `
            -VmName $state.serverVmName `
            -ScriptPath (Join-Path $cloudRoot 'lib\guest\server-start.sh') `
            -Parameters @(
                ConvertTo-RunCommandPayload -Parameters @{
                    PORT            = $Port
                    TLS             = $Tls.ToString().ToLowerInvariant()
                    SERVER_RUNTIME  = $ServerRuntime
                    LOGICAL_LATENCY = $LogicalLatency
                    PROCESSORS      = $Processors
                }
            ) | Out-Host

        Invoke-VmRunCommand `
            -SubscriptionId $state.subscriptionId `
            -ResourceGroup $state.resourceGroup `
            -VmName $state.clientVmName `
            -ScriptPath (Join-Path $cloudRoot 'lib\guest\client-run.sh') `
            -Parameters @(
                ConvertTo-RunCommandPayload -Parameters @{
                    STORAGE_ACCOUNT = [string]$state.storageAccountName
                    CONTAINER       = [string]$state.resultsContainer
                    JOB_ID          = $currentJobId
                    SERVER_URL      = $serverUrl
                    CLIENT_ARGS     = $resolvedClientArgs
                    SERVER_RUNTIME  = $ServerRuntime
                    TLS             = $Tls.ToString().ToLowerInvariant()
                }
            ) | Out-Host
    }
    catch {
        $failure = $_
    }
    finally {
        try {
            Invoke-VmRunCommand `
                -SubscriptionId $state.subscriptionId `
                -ResourceGroup $state.resourceGroup `
                -VmName $state.serverVmName `
                -ScriptPath (Join-Path $cloudRoot 'lib\guest\server-stop.sh') `
                -Parameters @(
                    ConvertTo-RunCommandPayload -Parameters @{
                        STORAGE_ACCOUNT = [string]$state.storageAccountName
                        CONTAINER       = [string]$state.resultsContainer
                        JOB_ID          = $currentJobId
                    }
                ) | Out-Host
        }
        catch {
            if (-not $failure) {
                $failure = $_
            }
            else {
                Write-Warning "Server log collection also failed: $_"
            }
        }
    }

    try {
        $jobDirectory = Get-CloudJobResults -State $state -CurrentJobId $currentJobId
        Write-Host "Results: $jobDirectory"
        Show-CloudResultSummary -JobDirectory $jobDirectory
    }
    catch {
        if (-not $failure) {
            throw
        }
        Write-Warning "Result download failed after the client failure: $_"
    }

    if ($failure) {
        throw $failure
    }
}

# Downloads and summarizes one previously completed job.
function Invoke-CloudResults {
    [CmdletBinding()]
    param([string]$RequestedRunId)

    $state = Get-CloudState -RunId $RequestedRunId
    $null = Resolve-SubscriptionId -RequestedSubscriptionId $state.subscriptionId
    $currentJobId = if ($JobId) { $JobId } elseif ($state.latestJobId) { [string]$state.latestJobId } else {
        throw "Run '$($state.runId)' has no latest job. Pass -JobId."
    }
    $jobDirectory = Get-CloudJobResults -State $state -CurrentJobId $currentJobId
    Write-Host "Results: $jobDirectory"
    Show-CloudResultSummary -JobDirectory $jobDirectory
}

# Reports stored state, resource-group existence, and VM power states.
function Invoke-CloudStatus {
    [CmdletBinding()]
    param([string]$RequestedRunId)

    $state = Get-CloudState -RunId $RequestedRunId
    $null = Resolve-SubscriptionId -RequestedSubscriptionId $state.subscriptionId
    $groupExists = Invoke-Az -Arguments @(
        'group', 'exists',
        '--subscription', $state.subscriptionId,
        '--name', $state.resourceGroup
    )
    $status = [ordered]@{
        RunId          = $state.runId
        ResourceGroup  = $state.resourceGroup
        Exists         = $groupExists
        CreatedUtc     = $state.createdUtc
        ExpiresUtc     = $state.expiresUtc
        DeployedSha256 = $state.deployedSha256
        LatestJobId    = $state.latestJobId
    }

    if ($groupExists.Trim().ToLowerInvariant() -eq 'true') {
        foreach ($vmName in @($state.serverVmName, $state.clientVmName)) {
            $status[$vmName] = Invoke-Az -Arguments @(
                'vm', 'get-instance-view',
                '--subscription', $state.subscriptionId,
                '--resource-group', $state.resourceGroup,
                '--name', $vmName,
                '--query', 'instanceView.statuses[?starts_with(code, `PowerState/`)].displayStatus | [0]',
                '--output', 'tsv'
            )
        }
    }
    [pscustomobject]$status | Format-Table -AutoSize | Out-Host
}

# Lists all resource groups that carry this automation's ownership tag.
function Invoke-CloudList {
    [CmdletBinding()]
    param()

    $subscription = Resolve-SubscriptionId -RequestedSubscriptionId $SubscriptionId
    $groups = Invoke-Az -Arguments @(
        'group', 'list',
        '--subscription', $subscription,
        '--query', "[?tags.ManagedBy=='oxidizer-cloud-load-test'].{ResourceGroup:name,Location:location,RunId:tags.RunId,ExpiresUtc:tags.ExpiresUtc,Owner:tags.Owner}",
        '--output', 'json'
    ) | ConvertFrom-Json
    @($groups) | Format-Table -AutoSize | Out-Host
}

# Deletes only the resource group whose ownership tags match local run state.
function Invoke-CloudDown {
    [CmdletBinding()]
    param([string]$RequestedRunId)

    $state = Get-CloudState -RunId $RequestedRunId
    $null = Resolve-SubscriptionId -RequestedSubscriptionId $state.subscriptionId
    $groupExists = Invoke-Az -Arguments @(
        'group', 'exists',
        '--subscription', $state.subscriptionId,
        '--name', $state.resourceGroup
    )
    if ($groupExists.Trim().ToLowerInvariant() -eq 'false') {
        Remove-CloudState -RunId $state.runId
        return
    }
    Assert-CloudResourceGroupOwnership `
        -SubscriptionId $state.subscriptionId `
        -ResourceGroup $state.resourceGroup `
        -RunId $state.runId

    $arguments = @(
        'group', 'delete',
        '--subscription', $state.subscriptionId,
        '--name', $state.resourceGroup,
        '--yes'
    )
    if ($NoWait) {
        $arguments += '--no-wait'
    }
    Invoke-Az -Arguments $arguments | Out-Null

    if (-not $NoWait) {
        $exists = Invoke-Az -Arguments @(
            'group', 'exists',
            '--subscription', $state.subscriptionId,
            '--name', $state.resourceGroup
        )
        if ($exists.Trim().ToLowerInvariant() -ne 'false') {
            throw "Resource group '$($state.resourceGroup)' still exists after deletion."
        }
        Remove-CloudState -RunId $state.runId
    }
    else {
        Write-Warning "Deletion started in the background. State remains at '$(Get-CloudStatePath -RunId $state.runId)'."
    }
}

# Provisions, deploys, runs, and attempts to remove a one-shot environment.
function Invoke-CloudRunAll {
    [CmdletBinding()]
    param()

    if ($NoWait) {
        throw 'RunAll requires synchronous cleanup and cannot use -NoWait.'
    }

    $effectiveRunId = if ($RunId) { $RunId } else { New-CloudRunId }
    $runFailure = $null
    $cleanupFailure = $null
    $createdByThisInvocation = $false
    try {
        $null = Invoke-CloudUp `
            -RequestedRunId $effectiveRunId `
            -StateWritten ([ref]$createdByThisInvocation)
        Invoke-CloudDeploy -RequestedRunId $effectiveRunId
        Invoke-CloudRun -RequestedRunId $effectiveRunId
    }
    catch {
        $runFailure = $_
    }
    finally {
        if ($createdByThisInvocation) {
            try {
                Invoke-CloudDown -RequestedRunId $effectiveRunId
            }
            catch {
                $cleanupFailure = $_
            }
        }
    }

    if ($cleanupFailure) {
        if ($runFailure) {
            Write-Warning "RunAll work failed before cleanup: $runFailure"
        }
        throw $cleanupFailure
    }
    if ($runFailure) {
        throw $runFailure
    }
}

switch ($Action) {
    'Up'      { Invoke-CloudUp -RequestedRunId $RunId | Out-Null }
    'Deploy'  { Invoke-CloudDeploy -RequestedRunId $RunId }
    'Run'     { Invoke-CloudRun -RequestedRunId $RunId }
    'Results' { Invoke-CloudResults -RequestedRunId $RunId }
    'Status'  { Invoke-CloudStatus -RequestedRunId $RunId }
    'List'    { Invoke-CloudList }
    'Down'    { Invoke-CloudDown -RequestedRunId $RunId }
    'RunAll'  { Invoke-CloudRunAll }
}
