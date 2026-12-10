# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# Prerequisites:
# - Linux Rust builds on Windows use one selected WSL distribution.
# - .NET builds run on the host that invokes this script.

#Requires -Version 7.6

[CmdletBinding()]
param(
    [Alias('Platforms')]
    [ValidateSet('win-x64', 'win-arm64', 'linux-x64', 'linux-arm64')]
    [string[]]$Platform,

    [string]$WslDistribution,

    [Alias('Component')]
    [string[]]$Components,

    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$repositoryRoot = Split-Path -Parent $PSScriptRoot
$binRoot = Join-Path $PSScriptRoot 'bin'
$dotnetProjectRoot = Join-Path $repositoryRoot 'dotnet'
$supportedPlatforms = @('win-x64', 'win-arm64', 'linux-x64', 'linux-arm64')
$supportedComponents = @(
    'http_load_client',
    'http_load_server',
    'http_load_client_dotnet',
    'http_load_server_dotnet'
)

# Maps a supported build RID to the architecture directory used by the launchers.
function Get-BuildArchitecture {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$BuildPlatform)

    ($BuildPlatform -split '-')[-1]
}

# Selects the host RID when the caller did not request one explicitly.
function Get-CurrentBuildPlatform {
    [CmdletBinding()]
    param()

    if ($IsWindows) {
        switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture) {
            X64 { return 'win-x64' }
            Arm64 { return 'win-arm64' }
            default { throw "Unsupported Windows architecture: $_" }
        }
    }

    if ($IsLinux) {
        switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture) {
            X64 { return 'linux-x64' }
            Arm64 { return 'linux-arm64' }
            default { throw "Unsupported Linux architecture: $_" }
        }
    }

    throw "Unsupported host platform: $([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture) on $([System.Runtime.InteropServices.RuntimeInformation]::OSDescription)"
}

# Resolves the requested RID list, defaulting to the current host.
function Resolve-BuildPlatforms {
    [CmdletBinding()]
    param()

    if ($Platform) {
        # ValidateSet is case-insensitive but preserves the caller's spelling. Normalize RIDs so
        # platform dispatch remains deterministic for values such as "WIN-X64".
        return @(
            $Platform |
                ForEach-Object { $_.ToLowerInvariant() } |
                Select-Object -Unique
        )
    }

    @(Get-CurrentBuildPlatform)
}

# Resolves the Linux RID represented by the current host or selected WSL distribution.
function Get-LinuxNativePlatform {
    [CmdletBinding()]
    param([string]$WslPath)

    $architecture = if ($IsWindows) {
        if (-not $WslPath) {
            throw 'A WSL path is required to determine a WSL distribution architecture.'
        }
        & $WslPath --distribution $wslDistribution --exec /usr/bin/uname -m
    }
    else {
        [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    }

    switch ($architecture.Trim()) {
        { $_ -in @('x86_64', 'X64') } { return 'linux-x64' }
        { $_ -in @('aarch64', 'Arm64') } { return 'linux-arm64' }
        default { throw "Unsupported Linux build architecture '$architecture'." }
    }
}

# Rejects cross-architecture Linux builds so native libraries come from the target environment.
function Assert-LinuxNativePlatform {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$BuildPlatform,
        [string]$WslPath
    )

    $nativePlatform = Get-LinuxNativePlatform -WslPath $WslPath
    if ($nativePlatform -eq $BuildPlatform) {
        return
    }

    # Native Linux dependencies such as OpenSSL must match the produced binary. Cross-compiling
    # here would require a complete architecture-specific sysroot and linker configuration,
    # so Linux builds intentionally run only in a WSL/Linux environment of the same architecture.
    throw @"
Cannot build '$BuildPlatform' in a '$nativePlatform' Linux build environment.
Linux Rust builds are native-architecture only because dependencies such as OpenSSL must match the target.
Select -Platform $nativePlatform, or choose a WSL/Linux environment whose architecture matches '$BuildPlatform'.
"@
}

# Selects the first installed native command so array-valued aliases cannot leak into invocation.
function Get-RequiredNativeCommand {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Name)

    $commands = @(Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue)
    if ($commands.Count -gt 0) {
        return $commands[0].Source
    }

    switch ($Name) {
        cargo {
            $rustChannel = Get-ConfiguredRustToolchain
            throw @"
Cargo was not found on PATH.
Install rustup and the repository toolchain with:
  rustup toolchain install $rustChannel
"@
        }
        rustc {
            $rustChannel = Get-ConfiguredRustToolchain
            throw @"
Rustc was not found on PATH.
Install rustup and the repository toolchain with:
  rustup toolchain install $rustChannel
"@
        }
        dotnet {
            throw @"
The .NET SDK was not found on PATH.
Install the current .NET SDK from:
  https://dot.net/download
"@
        }
        'wsl.exe' {
            throw @"
WSL was not found on PATH.
Install WSL and a default Linux distribution with:
  wsl.exe --install
"@
        }
        default {
            throw "Required command '$Name' was not found on PATH."
        }
    }
}

# Resolves Cargo's target root the same way from any script caller directory.
function Get-CargoTargetRoot {
    [CmdletBinding()]
    param()

    if (-not $env:CARGO_TARGET_DIR) {
        return Join-Path $repositoryRoot 'target'
    }

    if ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
        return $env:CARGO_TARGET_DIR
    }

    Join-Path $repositoryRoot $env:CARGO_TARGET_DIR
}

# Resolves a single installed WSL distribution or requires an operator selection.
function Resolve-WslDistribution {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$WslPath,
        [AllowNull()][AllowEmptyString()][string]$RequestedDistribution
    )

    $availableDistributions = @(
        & $WslPath --list --quiet |
            ForEach-Object { ($_ -replace ([string][char]0, '')).Trim() } |
            Where-Object { $_ }
    )
    if ($availableDistributions.Count -eq 0) {
        throw @'
No WSL distributions are installed.
Install WSL and a default distribution with:
  wsl.exe --install
Or list available distributions first:
  wsl.exe --list --online
'@
    }

    if ($RequestedDistribution) {
        $selectedDistribution = $availableDistributions |
            Where-Object { $_ -ieq $RequestedDistribution } |
            Select-Object -First 1
        if (-not $selectedDistribution) {
            throw (
                "WSL distribution '$RequestedDistribution' is not installed. " +
                "Available distributions: $($availableDistributions -join ', ')." +
                "`nInstall '$RequestedDistribution' with:`n" +
                "  wsl.exe --install --distribution '$RequestedDistribution'"
            )
        }
        return $selectedDistribution
    }

    if ($availableDistributions.Count -eq 1) {
        return $availableDistributions[0]
    }

    throw (
        'Multiple WSL distributions are installed. Select one with -WslDistribution. ' +
        "Available distributions: $($availableDistributions -join ', ')."
    )
}

# Reports selected and supported-but-skipped values before any build side effects.
function Write-BuildSelectionSummary {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string[]]$SelectedPlatforms,
        [Parameter(Mandatory)][string[]]$SelectedComponents
    )

    $skippedPlatforms = @($supportedPlatforms | Where-Object { $_ -notin $SelectedPlatforms })
    $skippedComponents = @($supportedComponents | Where-Object { $_ -notin $SelectedComponents })

    $format = {
        param([string[]]$Values)
        if ($Values.Count -eq 0) { 'none' } else { $Values -join ', ' }
    }

    Write-Host "Building platforms: $(& $format $SelectedPlatforms)"
    Write-Host "Skipping platforms: $(& $format $skippedPlatforms)"
    Write-Host "Building components: $(& $format $SelectedComponents)"
    Write-Host "Skipping components: $(& $format $skippedComponents)"
}

# Locates Cargo inside WSL without relying on login-shell PATH initialization.
function Get-WslCargoPath {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$WslPath)

    $wslHome = & $WslPath --distribution $wslDistribution --exec /usr/bin/printenv HOME
    if (-not $wslHome) {
        throw "Failed to determine the home directory in WSL distribution '$wslDistribution'."
    }

    foreach ($candidate in @(
        "$wslHome/.cargo/bin/cargo",
        '/usr/bin/cargo'
    )) {
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            & $WslPath --distribution $wslDistribution --exec /usr/bin/test -x $candidate
            $found = $LASTEXITCODE -eq 0
        }
        finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }

        if ($found) {
            return $candidate
        }
    }

    $rustChannel = Get-ConfiguredRustToolchain
    throw @"
Cargo is not installed in the expected locations in WSL distribution '$wslDistribution'.
Install rustup and its repository toolchain in '$wslDistribution'.
Then run:
  rustup toolchain install $rustChannel
  cargo --version
"@
}

# Reads the repository's Microsoft Rust toolchain channel from rust-toolchain.toml.
function Get-ConfiguredRustToolchain {
    [CmdletBinding()]
    param()

    $toolchainFile = Join-Path $repositoryRoot 'rust-toolchain.toml'
    $match = Select-String -LiteralPath $toolchainFile `
        -Pattern '^\s*channel\s*=\s*"([^"]+)"' -List
    if (-not $match) {
        throw "Failed to read the Rust toolchain channel from $toolchainFile."
    }

    $match.Matches[0].Groups[1].Value
}

# Resolves the Microsoft Rust toolchain active for the Windows build directory.
function Get-HostRustToolchain {
    [CmdletBinding()]
    param()

    $rustup = Get-RequiredNativeCommand -Name 'rustup'
    $output = & $rustup show active-toolchain
    $line = @($output | Where-Object { $_ -match '^\S+' })[-1]
    if (-not $line) {
        $rustChannel = Get-ConfiguredRustToolchain
        throw @"
Failed to determine the active Rust toolchain.
Repair or install the repository toolchain with:
  rustup toolchain install $rustChannel
  rustup show active-toolchain
"@
    }

    ($line -split '\s+', 2)[0]
}

# Ensures the current host toolchain contains a requested Rust target's standard library.
function Assert-HostRustTarget {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$BuildPlatform,
        [Parameter(Mandatory)][string]$RustTarget
    )

    Push-Location -LiteralPath $repositoryRoot
    try {
        $rustc = Get-RequiredNativeCommand -Name 'rustc'
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $targetLibDirectory = & $rustc --print target-libdir --target $RustTarget 2>$null
            $available = $LASTEXITCODE -eq 0 -and
                $targetLibDirectory -and
                (Test-Path -LiteralPath $targetLibDirectory -PathType Container)
        }
        finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }

        if (-not $available) {
            # Keep diagnostics in the same repository toolchain context as the Cargo build.
            $toolchain = Get-HostRustToolchain
            throw @"
Building '$BuildPlatform' requires the '$RustTarget' Rust target.
Install it with:
  rustup target add --toolchain $toolchain $RustTarget
"@
        }
    }
    finally {
        Pop-Location
    }
}

# Builds Rust binaries for a Windows RID and copies their deployable artifacts.
function Invoke-WindowsRustBuild {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$BuildPlatform,
        [Parameter(Mandatory)][string[]]$BinaryNames,
        [Parameter(Mandatory)][string]$OutputDirectory
    )

    if (-not $IsWindows) {
        throw "The '$BuildPlatform' Rust binaries can only be built on Windows."
    }

    $cargo = Get-RequiredNativeCommand -Name 'cargo'
    $cargoTarget = if ($BuildPlatform -eq 'win-arm64') {
        'aarch64-pc-windows-msvc'
    }
    else {
        'x86_64-pc-windows-msvc'
    }
    Assert-HostRustTarget -BuildPlatform $BuildPlatform -RustTarget $cargoTarget
    $targetRoot = Get-CargoTargetRoot
    $artifactDirectory = Join-Path $targetRoot "$cargoTarget\release"

    Push-Location -LiteralPath $repositoryRoot
    try {
        $buildArguments = @('build', '--release', '--target', $cargoTarget)
        foreach ($binaryName in $BinaryNames) {
            $buildArguments += @('-p', $binaryName)
        }
        & $cargo @buildArguments
    }
    finally {
        Pop-Location
    }

    Copy-RustArtifacts -ArtifactDirectory $artifactDirectory -OutputDirectory $OutputDirectory `
        -BinaryNames $BinaryNames -ExecutableExtension '.exe'
}

# Builds Linux Rust binaries natively or through the selected WSL distribution.
function Invoke-LinuxRustBuild {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$BuildPlatform,
        [Parameter(Mandatory)][string[]]$BinaryNames,
        [Parameter(Mandatory)][string]$OutputDirectory
    )

    $buildArguments = @('build', '--release')
    foreach ($binaryName in $BinaryNames) {
        $buildArguments += @('-p', $binaryName)
    }

    if ($IsWindows) {
        $wsl = Get-RequiredNativeCommand -Name 'wsl.exe'
        Assert-LinuxNativePlatform -BuildPlatform $BuildPlatform -WslPath $wsl
        $cargo = Get-WslCargoPath -WslPath $wsl
        $wslSystemPath = & $wsl --distribution $wslDistribution --exec /usr/bin/printenv PATH
        $cargoDirectory = $cargo.Substring(0, $cargo.LastIndexOf('/'))

        # Use the repository-local target directory so the artifact path remains shared with
        # Windows and cannot inherit an incompatible CARGO_TARGET_DIR through WSL interop.
        # The direct WSL process has no login-shell PATH, so make the Cargo multiplexer and its
        # rustc companion explicit.
        & $wsl --distribution $wslDistribution --cd $repositoryRoot --exec /usr/bin/env `
            "PATH=$cargoDirectory`:$wslSystemPath" $cargo `
            @buildArguments --target-dir target
        $targetRoot = Join-Path $repositoryRoot 'target'
    }
    elseif ($IsLinux) {
        Assert-LinuxNativePlatform -BuildPlatform $BuildPlatform
        $cargo = Get-RequiredNativeCommand -Name 'cargo'
        Push-Location -LiteralPath $repositoryRoot
        try {
            & $cargo @buildArguments
        }
        finally {
            Pop-Location
        }
        $targetRoot = Get-CargoTargetRoot
    }
    else {
        throw "The '$BuildPlatform' Rust binaries require Windows or Linux."
    }

    $artifactDirectory = Join-Path $targetRoot 'release'
    Copy-RustArtifacts -ArtifactDirectory $artifactDirectory `
        -OutputDirectory $OutputDirectory -BinaryNames $BinaryNames `
        -ExecutableExtension ''
}

# Copies only the requested Rust executables and symbols into one architecture directory.
function Copy-RustArtifacts {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$ArtifactDirectory,
        [Parameter(Mandatory)][string]$OutputDirectory,
        [Parameter(Mandatory)][string[]]$BinaryNames,
        [Parameter(Mandatory)][AllowEmptyString()][string]$ExecutableExtension
    )

    foreach ($binaryName in $BinaryNames) {
        $executable = Join-Path $ArtifactDirectory "$binaryName$ExecutableExtension"
        Copy-Item -LiteralPath $executable -Destination $OutputDirectory -Force

        if ($ExecutableExtension -eq '.exe') {
            $symbols = Join-Path $ArtifactDirectory "$binaryName.pdb"
            if (Test-Path -LiteralPath $symbols) {
                Copy-Item -LiteralPath $symbols -Destination $OutputDirectory -Force
            }
        }
    }
}

# Publishes one .NET executable for the requested RID on the host build machine.
function Invoke-DotnetPublish {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$BuildPlatform,
        [Parameter(Mandatory)][string]$BinaryName,
        [Parameter(Mandatory)][string]$OutputDirectory
    )

    $dotnet = Get-RequiredNativeCommand -Name 'dotnet'
    $projectDirectory = $BinaryName -replace '_dotnet$', ''
    $projectPath = Join-Path $dotnetProjectRoot "$projectDirectory\$projectDirectory.csproj"
    Write-Host "Publishing $BinaryName for $BuildPlatform..."
    & $dotnet publish $projectPath -c Release -r $BuildPlatform --no-self-contained `
        -p:PublishSingleFile=true -o $OutputDirectory
}

# Packages the exact deployable directory tree so operators can transfer one coherent artifact.
function New-LoadTestingArchive {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Root)

    $archivePath = Join-Path $Root 'load_testing.zip'
    $paths = @(
        (Join-Path $Root 'bin')
        (Join-Path $Root 'lib')
        (Join-Path $Root 'client.ps1')
        (Join-Path $Root 'server.ps1')
    )

    foreach ($path in $paths) {
        if (-not (Test-Path -LiteralPath $path)) {
            throw "Cannot create load_testing.zip because a deployable path is missing: $path"
        }
    }

    if (Test-Path -LiteralPath $archivePath) {
        Remove-Item -LiteralPath $archivePath -Force
    }

    # The explicit path list prevents source, test, and previous archive files from entering the payload.
    Compress-Archive -Path $paths -DestinationPath $archivePath -CompressionLevel Optimal
    $archivePath
}

# Prints environment-specific setup guidance while preserving the original build failure.
function Write-RustBuildFailureNote {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$BuildPlatform)

    if ($BuildPlatform.StartsWith('win-')) {
        Write-Warning (
            'Note: if Windows Rust builds fail, verify that repository development tools are ' +
            'installed and up to date in the current Windows build environment.'
        )
    }
    elseif ($IsWindows) {
        Write-Warning (
            "Note: if Linux builds fail, verify that repository development tools " +
            "are installed and up to date in the '$wslDistribution' WSL instance."
        )
    }
    else {
        Write-Warning (
            'Note: if Linux builds fail, verify that repository development tools ' +
            'are installed and up to date in the Linux build environment.'
        )
    }
}

$buildPlatforms = @(Resolve-BuildPlatforms)
$selectedComponents = if ($Components) {
    $normalized = @(
        $Components |
            ForEach-Object { $_ -split ',' } |
            Where-Object { -not [string]::IsNullOrWhiteSpace($_) } |
            ForEach-Object { $_.ToLowerInvariant() } |
            Select-Object -Unique
    )
    $invalidComponents = @($normalized | Where-Object { $_ -notin $supportedComponents })
    if ($invalidComponents.Count -gt 0) {
        throw "Unknown component(s): $($invalidComponents -join ', '). Supported components: $($supportedComponents -join ', ')."
    }
    $normalized
}
else {
    $supportedComponents
}
$rustComponents = @('http_load_client', 'http_load_server')
$dotnetComponents = @('http_load_client_dotnet', 'http_load_server_dotnet')
$selectedRustBinaries = @($selectedComponents | Where-Object { $_ -in $rustComponents })
$selectedDotnetBinaries = @($selectedComponents | Where-Object { $_ -in $dotnetComponents })

Write-BuildSelectionSummary -SelectedPlatforms $buildPlatforms `
    -SelectedComponents $selectedComponents

if ($IsWindows -and
    $selectedRustBinaries.Count -gt 0 -and
    @($buildPlatforms | Where-Object { $_.StartsWith('linux-') }).Count -gt 0) {
    $wsl = Get-RequiredNativeCommand -Name 'wsl.exe'
    $WslDistribution = Resolve-WslDistribution -WslPath $wsl `
        -RequestedDistribution $WslDistribution
    Write-Host "WSL distribution: $WslDistribution"
    foreach ($linuxPlatform in $buildPlatforms | Where-Object { $_.StartsWith('linux-') }) {
        Assert-LinuxNativePlatform -BuildPlatform $linuxPlatform -WslPath $wsl
    }
}
elseif ($IsLinux -and $selectedRustBinaries.Count -gt 0) {
    foreach ($linuxPlatform in $buildPlatforms | Where-Object { $_.StartsWith('linux-') }) {
        Assert-LinuxNativePlatform -BuildPlatform $linuxPlatform
    }
}

if ($DryRun) {
    Write-Host 'Build plan:'
    foreach ($buildPlatform in $buildPlatforms) {
        $architecture = Get-BuildArchitecture -BuildPlatform $buildPlatform
        Write-Host ("  {0} -> bin\{1}" -f $buildPlatform, $architecture)
        foreach ($binaryName in $selectedRustBinaries + $selectedDotnetBinaries) {
            Write-Host "    $binaryName"
        }
    }
    return
}

$archivePath = Join-Path $PSScriptRoot 'load_testing.zip'
if (Test-Path -LiteralPath $archivePath) {
    Remove-Item -LiteralPath $archivePath -Force
}

# Each invocation produces one coherent, disposable payload. A full replacement prevents stale
# files from an earlier RID, component set, or SDK version from surviving an apparently successful build.
if (Test-Path -LiteralPath $binRoot) {
    Remove-Item -LiteralPath $binRoot -Recurse -Force
}
New-Item -ItemType Directory -Path $binRoot | Out-Null

if ('http_load_client_dotnet' -in $selectedDotnetBinaries) {
    $dotnet = Get-RequiredNativeCommand -Name 'dotnet'
    $testsProject = Join-Path $dotnetProjectRoot `
        'http_load_client_tests\http_load_client_tests.csproj'
    Write-Host 'Testing http_load_client_dotnet against the shared Rust/.NET CSV and latency contracts...'
    & $dotnet test $testsProject -c Release
}

foreach ($buildPlatform in $buildPlatforms) {
    $architecture = Get-BuildArchitecture -BuildPlatform $buildPlatform
    $outputDirectory = Join-Path $binRoot $architecture
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null

    if ($selectedRustBinaries.Count -gt 0) {
        Write-Host "Building Rust binaries for $buildPlatform..."
        try {
            if ($buildPlatform.StartsWith('win-')) {
                Invoke-WindowsRustBuild -BuildPlatform $buildPlatform `
                    -BinaryNames $selectedRustBinaries -OutputDirectory $outputDirectory
            }
            else {
                Invoke-LinuxRustBuild -BuildPlatform $buildPlatform `
                    -BinaryNames $selectedRustBinaries -OutputDirectory $outputDirectory
            }
        }
        catch {
            Write-RustBuildFailureNote -BuildPlatform $buildPlatform
            throw
        }
    }

    foreach ($binaryName in $selectedDotnetBinaries) {
        Invoke-DotnetPublish -BuildPlatform $buildPlatform -BinaryName $binaryName `
            -OutputDirectory $outputDirectory
    }
}

if ('http_load_server' -in $selectedRustBinaries) {
    Copy-Item -LiteralPath (Join-Path $repositoryRoot 'crates\http_load_server\generate-cert.ps1') `
        -Destination $binRoot -Force
}

New-LoadTestingArchive -Root $PSScriptRoot
