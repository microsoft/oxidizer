# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

Set-StrictMode -Version Latest
$PSNativeCommandUseErrorActionPreference = $true
# Validates launch planning without starting clients, servers, or measurement windows.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = Split-Path -Parent $PSScriptRoot
$assertions = 0

function Assert-Contract {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) { throw $Message }
    $script:assertions++
}

function Assert-Rejected {
    param([scriptblock]$Action, [string]$Message)
    $rejected = $false
    try { & $Action | Out-Null }
    catch { $rejected = $true }
    Assert-Contract $rejected $Message
}

$scripts = @(
    Get-Item -LiteralPath @(
        (Join-Path $root 'build.ps1'),
        (Join-Path $root 'client.ps1'),
        (Join-Path $root 'server.ps1')
    )
    Get-ChildItem -LiteralPath (Join-Path $root 'lib'), $PSScriptRoot -Filter '*.ps1' -Recurse
)
foreach ($file in $scripts) {
    $tokens = $null
    $errors = $null
    $null = [System.Management.Automation.Language.Parser]::ParseFile(
        $file.FullName, [ref]$tokens, [ref]$errors)
    Assert-Contract ($errors.Count -eq 0) "Invalid PowerShell syntax in $($file.Name): $errors"
}

foreach ($module in Get-ChildItem -LiteralPath (Join-Path $root 'lib') -Filter '*.ps1' | Sort-Object Name) {
    . $module.FullName
}

$names = @('fetch-with-tokio', 'arty-with-winhttp', 'reqwest-with-arty', 'reqwest', 'dotnet')
$roster = @(Get-ClientRoster)
Assert-Contract (($roster.Name -join ',') -eq ($names -join ',')) 'The roster must match the canonical executable selectors.'
$windowsOnly = @($roster | Where-Object WindowsOnly)
Assert-Contract (($windowsOnly.Name -join ',') -eq 'arty-with-winhttp') `
    'The Windows-native transport must be excluded on Linux.'
$selected = @(Select-Clients -RequestedNames $names)
$expectedNames = if ($IsWindows) { $names } else {
    @('fetch-with-tokio', 'reqwest-with-arty', 'reqwest', 'dotnet')
}
Assert-Contract (($selected.Name -join ',') -eq ($expectedNames -join ',')) `
    'Platform filtering dropped a portable client or retained a Windows-only transport.'
foreach ($client in $roster) {
    if ($client.Name -eq 'dotnet') {
        Assert-Contract ($null -eq $client.ClientFlag) '.NET must not receive the Rust --client flag.'
    }
    else {
        Assert-Contract ($client.ClientFlag -eq $client.Name) "Noncanonical client flag for $($client.Name)."
    }
}

$overrides = @{
    Clients = $names
    Workers = 1
    Concurrency = 1
    Duration = 1
    Warmup = 0
    Example = @('hello-world')
}
$plan = Resolve-RunPlan -Server 'https://127.0.0.1:8080' -Overrides $overrides
$spec = $plan[0]
$defaultOverrides = $overrides.Clone()
$defaultOverrides.Remove('Clients')
$defaultPlan = Resolve-RunPlan -Server 'https://127.0.0.1:8080' -Overrides $defaultOverrides
Assert-Contract (($defaultPlan[0].Clients -join ',') -eq 'fetch-with-tokio') `
    'An omitted client list must select fetch-with-tokio.'
$commaSeparatedOverrides = $overrides.Clone()
$commaSeparatedOverrides.Clients = @('fetch-with-tokio,reqwest')
$commaSeparatedPlan = Resolve-RunPlan -Server 'https://127.0.0.1:8080' -Overrides $commaSeparatedOverrides
Assert-Contract (($commaSeparatedPlan[0].Clients -join ',') -eq 'fetch-with-tokio,reqwest') `
    'Comma-separated client names were not normalized.'
$combos = Expand-RunCombos -Spec $spec
$executable = (Get-Process -Id $PID).Path
foreach ($client in $roster) {
    $command = New-ClientCommand -Spec $spec -Combo $combos[0] -Client $client `
        -ExecutablePath $executable -ScenarioId 'cli-contract' -AffinityWrapper $null
    $index = [Array]::IndexOf($command.ArgumentList, '--client')
    if ($client.Name -eq 'dotnet') {
        Assert-Contract ($index -eq -1) '.NET command unexpectedly contains --client.'
    }
    else {
        Assert-Contract ($index -ge 0 -and $command.ArgumentList[$index + 1] -eq $client.Name) `
            "The command does not select $($client.Name)."
    }
    Assert-Contract ([Array]::IndexOf($command.ArgumentList, '--io-model') -eq -1) `
        "I/O-model forwarding remains for $($client.Name)."
}

foreach ($old in @('arty', 'volley', 'oxidizer', 'oxidizer-with-tokio', 'oxidizer-with-winhttp', 'reqwest-with-oxidizer')) {
    Assert-Rejected { Select-Clients -RequestedNames @($old) } "Obsolete selector was accepted: $old"
    $invalid = $overrides.Clone()
    $invalid.Clients = @($old)
    Assert-Rejected {
        Resolve-RunPlan -Server 'https://127.0.0.1:8080' -Overrides $invalid
    } "Run validation accepted an obsolete selector: $old"
}
Assert-Rejected { Select-Clients -RequestedNames @() } 'An empty client set was accepted.'
Assert-Rejected { Assert-NoEngineOwnedExtraArgs -ExtraArgs @('--client', 'arty') } `
    'Extra arguments may not override the planned client.'
Assert-Rejected { Assert-NoEngineOwnedExtraArgs -ExtraArgs @('--client=arty') } `
    'Equals-form arguments may not override the planned client.'

$binaryOverrides = Resolve-BinaryOverrides -RustBin $executable -DotnetBin $executable
Assert-Contract ($binaryOverrides.ContainsKey('http_load_client')) 'Rust binary override did not resolve through the Rust roster.'
Assert-Contract ($binaryOverrides.ContainsKey('http_load_client_dotnet')) '.NET binary override did not resolve.'

$platformBin = Get-PlatformBinDir -Root $root
Assert-Contract ($platformBin -eq (Join-Path (Join-Path $root 'bin') (Get-HostArchitectureName))) `
    'The platform-specific binary directory did not resolve from the host architecture.'

$buildScript = Join-Path $root 'build.ps1'
$buildParameters = (Get-Command $buildScript).Parameters
Assert-Contract ($buildParameters.ContainsKey('Components')) 'The component list selector is missing.'
foreach ($binary in @(
    'http_load_client',
    'http_load_server',
    'http_load_client_dotnet',
    'http_load_server_dotnet'
)) {
    Assert-Contract (-not $buildParameters.ContainsKey($binary)) `
        "The obsolete per-component selector '$binary' remains."
}
Assert-Contract (-not $buildParameters.ContainsKey('Arch')) `
    'The obsolete -Arch selector remains alongside -Platform.'
Assert-Contract ($buildParameters.ContainsKey('WslDistribution')) `
    'The WSL distribution selector is missing.'
$caseInsensitivePlan = & $buildScript -Platform WIN-X64 `
    -Components http_load_server -DryRun 6>&1 | Out-String
Assert-Contract ($caseInsensitivePlan.Contains('win-x64 -> bin\x64') -and
    -not $caseInsensitivePlan.Contains('WIN-X64')) `
    'A mixed-case RID was not normalized before platform dispatch.'
$buildPlatform = if ($IsWindows) {
    'win-x64'
}
else {
    "linux-$(Get-HostArchitectureName)"
}
$buildPlan = & $buildScript -Platform $buildPlatform `
    -Components http_load_server -DryRun 6>&1 | Out-String
$buildArchitecture = ($buildPlatform -split '-')[-1]
Assert-Contract ($buildPlan.Contains("$buildPlatform -> bin\$buildArchitecture")) `
    'The build plan did not map to the architecture-specific output directory.'
Assert-Contract ($buildPlan.Contains('    http_load_server') -and
    -not $buildPlan.Contains('    http_load_client')) `
    'The granular build plan did not isolate the selected Rust server.'
Assert-Contract ($buildPlan.Contains("Building platforms: $buildPlatform")) `
    'The build plan does not report the selected platform set.'
Assert-Contract ($buildPlan.Contains('Skipping platforms: ')) `
    'The build plan does not report the unselected platform set.'
Assert-Contract ($buildPlan.Contains('Building components: http_load_server')) `
    'The build plan does not report the selected component set.'
Assert-Contract ($buildPlan.Contains(
    'Skipping components: http_load_client, http_load_client_dotnet, http_load_server_dotnet')) `
    'The build plan does not report the unselected component set.'
$normalizedComponentsPlan = & $buildScript -Platform $buildPlatform `
    -Components HTTP_LOAD_SERVER,http_load_server -DryRun 6>&1 | Out-String
Assert-Contract (
    $normalizedComponentsPlan.Contains('Building components: http_load_server') -and
    -not $normalizedComponentsPlan.Contains(
        'Building components: http_load_server, http_load_server')
) 'Mixed-case or duplicate component names were not normalized.'

$managedLinuxPlan = & $buildScript -Platform linux-arm64 `
    -Components http_load_client_dotnet -DryRun 6>&1 | Out-String
Assert-Contract ($managedLinuxPlan.Contains('linux-arm64 -> bin\arm64')) `
    'The managed Linux ARM64 build plan did not map to the ARM64 output directory.'
$allComponentsPlan = & $buildScript -Platform $buildPlatform -DryRun 6>&1 | Out-String
Assert-Contract ($allComponentsPlan.Contains(
    'Building components: http_load_client, http_load_server, http_load_client_dotnet, http_load_server_dotnet'
)) 'Omitting -Components did not select every supported component.'

$archiveRoot = Join-Path $root ('.contract-' + [guid]::NewGuid().ToString('N'))
try {
    New-Item -ItemType Directory -Path $archiveRoot | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $archiveRoot 'bin\x64') -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $archiveRoot 'lib') | Out-Null
    Set-Content -LiteralPath (Join-Path $archiveRoot 'bin\x64\artifact.exe') -Value artifact
    Set-Content -LiteralPath (Join-Path $archiveRoot 'lib\engine.ps1') -Value engine
    Set-Content -LiteralPath (Join-Path $archiveRoot 'client.ps1') -Value client
    Set-Content -LiteralPath (Join-Path $archiveRoot 'server.ps1') -Value server

    & {
        . $buildScript -Platform win-x64 -DryRun *> $null
        $archivePath = New-LoadTestingArchive -Root $archiveRoot
        $archive = [System.IO.Compression.ZipFile]::OpenRead($archivePath)
        try {
            $entries = @($archive.Entries | Select-Object -ExpandProperty FullName)
            foreach ($expected in @(
                'bin/x64/artifact.exe',
                'lib/engine.ps1',
                'client.ps1',
                'server.ps1'
            )) {
                Assert-Contract ($entries -contains $expected) "Archive omitted '$expected'."
            }
            Assert-Contract (@($entries | Where-Object { $_ -eq 'load_testing.zip' }).Count -eq 0) `
                'The deployment archive included itself.'
        }
        finally {
            $archive.Dispose()
        }

        Set-Content -LiteralPath $archivePath -Value stale -NoNewline
        $null = New-LoadTestingArchive -Root $archiveRoot
        $replacement = [System.IO.Compression.ZipFile]::OpenRead($archivePath)
        try {
            Assert-Contract ($replacement.Entries.Count -gt 0) `
                'The replacement deployment archive contained no entries.'
        }
        finally {
            $replacement.Dispose()
        }
        Assert-Contract ((Get-Item -LiteralPath $archivePath).Length -gt 5) `
            'An existing deployment archive was not replaced.'
    }
}
finally {
    if (Test-Path -LiteralPath $archiveRoot) {
        Remove-Item -LiteralPath $archiveRoot -Recurse -Force
    }
}

$defaultBuildPlan = & $buildScript -Components http_load_server -DryRun 6>&1 | Out-String
$currentPlatform = if ($IsWindows) {
    "win-$(Get-HostArchitectureName)"
}
else {
    "linux-$(Get-HostArchitectureName)"
}
Assert-Contract ($defaultBuildPlan.Contains("$currentPlatform -> bin\")) `
    'The default build plan did not select the current host RID.'

$comparisonNames = @('reqwest', 'reqwest-with-arty', 'fetch-with-tokio')
$comparisonClients = @(Select-Clients -RequestedNames $comparisonNames)
Assert-Contract ($comparisonClients.Count -eq $comparisonNames.Count) 'The portable comparison clients must all be selected.'
$spacedBin = Join-Path $root '.contract-binaries with spaces'
foreach ($extension in @('', '.exe')) {
    $resolved = Get-ClientExecutablePath -Client $comparisonClients[0] -BinDir $spacedBin -ExeExtension $extension
    Assert-Contract ($resolved -eq (Join-Path $spacedBin "http_load_client$extension")) `
        'Executable resolution must preserve empty extensions and paths containing spaces.'
    $resolved = Get-ClientExecutablePath -Client $comparisonClients[0] -BinDir $spacedBin `
        -ExeExtension $extension -BinaryOverrides $binaryOverrides
    Assert-Contract ($resolved -eq $executable) 'A binary override must not depend on the platform extension.'
}
$emptyExtensionDryRun = Write-RunDryRun -Spec $spec -Clients $comparisonClients -BinDir $spacedBin `
    -ExeExtension '' 6>&1 | Out-String
Assert-Contract ($emptyExtensionDryRun.Contains((Join-Path $spacedBin 'http_load_client'))) `
    'Dry-run planning must accept an empty executable extension.'

# Isolate the process boundary so the real-run engine can be exercised without load traffic.
& {
    $commands = [System.Collections.Generic.List[object]]::new()

    # Capture launches while retaining the engine's executable and result-file handling.
    function Invoke-ClientProcess {
        param($Command, $SharedCsvPath, $TimeoutSeconds, $WindowsProcessors, $Name)
        $commands.Add($Command)
        $true
    }

    $scratch = Join-Path $root ('.contract-' + [guid]::NewGuid().ToString('N'))
    try {
        $failures = Invoke-SingleRun -Spec $spec -Clients $comparisonClients -BinDir $spacedBin `
            -ExeExtension '' -ResultsRoot $scratch -BinaryOverrides $binaryOverrides 6>$null
        Assert-Contract ($failures -eq 0) 'The execution engine rejected an empty executable extension.'
        Assert-Contract ($commands.Count -eq $comparisonClients.Count) 'The execution engine must schedule every comparison client.'
        foreach ($command in $commands) {
            # Linux wraps the executable in taskset; Windows launches it directly.
            $target = if ($IsWindows) { $command.FileName } else { $command.ArgumentList[2] }
            Assert-Contract ($target -eq $executable) 'The execution engine did not preserve the binary override.'
        }
    }
    finally {
        if (Test-Path -LiteralPath $scratch) { Remove-Item -LiteralPath $scratch -Recurse -Force }
    }
}

$winhttp = ($roster | Where-Object Name -eq 'arty-with-winhttp').PSObject.Copy()
$winhttp.MinimumWindowsBuild = $null
$options = @{
    Client = $winhttp
    Server = 'https://127.0.0.1:8080'
    Protocol = 'http1'
    Pipeline = 'minimal'
    Compression = 'none'
    ClientSharing = 'shared'
    Example = 'hello-world'
    Rate = $null
    MeasureServer = $false
}
Assert-Contract ($null -eq (Get-ClientSkipReason @options)) 'The renamed WinHTTP client lost a supported configuration.'
$options.Compression = 'gzip'
Assert-Contract ($null -ne (Get-ClientSkipReason @options)) 'WinHTTP must retain its native-compression policy.'
if ($IsWindows) {
    $options.Compression = 'none'
    $winhttp.MinimumWindowsBuild = [Environment]::OSVersion.Version.Build + 1
    Assert-Contract ($null -ne (Get-ClientSkipReason @options)) 'WinHTTP must skip an unsupported Windows build.'
    $winhttp.MinimumWindowsBuild = [Environment]::OSVersion.Version.Build
    Assert-Contract ($null -eq (Get-ClientSkipReason @options)) 'WinHTTP must accept its minimum Windows build.'
}

$launcher = Join-Path $root 'client.ps1'
if ($IsLinux) {
    # Match the reported sweep, including explicit affinity and no executable override.
    $linuxDryRun = & $launcher -Server 'http://10.20.1.5:8080' -Preset concurrency `
        -Clients $comparisonNames -ConcurrencyMin 100 -ConcurrencyMax 1000 -ConcurrencyStep 100 `
        -Processors '0-43' -Name linux -DryRun 6>&1 | Out-String
    foreach ($name in $comparisonNames) {
        Assert-Contract ($linuxDryRun.Contains("--client $name")) "The Linux comparison does not schedule $name."
    }
    Assert-Contract ($linuxDryRun -match 'Concurrency\s+:\s+100\.\.1000 step 100') `
        'The Linux comparison lost its concurrency sweep.'
    Assert-Contract ($linuxDryRun.Contains("taskset --cpu-list $((0..43) -join ',')")) `
        'The Linux comparison lost its explicit processor set.'
    Assert-Contract ($linuxDryRun.Contains((Join-Path $platformBin 'http_load_client'))) `
        'The Linux comparison must resolve the extensionless binary in the platform bin.'
    Assert-Contract (-not $linuxDryRun.Contains('http_load_client.exe')) `
        'The Linux comparison must not use a Windows executable suffix.'
}
foreach ($compression in @('none', 'gzip')) {
    $dryRun = & $launcher -Server 'https://127.0.0.1:8080' -Clients $names -Workers 1 `
        -Concurrency 1 -Duration 1 -Warmup 0 -Compression $compression -DryRun `
        -RustBin $executable -DotnetBin $executable 6>&1 | Out-String
    foreach ($client in Select-Clients -RequestedNames $names) {
        $reason = Get-ClientSkipReason -Client $client -Server $spec.Server -Protocol $spec.Protocol `
            -Pipeline $spec.Pipeline -Compression $compression -ClientSharing $spec.ClientSharing `
            -Example $combos[0].Example -Rate $spec.Rate -MeasureServer $spec.MeasureServer
        if ($reason) {
            Assert-Contract ($dryRun.Contains("$($client.Name): SKIP (")) `
                "Dry-run output does not explain why $($client.Name) was skipped."
            if ($client.ClientFlag) {
                Assert-Contract (-not $dryRun.Contains("--client $($client.ClientFlag)")) `
                    "Dry-run output still schedules the skipped client $($client.Name)."
            }
        }
        elseif ($client.ClientFlag) {
            Assert-Contract ($dryRun.Contains("--client $($client.ClientFlag)")) `
                "Dry-run output does not select $($client.Name)."
        }
    }
}

$server = Join-Path $root 'server.ps1'
$parameters = (Get-Command $server).Parameters
$layers = ($parameters['servingLayer'].Attributes |
    Where-Object { $_ -is [System.Management.Automation.ValidateSetAttribute] }).ValidValues
Assert-Contract ('axum' -in $layers -and 'arty' -notin $layers -and 'oxidizer' -notin $layers) 'Server-layer parameter validation does not match the Rust executable.'
# These fail before the launcher can enumerate interfaces or start a server.
Assert-Rejected { & $server -ServingLayer oxidizer } 'The server launcher accepted the removed runtime.'
Assert-Rejected { & $server -ServingLayer arty } 'The server launcher accepted a removed Rust configuration.'
Assert-Rejected { & $server -ServingLayer axum -Router routerama } 'The removed router configuration was accepted.'

Write-Host "CLI contract verification passed: $assertions assertions; no load processes started."
