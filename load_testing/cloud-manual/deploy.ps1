# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

<#
.SYNOPSIS
    Idempotent provisioner for the HTTP load test environment in Azure.

.DESCRIPTION
    Creates (or updates to converge) the load-test resources in the
    the selected resource group and subscription:

      - 3x Linux VMs (Azure Linux 3, Standard_HB176rs_v4)
      - 2x Windows VMs (Windows Server 2025, Standard_HB176rs_v4)
      - Each VM lives in its own single-instance VMSS Flex (for fleet automation)
      - VNet + NSG + Standard Bastion (tunneling + native client)
      - Azure Network Security Perimeter
      - Key Vault holding the oxuser password and SSH private key
      - Microsoft.Compute/sshPublicKeys resource holding the oxuser public key

    Re-running this script is safe when the first-boot payloads are unchanged
    and is the supported way to converge missing or drifted mutable resources.
    First-boot payload changes require recreating the environment; run
    teardown.ps1 without -Purge, then run this script.

    teardown.ps1 soft-deletes the Key Vault by default. This script derives the
    same deterministic vault name, recovers that vault before reading secrets,
    and therefore reuses the existing Windows password and SSH key. Only
    teardown.ps1 -Purge intentionally prevents recovery and causes a re-key.

    Subscription-level prerequisites that are NOT idempotent in the usual sense
    (feature flags / RP registrations) are checked + re-applied on every run so
    a torn-down subscription self-heals.

.PARAMETER OperatorsGroupName
    The Azure AD security group whose members operate the environment. Members
    receive Key Vault Secrets Officer on the load-test Key Vault.

.PARAMETER SubscriptionId
    Target subscription.

.PARAMETER ResourceGroupName
    Target resource group. Defaults to `loadtests`.

.PARAMETER VmSku
    Azure VM size for every load-test VM (Linux and Windows alike). Defaults
    to `Standard_HB176rs_v4` (the production load-test SKU). Override for
    development/testing on a more easily-available SKU, e.g.
    `-VmSku Standard_D8s_v5`.

.PARAMETER Location
    Azure region. Defaults to `southcentralus`.

.PARAMETER NamePrefix
    Prefix for every named resource. Defaults to `oxld`.

.PARAMETER SshPrivateKeyFile
    Local path that receives the Key Vault key. The default path identifies the
    subscription, resource group, and name prefix. Supplying this parameter
    permits import of an existing local key when the vault has no SSH secrets.

.PARAMETER SkipPrerequisites
    Skip subscription-level feature/provider registration. Useful for fast
    re-runs when you know prerequisites are already in place.

.PARAMETER SkipQuotaCheck
    Skip the HB176rs_v4 quota / region availability preflight check.

.PARAMETER NoDeallocate
    Leave VMs running after their first-boot status is verified. Useful for
    diagnosing a failed first boot. Default: deallocate after verification.

.EXAMPLE
    pwsh -File deploy.ps1 `
        -SubscriptionId <subscription-id> `
        -OperatorsGroupName <group-name> `
        -ResourceGroupName loadtests `
        -NamePrefix oxld

.EXAMPLE
    # After AAD group is created with a non-default name:
    pwsh -File deploy.ps1 `
        -SubscriptionId <subscription-id> `
        -OperatorsGroupName 'oxidizer-loadtest-operators' `
        -ResourceGroupName loadtests `
        -NamePrefix oxld

.EXAMPLE
    # Recreate the environment with current first-boot payloads while preserving
    # the Windows password and SSH key through Key Vault recovery:
    pwsh -File teardown.ps1 -SubscriptionId <subscription-id> `
        -ResourceGroupName loadtests -NamePrefix oxld
    pwsh -File deploy.ps1 -SubscriptionId <subscription-id> `
        -OperatorsGroupName <group-name> -ResourceGroupName loadtests -NamePrefix oxld

.NOTES
    Prerequisites for the human running this script:
      - Azure CLI 2.60+ (Bicep CLI is auto-installed by this script if missing)
      - Owner on the target subscription (needed for role assignments + feature
        registration + resource creation across multiple RPs)
      - Membership in the operators Azure AD group (so role-assignment
        propagation results in working KV access for the deployer)
      - OpenSSH client installed (ssh-keygen). Standard on Windows 10+ and Linux.
      - `az login` already completed
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$OperatorsGroupName,
    [Parameter(Mandatory)][string]$SubscriptionId,
    [string]$ResourceGroupName  = 'loadtests',
    [string]$Location           = 'southcentralus',
    [string]$NamePrefix         = 'oxld',
    [string]$VmSku              = 'Standard_HB176rs_v4',
    [AllowNull()][string]$SshPrivateKeyFile,
    [switch]$SkipPrerequisites,
    [switch]$SkipQuotaCheck,
    [switch]$NoDeallocate
)

Set-StrictMode -Version Latest
$PSNativeCommandUseErrorActionPreference = $false

$ErrorActionPreference = 'Stop'
$ProgressPreference    = 'SilentlyContinue'
# NOTE: We deliberately do NOT enable $PSNativeCommandUseErrorActionPreference
# here. This script inspects $LASTEXITCODE on purpose: Invoke-AzJson retries az
# on transient network failures, and several Key Vault calls branch on a
# non-zero exit to decide whether a secret/vault already exists (idempotency).
# Auto-throwing on the first non-zero exit would defeat both. The operator helper
# scripts (Connect-Vm/Stop-Vm/teardown/Get-Credentials) have no such needs and
# enable the toggle instead.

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

function ConvertTo-PowerShellSingleQuotedString {
    param([Parameter(Mandatory)][string]$Value)

    "'" + ($Value -replace "'", "''") + "'"
}

$sshPrivateKeyFileWasProvided = $PSBoundParameters.ContainsKey('SshPrivateKeyFile')
if (-not $sshPrivateKeyFileWasProvided) {
    $SshPrivateKeyFile = Get-DefaultSshPrivateKeyFile -Subscription $SubscriptionId `
        -ResourceGroup $ResourceGroupName -Prefix $NamePrefix
}
$SshPrivateKeyFile = Resolve-LiteralFilePath -Path $SshPrivateKeyFile

# Resolve script-relative paths once.
$ScriptDir       = $PSScriptRoot
$LibDir          = Join-Path $ScriptDir 'lib'
$BicepDir        = Join-Path $LibDir 'bicep'
$BicepKvBootstrap = Join-Path $BicepDir 'kv-bootstrap.bicep'
$BicepMain        = Join-Path $BicepDir 'main.bicep'
$CloudInitPath   = Join-Path $LibDir 'cloud-init-linux.yaml'
$WindowsInstaller = Join-Path $LibDir 'Install-AppsWindows.ps1'

# These counts define the supported environment topology. They are passed to
# Bicep and also generate the exact names used to credit existing VM quota.
$LinuxVmCount = 3
$WindowsVmCount = 2
$ManagedVmNames = @(
    foreach ($index in 1..$LinuxVmCount) { "$NamePrefix-lin-$index" }
    foreach ($index in 1..$WindowsVmCount) { "$NamePrefix-win-$index" }
)

# Secrets we own in the KV.
$SecretWindowsPassword = 'oxuser-windows-password'
$SecretSshPrivate      = 'oxuser-ssh-private'
$SecretSshPublic       = 'oxuser-ssh-public'

# Subscription-level features we require. Documented in the design.
# - EncryptionAtHost: required to set securityProfile.encryptionAtHost on VMs
$RequiredFeatures = @(
    @{ Namespace = 'Microsoft.Compute'; Name = 'EncryptionAtHost' }
)
$RequiredProviders = @(
    'Microsoft.Compute',
    'Microsoft.Network',
    'Microsoft.KeyVault',
    'Microsoft.Authorization'
)

# ---------------- Helpers ----------------

function Write-Step {
    param([string]$Message)
    $stamp = (Get-Date -Format 'HH:mm:ss')
    Write-Host "[$stamp] $Message" -ForegroundColor Cyan
}

function Write-Info {
    param([string]$Message)
    $stamp = (Get-Date -Format 'HH:mm:ss')
    Write-Host "[$stamp]   $Message"
}

function Invoke-AzJson {
    <#
        Wrap `az` invocation. Throws on non-zero exit. Always returns parsed JSON
        (or $null when --query produced nothing).

        Implementation note: we redirect stderr to a temp file rather than
        merging with stdout (`2>&1`). The Azure CLI emits informational
        warnings to stderr (e.g. "Once the feature is registered, invoking
        ...") and merging would poison ConvertFrom-Json with non-JSON lines.
        We also pass --only-show-errors so the surviving stderr stream stays
        focused on actual errors.

        Transient HTTP / socket failures (e.g. `WinError 10048` from Windows
        TIME_WAIT exhaustion) are retried with exponential backoff before
        being surfaced.
    #>
    param(
        [Parameter(Mandatory = $true)]
        [string[]]$Args,
        [int]$MaxAttempts = 4
    )
    $stderrFile = [System.IO.Path]::GetTempFileName()
    $argsAugmented = @($Args) + '--only-show-errors'
    try {
        for ($attempt = 1; $attempt -le $MaxAttempts; $attempt++) {
            $raw = & az @argsAugmented 2>$stderrFile
            if ($LASTEXITCODE -eq 0) {
                if (-not $raw) { return $null }
                return ($raw -join "`n") | ConvertFrom-Json
            }
            $stderr = if (Test-Path -LiteralPath $stderrFile) {
                (Get-Content -LiteralPath $stderrFile -Raw)
            }
            else {
                ''
            }
            $isTransient = $stderr -match 'WinError 10048|Connection aborted|RemoteDisconnected|Read timed out|Temporary failure in name resolution|HTTPSConnectionPool|Failed to establish a new connection'
            if ($isTransient -and $attempt -lt $MaxAttempts) {
                $delay = [Math]::Min(30, [Math]::Pow(2, $attempt) * 3)
                Write-Warning "Transient az failure (attempt $attempt/$MaxAttempts); retrying in $delay s. Detail: $($stderr -replace '\s+', ' ' | Out-String).Trim()"
                Start-Sleep -Seconds $delay
                continue
            }
            throw "az $($Args -join ' ') failed (exit $LASTEXITCODE): $stderr"
        }
    }
    finally {
        Remove-Item -LiteralPath $stderrFile -Force -ErrorAction SilentlyContinue
    }
}

function New-RandomPassword {
    <#
        Cryptographically strong 24-char password satisfying Azure's Windows VM
        admin password complexity (>=3 of: lower / upper / digit / non-alphanumeric).
    #>
    $upper  = [char[]]'ABCDEFGHJKLMNPQRSTUVWXYZ'   # exclude lookalikes I, O
    $lower  = [char[]]'abcdefghjkmnpqrstuvwxyz'    # exclude lookalikes i, l, o
    $digits = [char[]]'23456789'                   # exclude 0, 1
    $sym    = [char[]]'!@#$%^&*()-_=+[]{}'         # safe for VM admin password
    $all    = $upper + $lower + $digits + $sym

    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    $buf = New-Object byte[] 4
    function Pick($set) {
        $rng.GetBytes($buf)
        $idx = [BitConverter]::ToUInt32($buf, 0) % $set.Length
        return $set[$idx]
    }

    # Guarantee at least one of each class.
    $chars = @(Pick $upper; Pick $lower; Pick $digits; Pick $sym)
    while ($chars.Count -lt 24) { $chars += Pick $all }

    # Shuffle (Fisher-Yates) so the guaranteed chars don't sit at the start.
    for ($i = $chars.Count - 1; $i -gt 0; $i--) {
        $rng.GetBytes($buf)
        $j = [BitConverter]::ToUInt32($buf, 0) % ($i + 1)
        $tmp = $chars[$i]; $chars[$i] = $chars[$j]; $chars[$j] = $tmp
    }
    return -join $chars
}

function New-DeterministicKvName {
    <#
        Key Vault names are globally unique and capped at 24 chars. Build a
        deterministic name from subscription + RG so re-runs target the same
        vault even after a teardown+rebuild.
    #>
    param(
        [Parameter(Mandatory = $true)] [string]$Prefix,
        [Parameter(Mandatory = $true)] [string]$SubscriptionId,
        [Parameter(Mandatory = $true)] [string]$ResourceGroup
    )
    $hashInput = "$SubscriptionId/$ResourceGroup"
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($hashInput))
    $hex = ([BitConverter]::ToString($bytes) -replace '-', '').ToLowerInvariant().Substring(0, 8)
    return "$Prefix-kv-$hex"  # e.g. oxld-kv-3f2a91b7
}

function Ensure-AzLoggedIn {
    Write-Step 'Verifying Azure CLI login'
    $account = Invoke-AzJson @('account', 'show', '-o', 'json')
    if (-not $account) {
        throw 'Not logged in. Run `az login` and re-run this script.'
    }
    Write-Info "Logged in as $($account.user.name) (tenant $($account.tenantId))"
}

function Ensure-Subscription {
    param([string]$SubscriptionId)
    Write-Step "Selecting subscription $SubscriptionId"
    & az account set --subscription $SubscriptionId | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Failed to select subscription $SubscriptionId" }
    $current = Invoke-AzJson @('account', 'show', '-o', 'json')
    Write-Info "Active subscription: $($current.name)"
}

function Ensure-BicepCli {
    Write-Step 'Checking Bicep CLI'
    $ver = & az bicep version 2>&1
    if ($LASTEXITCODE -ne 0) {
        Write-Info 'Bicep CLI missing; installing...'
        & az bicep install | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Failed to install Bicep CLI.' }
        $ver = & az bicep version 2>&1
    }
    Write-Info $ver
}

function Ensure-FeaturesRegistered {
    param([object[]]$Features)
    Write-Step 'Registering subscription features (idempotent)'
    foreach ($f in $Features) {
        $state = Invoke-AzJson @('feature', 'show', '--namespace', $f.Namespace, '--name', $f.Name, '-o', 'json')
        $current = if ($state) { $state.properties.state } else { 'NotRegistered' }
        if ($current -eq 'Registered') {
            Write-Info "$($f.Namespace)/$($f.Name): already Registered"
            continue
        }
        Write-Info "$($f.Namespace)/$($f.Name): state=$current -> registering"
        Invoke-AzJson @('feature', 'register', '--namespace', $f.Namespace, '--name', $f.Name, '-o', 'json') | Out-Null
    }
}

function Ensure-ProvidersRegistered {
    param([string[]]$Providers)
    Write-Step 'Registering resource providers (idempotent)'
    foreach ($p in $Providers) {
        $current = Invoke-AzJson @('provider', 'show', '--namespace', $p, '-o', 'json')
        if ($current.registrationState -eq 'Registered') {
            Write-Info "$p`: already Registered"
            continue
        }
        Write-Info "$p`: state=$($current.registrationState) -> registering"
        Invoke-AzJson @('provider', 'register', '--namespace', $p, '-o', 'json') | Out-Null
    }
}

function Wait-ForFeatures {
    param([object[]]$Features, [int]$TimeoutSeconds = 300)
    Write-Step 'Waiting for features to reach Registered state (up to 5 min)'
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    foreach ($f in $Features) {
        while ($true) {
            $state = Invoke-AzJson @('feature', 'show', '--namespace', $f.Namespace, '--name', $f.Name, '-o', 'json')
            if ($state.properties.state -eq 'Registered') {
                Write-Info "$($f.Namespace)/$($f.Name): Registered"
                break
            }
            if ((Get-Date) -gt $deadline) {
                Write-Warning "$($f.Namespace)/$($f.Name) still in state $($state.properties.state) after $TimeoutSeconds s. Re-running provider register and continuing; deployment may fail if registration hasn't completed by the time it's needed."
                Invoke-AzJson @('provider', 'register', '--namespace', $f.Namespace, '-o', 'json') | Out-Null
                break
            }
            Start-Sleep -Seconds 10
        }
    }
}

function Confirm-VmSkuAvailable {
    <#
        Confirms the requested VM SKU is offered in the target region (not
        restricted), then checks that the relevant vCPU family quota covers the
        deployment's net new usage. Existing managed VMs in the same family
        already hold quota that an update can reuse.
    #>
    param(
        [string]$Location,
        [string]$VmSku,
        [string]$ResourceGroupName,
        [string[]]$ManagedVmNames
    )
    Write-Step "Pre-flight: SKU $VmSku in $Location"
    $skus = Invoke-AzJson @('vm', 'list-skus', '-l', $Location, '--size', $VmSku, '-o', 'json')
    $matching = @($skus | Where-Object { $_.name -eq $VmSku }) | Select-Object -First 1
    if (-not $matching) {
        throw "VM SKU $VmSku is not offered in $Location. Pick a different region or SKU. Use ``az vm list-skus -l $Location --size $VmSku`` to verify."
    }
    $restrictions = $matching.restrictions | Where-Object { $_.type -eq 'Location' }
    if ($restrictions) {
        throw "VM SKU $VmSku is restricted in $Location`: $($restrictions | ConvertTo-Json -Depth 5)"
    }
    $coresCap = ($matching.capabilities | Where-Object { $_.name -eq 'vCPUs' }).value
    if (-not $coresCap) { $coresCap = ($matching.capabilities | Where-Object { $_.name -eq 'vCPUsAvailable' }).value }
    if (-not $coresCap) { throw "Could not determine the vCPU count for $VmSku." }
    $coresPerVm = [int]$coresCap
    $family = $matching.family
    if (-not $family) { throw "Could not determine SKU family for $VmSku." }
    $totalVmCount = $ManagedVmNames.Count
    $requiredCores = $coresPerVm * $totalVmCount
    Write-Info "SKU available. Family=$family, vCPUs/VM=$coresPerVm, required total=$requiredCores."

    Write-Step "Pre-flight: $family vCPU quota in $Location"
    $usage = Invoke-AzJson @('vm', 'list-usage', '-l', $Location, '-o', 'json')
    $famQuota = @($usage | Where-Object { $_.name.value -eq $family }) | Select-Object -First 1
    if (-not $famQuota) {
        Write-Warning "Could not find quota entry for family '$family'. Continuing, but deployment may hit OperationNotAllowed if quota is 0."
        return
    }
    # az vm list-usage returns currentValue/limit as JSON strings, so cast to int
    # before any arithmetic comparison; otherwise -lt does lexicographic comparison
    # (e.g. "100" -lt "20" is $true).
    $limit = [int]$famQuota.limit
    $current = [int]$famQuota.currentValue
    Write-Info "$($famQuota.name.localizedValue): $current/$limit used"

    $existingFamilyCores = 0
    $normalizedLocation = $Location -replace '\s', ''
    $resourceGroupExists = Invoke-AzJson @('group', 'exists', '-n', $ResourceGroupName, '-o', 'json')
    if ($resourceGroupExists) {
        $existingManagedVms = @(
            Invoke-AzJson @('vm', 'list', '-g', $ResourceGroupName, '-o', 'json') |
                Where-Object {
                    ($ManagedVmNames -contains $_.name) -and
                    (($_.location -replace '\s', '') -eq $normalizedLocation)
                }
        )
        $skuMetadataByName = @{}
        $skuMetadataByName[$VmSku] = $matching
        foreach ($skuGroup in @($existingManagedVms | Group-Object { $_.hardwareProfile.vmSize })) {
            $existingSkuName = [string]$skuGroup.Name
            $existingSku = $skuMetadataByName[$existingSkuName]
            if (-not $existingSku) {
                $existingSkus = Invoke-AzJson @('vm', 'list-skus', '-l', $Location, '--size', $existingSkuName, '-o', 'json')
                $existingSku = @($existingSkus | Where-Object { $_.name -eq $existingSkuName }) |
                    Select-Object -First 1
                $skuMetadataByName[$existingSkuName] = $existingSku
            }
            if (-not $existingSku) {
                Write-Warning "Could not determine the SKU family for existing VM size '$existingSkuName'; its quota cannot be credited."
                continue
            }
            if ($existingSku.family -ne $family) { continue }

            $existingCoresCap = ($existingSku.capabilities | Where-Object { $_.name -eq 'vCPUs' }).value
            if (-not $existingCoresCap) {
                $existingCoresCap = ($existingSku.capabilities | Where-Object { $_.name -eq 'vCPUsAvailable' }).value
            }
            if (-not $existingCoresCap) {
                Write-Warning "Could not determine the vCPU count for existing VM size '$existingSkuName'; its quota cannot be credited."
                continue
            }
            $existingFamilyCores += [int]$existingCoresCap * $skuGroup.Count
        }
    }

    # Never credit more cores than Azure includes in the usage value being
    # checked, even if the VM and usage queries briefly observe different state.
    $creditedCores = [Math]::Min($existingFamilyCores, $current)
    $additionalCores = [Math]::Max(0, $requiredCores - $creditedCores)
    Write-Info "Existing managed VMs provide $creditedCores reusable family vCPUs; deployment needs $additionalCores additional."
    $availableCores = [Math]::Max(0, $limit - $current)
    if ($additionalCores -gt $availableCores) {
        $requiredLimit = $current + $additionalCores
        throw @"
$family vCPU quota in ${Location}: $current/$limit used. This deployment can reuse $creditedCores family vCPUs and needs $additionalCores additional, but only $availableCores are available.
Delete other VMs in this family (deallocating does not release quota), or request a quota increase.
  az quota update --resource-name $family --scope /subscriptions/$($SubscriptionId)/providers/Microsoft.Compute/locations/$Location --limit-object value=$requiredLimit
"@
    }
}

function Resolve-OperatorsGroup {
    param([string]$GroupName)
    Write-Step "Resolving operators group '$GroupName'"
    $g = Invoke-AzJson @('ad', 'group', 'show', '--group', $GroupName, '-o', 'json')
    if (-not $g) {
        throw "Could not find Azure AD group '$GroupName'. Pass -OperatorsGroupName with the correct name."
    }
    Write-Info "Group object ID: $($g.id)"
    return $g.id
}

function Ensure-ResourceGroup {
    param([string]$Name, [string]$Location)
    Write-Step "Ensuring resource group $Name in $Location"
    Invoke-AzJson @('group', 'create', '-n', $Name, '-l', $Location, '-o', 'json') | Out-Null
}

function Invoke-BicepDeployment {
    param(
        [string]$Name,
        [string]$ResourceGroup,
        [string]$TemplateFile,
        [hashtable]$Parameters
    )
    # Write parameters to a temp file so secure strings don't get echoed on a
    # command line. Cleaned up in finally.
    $paramsFile = New-TemporaryFile
    try {
        $body = @{
            '$schema'      = 'https://schema.management.azure.com/schemas/2019-04-01/deploymentParameters.json#'
            contentVersion = '1.0.0.0'
            parameters     = @{}
        }
        foreach ($k in $Parameters.Keys) {
            $body.parameters[$k] = @{ value = $Parameters[$k] }
        }
        $body | ConvertTo-Json -Depth 10 |         Set-Content -LiteralPath $paramsFile.FullName -Encoding utf8

        Write-Step "Deploying $Name (Bicep: $TemplateFile)"
        $result = Invoke-AzJson @(
            'deployment', 'group', 'create',
            '--name', $Name,
            '--resource-group', $ResourceGroup,
            '--template-file', $TemplateFile,
            '--parameters', "@$($paramsFile.FullName)",
            '-o', 'json'
        )
        return $result
    }
    finally {
        Remove-Item -LiteralPath $paramsFile.FullName -Force -ErrorAction SilentlyContinue
    }
}

function Ensure-Secret {
    <#
        Writes a secret to KV only if missing. Returns the value currently in
        KV (so callers see the existing value if it was already present, which
        is critical for preserving access to existing VMs).
    #>
    param(
        [string]$VaultName,
        [string]$SecretName,
        [string]$NewValueIfMissing
    )
    $existing = & az keyvault secret show --vault-name $VaultName --name $SecretName --query value -o tsv 2>$null
    if ($LASTEXITCODE -eq 0 -and $existing) {
        Write-Info "Secret '$SecretName': already present, reusing"
        return $existing
    }
    Write-Info "Secret '$SecretName': missing, creating"
    $tmp = New-TemporaryFile
    try {
        Set-Content -LiteralPath $tmp.FullName -Value $NewValueIfMissing -Encoding utf8 -NoNewline
        & az keyvault secret set --vault-name $VaultName --name $SecretName --file $tmp.FullName | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Failed to write secret '$SecretName'." }
    }
    finally {
        Remove-Item -LiteralPath $tmp.FullName -Force -ErrorAction SilentlyContinue
    }
    return $NewValueIfMissing
}

function ConvertTo-Base64Utf8 {
    param([string]$Text)
    return [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($Text))
}

function Wait-ForRoleAssignmentPropagation {
    <#
        Role assignments can take 30-60s to propagate. We test by attempting a
        no-op KV operation (list secrets); when it stops returning 403, we know
        propagation is done.
    #>
    param(
        [string]$VaultName,
        [int]$TimeoutSeconds = 180
    )
    Write-Step 'Waiting for KV role assignment to propagate'
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    $lastErr = ''
    while ((Get-Date) -lt $deadline) {
        $lastErr = (& az keyvault secret list --vault-name $VaultName --maxresults 1 -o json 2>&1) -join ''
        if ($LASTEXITCODE -eq 0) {
            Write-Info 'Role assignment effective.'
            return
        }
        Start-Sleep -Seconds 10
    }
    throw @"
Timed out waiting for KV role assignment to propagate on '$VaultName' after $TimeoutSeconds s.

Last error from `az keyvault secret list`:
$lastErr

$(
    if ($lastErr -match 'ForbiddenByNsp') {
@"
Detected `ForbiddenByNsp`. The Network Security Perimeter on this Key Vault is rejecting the call from the deployer's public IP. Check the perimeter's inbound rules.

Fix: loosen or replace the NSP inbound rule. The shipped design uses `addressPrefixes: ['0.0.0.0/0']` — restore that via:
  az rest --method delete --url 'https://management.azure.com/subscriptions/$($SubscriptionId)/resourceGroups/$ResourceGroupName/providers/Microsoft.Network/networkSecurityPerimeters/${NamePrefix}-nsp/profiles/default/accessRules/<existing-rule-name>?api-version=2024-06-01-preview'
  az rest --method put --url 'https://management.azure.com/subscriptions/$($SubscriptionId)/resourceGroups/$ResourceGroupName/providers/Microsoft.Network/networkSecurityPerimeters/${NamePrefix}-nsp/profiles/default/accessRules/allow-inbound-public?api-version=2024-06-01-preview' --body '{\"location\":\"$Location\",\"properties\":{\"direction\":\"Inbound\",\"addressPrefixes\":[\"0.0.0.0/0\"]}}'
Then re-run this script. See `Caveats > Network Security Perimeter target` in README.md for the rationale.
"@
    }
    else {
@"
Most likely cause: the signed-in principal ($((& az ad signed-in-user show --query userPrincipalName -o tsv 2>$null))) is NOT a member of '$OperatorsGroupName'. The deploy.ps1 grants Key Vault Secrets Officer to that group, so the deployer must transitively be in the group for secret-write operations to succeed.

Fix: add yourself to '$OperatorsGroupName' (or pass -OperatorsGroupName <a-group-you're-in>) and re-run.
"@
    }
)
"@
}

function Restore-SoftDeletedKeyVaultIfPresent {
    <#
        If a previous teardown left a soft-deleted Key Vault with the same
        deterministic name, recover it BEFORE phase 1 attempts to create it.
        Without this, phase 1 fails with `ConflictError: A vault with the same
        name already exists in deleted state`. Recovery preserves all secrets,
        which is the whole reason we don't use purge protection.
    #>
    param([string]$VaultName, [string]$Location, [string]$ResourceGroupName)
    Write-Step "Checking for soft-deleted Key Vault '$VaultName'"
    $deleted = & az keyvault list-deleted --query "[?name=='$VaultName'] | [0]" -o json --only-show-errors 2>$null | ConvertFrom-Json
    if (-not $deleted) {
        Write-Info 'None found.'
        return
    }
    if ($deleted.properties.location -ne $Location) {
        throw "A soft-deleted Key Vault '$VaultName' exists but is in region '$($deleted.properties.location)', not '$Location'. Either recover it manually into the correct region or wait for the soft-delete retention to expire."
    }
    Write-Info "Recovering soft-deleted Key Vault (deleted on $($deleted.properties.deletionDate))"
    & az keyvault recover --name $VaultName --resource-group $ResourceGroupName --location $Location | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Failed to recover soft-deleted Key Vault '$VaultName'." }
}

function Get-KvSecretText {
    <#
        Read a Key Vault secret as a single string with LF line endings, or $null
        when the secret is absent.

        `az ... -o tsv` prints a multi-line secret value verbatim, but PowerShell
        captures a native command's multi-line stdout as a string ARRAY (one
        element per line). Rejoining the lines with LF here keeps multi-line
        material such as PEM private keys intact; without it, a later
        `Set-Content -NoNewline` concatenates the lines with no separator and
        produces an unparseable key.
    #>
    param([string]$VaultName, [string]$SecretName)
    $raw = & az keyvault secret show --vault-name $VaultName --name $SecretName --query value -o tsv --only-show-errors 2>&1
    $exitCode = $LASTEXITCODE
    if ($exitCode -ne 0) {
        $errorText = @($raw | ForEach-Object { $_.ToString() }) -join "`n"
        # A failed read can mean the secret does not exist, or it can mean the
        # caller could not determine whether it exists. Only the former permits
        # the credential-resolution flow to generate a replacement.
        $isAbsent = $errorText -match '(?i)SecretNotFound|\b(?:HTTP(?:\s+status)?(?:\s+code)?|status(?:\s+code)?)\s*[:=]?\s*404\b|was not found in this key vault'
        if ($isAbsent) {
            return $null
        }

        throw "Failed to read Key Vault secret '$SecretName' from '$VaultName' (exit $exitCode): $errorText"
    }
    if ($null -eq $raw -or @($raw).Count -eq 0) {
        throw "Azure CLI returned no value for Key Vault secret '$SecretName' from '$VaultName'."
    }
    return (($raw -join "`n") -replace "`r", '')
}

function Resolve-SshKeyPair {
    <#
        Reconcile SSH key material across the Key Vault and a local file. KV
        is the source of truth once secrets exist there. The local file is a
        convenience for `ssh.exe`, mirrored from KV.

        Flow:
          - KV has both halves -> mirror to the default local path, or verify
            an explicitly supplied local key before reusing KV.
          - KV has one half -> recover the missing half from a matching
            private key, otherwise fail without changing credential files.
          - KV has no SSH secrets -> import an explicitly supplied private key,
            deriving its public half when necessary, or generate a new pair.
    #>
    param(
        [string]$VaultName,
        [string]$LocalPrivateKeyPath,
        [string]$SecretPublic,
        [string]$SecretPrivate,
        [bool]$ImportLocalKey
    )

    $kvPublic  = Get-KvSecretText -VaultName $VaultName -SecretName $SecretPublic
    $kvPrivate = Get-KvSecretText -VaultName $VaultName -SecretName $SecretPrivate
    $haveKv = $kvPublic -and $kvPrivate

    $localPub = "$LocalPrivateKeyPath.pub"
    $localPrivateExists = Test-Path -LiteralPath $LocalPrivateKeyPath
    $localPublicExists = Test-Path -LiteralPath $localPub

    function Get-PublicKeyIdentity {
        param([Parameter(Mandatory)][string]$PublicKey)

        $parts = @($PublicKey.Trim() -split '\s+')
        if ($parts.Count -lt 2) {
            throw 'An SSH public key was empty or malformed.'
        }
        return "$($parts[0]) $($parts[1])"
    }

    function Get-DerivedPublicKey {
        param([Parameter(Mandatory)][string]$PrivateKeyPath)

        $sshKeygen = Get-Command ssh-keygen -ErrorAction SilentlyContinue
        if (-not $sshKeygen) {
            throw 'ssh-keygen not found on PATH. Install OpenSSH client to derive the SSH public key.'
        }

        $raw = & ssh-keygen -y -f $PrivateKeyPath 2>&1
        if ($LASTEXITCODE -ne 0) {
            throw "Unable to derive an SSH public key from '$PrivateKeyPath' (ssh-keygen exit $LASTEXITCODE). The file is not a usable unencrypted OpenSSH private key."
        }

        $publicKey = ($raw -join "`n").Trim()
        if (-not $publicKey) {
            throw "ssh-keygen did not return a public key for '$PrivateKeyPath'."
        }
        return $publicKey
    }

    function Get-DerivedPublicKeyFromText {
        param([Parameter(Mandatory)][string]$PrivateKey)

        # ssh-keygen requires a file. Keep the transient copy outside the
        # credential path so validation cannot alter either local key file.
        $privateKeyFile = New-TemporaryFile
        try {
            Set-Content -LiteralPath $privateKeyFile.FullName `
                -Value ($PrivateKey.TrimEnd("`n") + "`n") `
                -Encoding utf8 -NoNewline
            return Get-DerivedPublicKey -PrivateKeyPath $privateKeyFile.FullName
        }
        finally {
            Remove-Item -LiteralPath $privateKeyFile.FullName -Force -ErrorAction SilentlyContinue
        }
    }

    function Test-PublicKeyMatch {
        param(
            [Parameter(Mandatory)][string]$Left,
            [Parameter(Mandatory)][string]$Right
        )
        return (Get-PublicKeyIdentity -PublicKey $Left) -ceq (Get-PublicKeyIdentity -PublicKey $Right)
    }

    if ($haveKv) {
        if ($localPrivateExists) {
            $localDerived = Get-DerivedPublicKey -PrivateKeyPath $LocalPrivateKeyPath
            $localPrivateMatches = Test-PublicKeyMatch -Left $localDerived -Right $kvPublic
            $localPublicMatches = -not $localPublicExists -or `
                (Test-PublicKeyMatch -Left (Get-Content -LiteralPath $localPub -Raw) -Right $kvPublic)

            if ($localPrivateMatches -and $localPublicMatches) {
                Write-Info "SSH key in KV matches local key at $LocalPrivateKeyPath"
                return @{ PublicKey = $kvPublic.TrimEnd(); PrivateKey = $kvPrivate }
            }

            if ($ImportLocalKey) {
                throw "The explicitly supplied SSH key at '$LocalPrivateKeyPath' does not match the complete SSH key pair in Key Vault '$VaultName'. No local key files were changed."
            }

            Write-Warning "Local SSH key at $LocalPrivateKeyPath disagrees with Key Vault. Overwriting the default local files with the KV copy (KV is source of truth)."
        }
        elseif ($localPublicExists) {
            $localPublicMatches = Test-PublicKeyMatch -Left (Get-Content -LiteralPath $localPub -Raw) -Right $kvPublic
            if (-not $localPublicMatches -and $ImportLocalKey) {
                throw "The explicitly supplied public key '$localPub' does not match the public SSH key in Key Vault '$VaultName'. No local key files were changed."
            }
        }

        Write-Info "Restoring SSH key from Key Vault to $LocalPrivateKeyPath"
        $dir = Split-Path -LiteralPath $LocalPrivateKeyPath
        if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
        # Mirror both halves with exactly one trailing LF, matching ssh-keygen output.
        # Preserve any existing file selected explicitly; mismatches already
        # fail above, so only missing halves need to be restored in that mode.
        if (-not $ImportLocalKey -or -not $localPrivateExists) {
            Set-Content -LiteralPath $LocalPrivateKeyPath -Value ($kvPrivate.TrimEnd("`n") + "`n") -Encoding utf8 -NoNewline
        }
        if (-not $ImportLocalKey -or -not $localPublicExists) {
            Set-Content -LiteralPath $localPub -Value ($kvPublic.TrimEnd() + "`n") -Encoding utf8 -NoNewline
        }
        if ($IsWindows) {
            icacls.exe $LocalPrivateKeyPath /inheritance:r /grant:r "$($env:USERNAME):F" | Out-Null
        }
        return @{ PublicKey = $kvPublic.TrimEnd(); PrivateKey = $kvPrivate }
    }

    if ($kvPublic -or $kvPrivate) {
        if ($kvPublic) {
            if (-not $localPrivateExists) {
                throw "Key Vault '$VaultName' contains SSH public secret '$SecretPublic' but is missing private secret '$SecretPrivate'. No usable local private key exists at '$LocalPrivateKeyPath'; refusing to generate a different key. Restore '$SecretPrivate' or provide the matching private key."
            }

            $derivedPublic = Get-DerivedPublicKey -PrivateKeyPath $LocalPrivateKeyPath
            if (-not (Test-PublicKeyMatch -Left $derivedPublic -Right $kvPublic)) {
                throw "Key Vault '$VaultName' contains SSH public secret '$SecretPublic' but is missing private secret '$SecretPrivate', and '$LocalPrivateKeyPath' does not match the stored public key. No credentials were changed."
            }

            Write-Info "Recovered the missing Key Vault SSH private secret from matching local key at $LocalPrivateKeyPath"
            return @{
                PublicKey  = $kvPublic.TrimEnd()
                PrivateKey = (Get-Content -LiteralPath $LocalPrivateKeyPath -Raw)
            }
        }

        $derivedPublic = Get-DerivedPublicKeyFromText -PrivateKey $kvPrivate
        if ($localPrivateExists) {
            $localDerived = Get-DerivedPublicKey -PrivateKeyPath $LocalPrivateKeyPath
            if (-not (Test-PublicKeyMatch -Left $localDerived -Right $derivedPublic)) {
                throw "Key Vault '$VaultName' contains SSH private secret '$SecretPrivate' but is missing public secret '$SecretPublic', and '$LocalPrivateKeyPath' does not match the stored private key. No credentials were changed."
            }
        }
        if ($localPublicExists) {
            $localPublic = Get-Content -LiteralPath $localPub -Raw
            if (-not (Test-PublicKeyMatch -Left $localPublic -Right $derivedPublic)) {
                throw "Key Vault '$VaultName' contains SSH private secret '$SecretPrivate' but is missing public secret '$SecretPublic', and '$localPub' does not match the stored private key. No credentials were changed."
            }
        }

        $dir = Split-Path -LiteralPath $LocalPrivateKeyPath
        if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
        # The vault private key is authoritative. Preserve existing explicitly
        # supplied files after validation, and restore only missing halves.
        if (-not $ImportLocalKey -or -not $localPrivateExists) {
            Set-Content -LiteralPath $LocalPrivateKeyPath -Value ($kvPrivate.TrimEnd("`n") + "`n") -Encoding utf8 -NoNewline
        }
        if (-not $ImportLocalKey -or -not $localPublicExists) {
            Set-Content -LiteralPath $localPub -Value ($derivedPublic + "`n") -Encoding utf8 -NoNewline
        }
        if ($IsWindows) {
            icacls.exe $LocalPrivateKeyPath /inheritance:r /grant:r "$($env:USERNAME):F" | Out-Null
        }

        Write-Info "Recovered the missing Key Vault SSH public secret by deriving it from existing private secret '$SecretPrivate'"
        return @{
            PublicKey  = $derivedPublic
            PrivateKey = $kvPrivate
        }
    }

    if ($localPrivateExists -and $ImportLocalKey) {
        $publicKey = if ($localPublicExists) {
            Get-Content -LiteralPath $localPub -Raw
        }
        else {
            Get-DerivedPublicKey -PrivateKeyPath $LocalPrivateKeyPath
        }

        $derivedPublic = Get-DerivedPublicKey -PrivateKeyPath $LocalPrivateKeyPath
        if (-not (Test-PublicKeyMatch -Left $derivedPublic -Right $publicKey)) {
            throw "The explicitly supplied SSH private key '$LocalPrivateKeyPath' does not match public key '$localPub'. No local key files were changed."
        }

        Write-Info "Using explicitly supplied SSH private key at $LocalPrivateKeyPath (the matching public half will be mirrored to KV)"
        return @{
            PublicKey  = $publicKey.TrimEnd()
            PrivateKey = (Get-Content -LiteralPath $LocalPrivateKeyPath -Raw)
        }
    }

    if (($localPrivateExists -or $localPublicExists) -and $ImportLocalKey) {
        throw "The explicitly supplied SSH key path '$LocalPrivateKeyPath' has an incomplete local pair and cannot be imported safely. A private key is required; no local key files were changed."
    }

    if ($localPrivateExists -or $localPublicExists) {
        Write-Warning "The Key Vault has no complete SSH key. Removing the incomplete local key at $LocalPrivateKeyPath so this deployment gets a fresh key pair."
        Remove-Item -LiteralPath $LocalPrivateKeyPath, $localPub -Force -ErrorAction SilentlyContinue
    }

    Write-Step "Generating new ed25519 SSH key pair at $LocalPrivateKeyPath"
    $dir = Split-Path -LiteralPath $LocalPrivateKeyPath
    if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $sshKeygen = Get-Command ssh-keygen -ErrorAction SilentlyContinue
    if (-not $sshKeygen) { throw 'ssh-keygen not found on PATH. Install OpenSSH client first.' }
    & ssh-keygen -t ed25519 -f $LocalPrivateKeyPath -N '' -C 'oxuser@oxld-loadtest' -q
    if ($LASTEXITCODE -ne 0) { throw "ssh-keygen failed (exit $LASTEXITCODE)." }
    if ($IsWindows) {
        icacls.exe $LocalPrivateKeyPath /inheritance:r /grant:r "$($env:USERNAME):F" | Out-Null
    }
    return @{
        PublicKey  = (Get-Content -LiteralPath $localPub -Raw).TrimEnd()
        PrivateKey = (Get-Content -LiteralPath $LocalPrivateKeyPath -Raw)
    }
}

function Resolve-WindowsAdminPassword {
    <#
        Reads the password secret from KV. Generates a fresh one only if the
        secret is missing AND no Windows VMs already exist in the RG (rotation
        would silently desync from existing VMs because Azure does not propagate
        admin password changes to running VMs).
    #>
    param(
        [string]$VaultName,
        [string]$SecretName,
        [string]$ResourceGroupName,
        [string]$NamePrefix
    )
    $existing = Get-KvSecretText -VaultName $VaultName -SecretName $SecretName
    if ($existing) {
        Write-Info "Windows password secret '$SecretName': reusing existing value"
        return $existing
    }

    $vmListOutput = & az vm list -g $ResourceGroupName --query "[?starts_with(name, '${NamePrefix}-win-')].name" -o tsv 2>&1
    $vmListExitCode = $LASTEXITCODE
    if ($vmListExitCode -ne 0) {
        $vmListError = @($vmListOutput | ForEach-Object { $_.ToString() }) -join "`n"
        throw "Failed to query Windows VMs in resource group '$ResourceGroupName' (exit $vmListExitCode): $vmListError"
    }
    $existingWinVms = @($vmListOutput | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($existingWinVms) {
        throw @"
The Windows admin password secret '$SecretName' is missing from Key Vault '$VaultName', but Windows VMs already exist in resource group '$ResourceGroupName':
$existingWinVms

Generating a new password now would lock you out of those VMs because Azure does not propagate admin password changes to existing VMs. Resolve this through one of the supported scripted paths:

  1) Restore the secret from a backup, then re-run deploy.ps1.
  2) Run teardown.ps1 without -Purge, then run deploy.ps1. Key Vault recovery
     preserves any remaining secrets, and deploy.ps1 generates a password after
     the existing VMs have been removed.
"@
    }
    $new = New-RandomPassword
    Write-Info "Windows password secret '$SecretName': generating new value (no existing Windows VMs)"
    $tmp = New-TemporaryFile
    try {
        Set-Content -LiteralPath $tmp.FullName -Value $new -Encoding utf8 -NoNewline
        & az keyvault secret set --vault-name $VaultName --name $SecretName --file $tmp.FullName | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Failed to write password secret '$SecretName'." }
    }
    finally {
        Remove-Item -LiteralPath $tmp.FullName -Force -ErrorAction SilentlyContinue
    }
    return $new
}

function Wait-ForLinuxCloudInit {
    <#
        Block until cloud-init reports success on the given VM. A reported error
        or timeout is surfaced to the caller.
    #>
    param(
        [string]$ResourceGroupName,
        [string]$VmName,
        [int]$TimeoutMinutes = 30
    )
    Write-Info "Waiting for cloud-init to finish on $VmName (up to $TimeoutMinutes min)"
    $deadline = (Get-Date).AddMinutes($TimeoutMinutes)
    while ((Get-Date) -lt $deadline) {
        $result = & az vm run-command invoke -g $ResourceGroupName -n $VmName --command-id RunShellScript --scripts 'cloud-init status --long 2>&1 || true' -o json --only-show-errors 2>$null | ConvertFrom-Json
        if ($result) {
            $output = ($result.value | ForEach-Object { $_.message }) -join "`n"
            if ($output -match '(?m)^\s*status:\s*done\s*$') {
                Write-Info "  cloud-init done on $VmName"
                return
            }
            if ($output -match '(?m)^\s*status:\s*error\s*$') {
                throw @"
cloud-init failed on ${VmName}:
$output

Inspect /var/log/cloud-init.log, /var/log/cloud-init-output.log, and
/var/log/oxld-firstboot.log.
"@
            }
        }
        Start-Sleep -Seconds 20
    }
    throw @"
Timed out waiting for cloud-init on $VmName after $TimeoutMinutes min.
"@
}

function Invoke-PostDeployDeallocation {
    <#
        Deallocate every provisioned VM so idle hosts do not continue billing.
    #>
    param(
        [string]$ResourceGroupName,
        [string[]]$LinuxVmNames,
        [string[]]$WindowsVmNames
    )
    Write-Step 'Post-deploy: deallocating all VMs'
    $allVms = @($LinuxVmNames) + @($WindowsVmNames)
    $failures = [System.Collections.Generic.List[string]]::new()
    foreach ($v in $allVms) {
        Write-Info "Deallocating $v"
        # Retry on transient socket / connection errors. We can't use Invoke-AzJson
        # here because it forces -o json which deallocate's --no-wait response
        # doesn't support cleanly. Retry inline with the same backoff pattern.
        $maxAttempts = 4
        for ($attempt = 1; $attempt -le $maxAttempts; $attempt++) {
            $stderrFile = [System.IO.Path]::GetTempFileName()
            try {
                & az vm deallocate -g $ResourceGroupName -n $v --no-wait --only-show-errors 2>$stderrFile | Out-Null
                $exit = $LASTEXITCODE
                $stderr = if (Test-Path -LiteralPath $stderrFile) {
                    (Get-Content -LiteralPath $stderrFile -Raw)
                }
                else {
                    ''
                }
            }
            finally {
                Remove-Item -LiteralPath $stderrFile -Force -ErrorAction SilentlyContinue
            }
            if ($exit -eq 0) { break }
            $isTransient = $stderr -match '(WinError 10048|Connection aborted|HTTPSConnectionPool|RemoteDisconnected|TimeoutError|ConnectTimeoutError)'
            if (-not $isTransient -or $attempt -eq $maxAttempts) {
                Write-Warning "Failed to issue deallocate for ${v}: $stderr"
                $failures.Add("$v (exit $exit)")
                break
            }
            $sleep = [Math]::Min(30, [int][Math]::Pow(2, $attempt) * 3)
            Write-Warning "Transient error deallocating $v (attempt $attempt/$maxAttempts); retrying in $sleep s."
            Start-Sleep -Seconds $sleep
        }
    }
    if ($failures.Count -eq 0) {
        Write-Info 'Deallocate requested for all VMs (issued with --no-wait; completes in a few minutes).'
    }
    $failures.ToArray()
}

function Wait-ForLinuxFirstBoot {
    <#
        Check every Linux VM and report all first-boot failures together. Linux
        cloud-init runs asynchronously after deployment; Windows runCommand
        completion is already enforced by the Bicep deployment.
    #>
    param(
        [string]$ResourceGroupName,
        [string[]]$LinuxVmNames
    )

    Write-Step 'Post-deploy: waiting for Linux first-boot to finish'
    $linuxFailures = @()
    foreach ($v in $LinuxVmNames) {
        try {
            Wait-ForLinuxCloudInit -ResourceGroupName $ResourceGroupName -VmName $v
        }
        catch {
            $failure = $_.Exception.Message
            Write-Warning $failure
            $linuxFailures += $failure
        }
    }
    if ($linuxFailures.Count -gt 0) {
        throw ($linuxFailures -join "`n`n")
    }
}

# ---------------- Main ----------------

Write-Step "HTTP load test environment deployment"
Write-Info  "Resource group: $ResourceGroupName"
Write-Info  "Location:       $Location"
Write-Info  "Name prefix:    $NamePrefix"

Ensure-AzLoggedIn
Ensure-Subscription -SubscriptionId $SubscriptionId
Ensure-BicepCli

if (-not $SkipPrerequisites) {
    Ensure-FeaturesRegistered -Features $RequiredFeatures
    Ensure-ProvidersRegistered -Providers $RequiredProviders
    Wait-ForFeatures -Features $featuresToRegister
}
else {
    Write-Info 'Skipping prerequisite checks (-SkipPrerequisites).'
}

if (-not $SkipQuotaCheck) {
    Confirm-VmSkuAvailable `
        -Location $Location `
        -VmSku $VmSku `
        -ResourceGroupName $ResourceGroupName `
        -ManagedVmNames $ManagedVmNames
}
else {
    Write-Info 'Skipping VM SKU/quota preflight (-SkipQuotaCheck).'
}

$operatorsGroupObjectId = Resolve-OperatorsGroup -GroupName $OperatorsGroupName
Ensure-ResourceGroup -Name $ResourceGroupName -Location $Location

$keyVaultName = New-DeterministicKvName -Prefix $NamePrefix -SubscriptionId $SubscriptionId -ResourceGroup $ResourceGroupName
Write-Info "Key Vault name: $keyVaultName"

# Recover a previously-soft-deleted KV (if any) so phase 1 doesn't conflict on
# the deterministic name. Recovery preserves all secrets, so a teardown+rebuild
# cycle naturally re-uses the same credentials.
Restore-SoftDeletedKeyVaultIfPresent -VaultName $keyVaultName -Location $Location -ResourceGroupName $ResourceGroupName

# Phase 1: KV + role assignment only.
Invoke-BicepDeployment `
    -Name "kv-bootstrap-$(Get-Date -Format yyyyMMddHHmmss)" `
    -ResourceGroup $ResourceGroupName `
    -TemplateFile $BicepKvBootstrap `
    -Parameters @{
        keyVaultName            = $keyVaultName
        location                = $Location
        operatorsGroupObjectId  = $operatorsGroupObjectId
        tags                    = @{
            Environment = 'NonProd'
            Purpose     = 'LoadTesting'
            ManagedBy   = 'load_testing/cloud-manual/deploy.ps1'
        }
    } | Out-Null

Wait-ForRoleAssignmentPropagation -VaultName $keyVaultName

# SSH key: KV is the source of truth once secrets are written there. Local file
# is a mirror for ssh.exe convenience.
$sshKey = Resolve-SshKeyPair `
    -VaultName $keyVaultName `
    -LocalPrivateKeyPath $SshPrivateKeyFile `
    -SecretPublic $SecretSshPublic `
    -SecretPrivate $SecretSshPrivate `
    -ImportLocalKey $sshPrivateKeyFileWasProvided

# Windows admin password: read from KV; only generate (and fail-loud if VMs already exist).
$winPwd = Resolve-WindowsAdminPassword `
    -VaultName $keyVaultName `
    -SecretName $SecretWindowsPassword `
    -ResourceGroupName $ResourceGroupName `
    -NamePrefix $NamePrefix

# Mirror SSH key material into KV so other operators can restore on a fresh workstation.
Ensure-Secret -VaultName $keyVaultName -SecretName $SecretSshPublic  -NewValueIfMissing $sshKey.PublicKey  | Out-Null
Ensure-Secret -VaultName $keyVaultName -SecretName $SecretSshPrivate -NewValueIfMissing $sshKey.PrivateKey | Out-Null

# Read the raw Windows installer script and the Linux cloud-init payload. The
# installer is shipped as a runCommand `source.script` (no command-line size
# limit); the SSH key flows separately as a runCommand parameter (see vm.bicep).
$winScript    = Get-Content $WindowsInstaller -Raw
$cloudInit    = Get-Content $CloudInitPath -Raw
$cloudInitB64 = ConvertTo-Base64Utf8 -Text $cloudInit

# Phase 2: everything else.
$deploymentName = "loadtest-env-$(Get-Date -Format yyyyMMddHHmmss)"
$result = Invoke-BicepDeployment `
    -Name $deploymentName `
    -ResourceGroup $ResourceGroupName `
    -TemplateFile $BicepMain `
    -Parameters @{
        namePrefix              = $NamePrefix
        location                = $Location
        vmSize                  = $VmSku
        linuxVmCount            = $LinuxVmCount
        windowsVmCount          = $WindowsVmCount
        sshPublicKey            = $sshKey.PublicKey
        windowsAdminPassword    = $winPwd
        windowsFirstBootScript  = $winScript
        linuxCloudInitBase64    = $cloudInitB64
        keyVaultName            = $keyVaultName
    }

Write-Step 'Deployment complete'
$outputs = $result.properties.outputs
$linuxVms = @($outputs.linuxVmNames.value)
$windowsVms = @($outputs.windowsVmNames.value)
Write-Info "Bastion:        $($outputs.bastionName.value)"
Write-Info "Linux VMs:      $($linuxVms -join ', ')"
Write-Info "Windows VMs:    $($windowsVms -join ', ')"
Write-Info "Key Vault:      $keyVaultName"
Write-Info "SSH key file:   $SshPrivateKeyFile"

$linuxFirstBootFailure = $null
try {
    Wait-ForLinuxFirstBoot `
        -ResourceGroupName $ResourceGroupName `
        -LinuxVmNames $linuxVms
}
catch {
    $linuxFirstBootFailure = $_.Exception.Message
}

$deallocationFailures = @()
if ($NoDeallocate) {
    Write-Info 'Skipping post-deploy deallocation (-NoDeallocate). REMEMBER to manually deallocate to avoid HBv4 charges.'
}
else {
    $deallocationFailures = @(Invoke-PostDeployDeallocation `
        -ResourceGroupName $ResourceGroupName `
        -LinuxVmNames $linuxVms `
        -WindowsVmNames $windowsVms)
}

if ($linuxFirstBootFailure -or $deallocationFailures.Count -gt 0) {
    $vmDisposition = if ($NoDeallocate) {
        'The VMs remain running for diagnosis because -NoDeallocate was specified.'
    }
    else {
        if ($deallocationFailures.Count -eq 0) {
            'Deallocation was requested for every VM to stop billing.'
        }
        else {
            'One or more VM deallocation requests were not accepted; the affected VMs may continue to incur compute charges.'
        }
    }
    $connectScript = Join-Path $PSScriptRoot 'Connect-Vm.ps1'
    $connectCommand = (
        "pwsh -File $(ConvertTo-PowerShellSingleQuotedString $connectScript) " +
        "-SubscriptionId $(ConvertTo-PowerShellSingleQuotedString $SubscriptionId) " +
        "-ResourceGroupName $(ConvertTo-PowerShellSingleQuotedString $ResourceGroupName) " +
        "-NamePrefix $(ConvertTo-PowerShellSingleQuotedString $NamePrefix) -VmName <name>"
    )
    $failureParts = [System.Collections.Generic.List[string]]::new()
    if ($linuxFirstBootFailure) {
        $failureParts.Add("Linux first-boot failed on one or more VMs.`n`n$linuxFirstBootFailure")
    }
    if ($deallocationFailures.Count -gt 0) {
        $failureParts.Add("Deallocation request failed for: $($deallocationFailures -join ', ').")
    }
    throw @"
$($failureParts -join "`n`n")

$vmDisposition To inspect an affected host, use:
  $connectCommand

"@
}

$connectScript = Join-Path $PSScriptRoot 'Connect-Vm.ps1'
$stopScript = Join-Path $PSScriptRoot 'Stop-Vm.ps1'
Write-Host ''
Write-Host 'Next steps:' -ForegroundColor Green
Write-Host '  - Start a VM and open a Bastion session:'
Write-Host (
    "      pwsh -File $(ConvertTo-PowerShellSingleQuotedString $connectScript) " +
    "-SubscriptionId $(ConvertTo-PowerShellSingleQuotedString $SubscriptionId) " +
    "-ResourceGroupName $(ConvertTo-PowerShellSingleQuotedString $ResourceGroupName) " +
    "-NamePrefix $(ConvertTo-PowerShellSingleQuotedString $NamePrefix) -VmName lin-1"
)
Write-Host '  - Stop a VM after use to save cost:'
Write-Host (
    "      pwsh -File $(ConvertTo-PowerShellSingleQuotedString $stopScript) " +
    "-SubscriptionId $(ConvertTo-PowerShellSingleQuotedString $SubscriptionId) " +
    "-ResourceGroupName $(ConvertTo-PowerShellSingleQuotedString $ResourceGroupName) " +
    "-NamePrefix $(ConvertTo-PowerShellSingleQuotedString $NamePrefix) -VmName lin-1"
)
