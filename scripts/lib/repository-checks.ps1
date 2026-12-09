# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.0

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Converts Anvil's affected-package Cargo selection into package names.
# The parser fails on unknown forms so a changed Anvil output cannot silently
# remove repository checks.
function ConvertFrom-RepositoryCheckImpact {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string]$Selection
    )

    $tokens = @($Selection -split '\s+' | Where-Object { $_ })
    if ($tokens.Count -eq 1 -and $tokens[0] -eq '--workspace') {
        return [pscustomobject]@{
            SelectAll = $true
            Packages = [string[]]@()
        }
    }
    if ($tokens.Count -eq 1 -and $tokens[0] -eq '--skip') {
        return [pscustomobject]@{
            SelectAll = $false
            Packages = [string[]]@()
        }
    }
    if ($tokens.Count -eq 0) {
        throw 'Anvil returned an empty affected-package selection.'
    }

    $packages = [System.Collections.Generic.List[string]]::new()
    for ($index = 0; $index -lt $tokens.Count; $index += 2) {
        if ($tokens[$index] -ne '--package' -or $index + 1 -ge $tokens.Count) {
            throw "Anvil returned an unsupported affected-package selection: $Selection"
        }

        $specification = $tokens[$index + 1]
        $separator = $specification.LastIndexOf('@')
        if ($separator -le 0 -or $separator -eq $specification.Length - 1) {
            throw "Anvil returned an invalid package specification: $specification"
        }
        $packages.Add($specification.Substring(0, $separator))
    }

    [pscustomobject]@{
        SelectAll = $false
        Packages = [string[]]$packages
    }
}

# Matches a repository check's package contract against Anvil's affected set.
function Test-RepositoryCheckPackage {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)]
        [psobject]$Impact,

        [Parameter(Mandatory)]
        [string[]]$Package
    )

    if ($Impact.SelectAll) {
        return $true
    }

    $impactedPackages = [System.Collections.Generic.HashSet[string]]::new(
        [System.StringComparer]::Ordinal
    )
    foreach ($impactedPackage in $Impact.Packages) {
        [void]$impactedPackages.Add($impactedPackage)
    }
    foreach ($candidate in $Package) {
        if ($impactedPackages.Contains($candidate)) {
            return $true
        }
    }

    $false
}

# Selects only the repository tests whose package or changed-input contract
# matches this event and OS family's Anvil impact graph.
function Get-RepositoryCheckSelection {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)]
        [ValidateSet('linux', 'windows', 'macos')]
        [string]$OsFamily,

        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string]$AffectedSelection,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [string[]]$ChangedPath
    )

    $impact = ConvertFrom-RepositoryCheckImpact -Selection $AffectedSelection
    $releaseInput = @(
        $ChangedPath | Where-Object {
            $_ -eq 'justfile' -or
            $_ -like 'justfiles/*' -or
            $_ -eq '.cargo/config.toml' -or
            $_ -like '.github/actions/anvil-setup/*' -or
            $_ -eq '.github/workflows/repository-checks.yml' -or
            $_ -eq 'Cargo.toml' -or
            $_ -eq 'Cargo.lock' -or
            $_ -eq 'rust-toolchain.toml' -or
            $_ -like 'crates/*/Cargo.toml' -or
            $_ -like 'scripts/*'
        }
    )

    $featureRegressionPackages = @()
    if ($OsFamily -eq 'linux') {
        $featureRegressionPackages = @(
            @('compressors', 'fetch') |
                Where-Object { Test-RepositoryCheckPackage -Impact $impact -Package $_ }
        )
    }

    [pscustomobject]@{
        ReleaseScripts = $releaseInput.Count -gt 0
        SimdNoStd = $OsFamily -eq 'linux' -and
            (Test-RepositoryCheckPackage -Impact $impact -Package 'http_headers_simd')
        InternityNoStdSerde = $OsFamily -eq 'linux' -and
            (Test-RepositoryCheckPackage -Impact $impact -Package 'internity')
        Internity32BitHandles = $OsFamily -eq 'windows' -and
            (Test-RepositoryCheckPackage -Impact $impact -Package 'internity')
        FeatureRegressionPackages = [string[]]$featureRegressionPackages
        RallocatorMacos = $OsFamily -eq 'macos' -and
            (Test-RepositoryCheckPackage -Impact $impact -Package @(
                'rallocator',
                'seismograph',
                'seismograph_rallocator',
                'seismograph_cli'
            ))
        MetabenchNativeContracts = $OsFamily -eq 'linux' -and
            (Test-RepositoryCheckPackage -Impact $impact -Package 'metabench')
    }
}

# Publishes the selector's decisions in the key-value format for job outputs.
function Write-RepositoryCheckSelection {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)]
        [psobject]$Selection,

        [Parameter(Mandatory)]
        [string]$OutputPath
    )

    $featureRegressionPackages = ConvertTo-Json `
        -InputObject ([string[]]@($Selection.FeatureRegressionPackages)) `
        -Compress
    $featureRegressions = $Selection.FeatureRegressionPackages.Count -gt 0
    @(
        "release_script_tests=$($Selection.ReleaseScripts.ToString().ToLowerInvariant())"
        "simd_no_std_arm=$($Selection.SimdNoStd.ToString().ToLowerInvariant())"
        "simd_no_std_x86=$($Selection.SimdNoStd.ToString().ToLowerInvariant())"
        "internity_no_std_serde=$($Selection.InternityNoStdSerde.ToString().ToLowerInvariant())"
        "internity_32_bit_handles=$($Selection.Internity32BitHandles.ToString().ToLowerInvariant())"
        "feature_regressions_matrix=$featureRegressionPackages"
        "feature_regressions=$($featureRegressions.ToString().ToLowerInvariant())"
        "rallocator_macos=$($Selection.RallocatorMacos.ToString().ToLowerInvariant())"
        "metabench_native_contracts=$($Selection.MetabenchNativeContracts.ToString().ToLowerInvariant())"
    ) | Add-Content -LiteralPath $OutputPath -Encoding UTF8
}

# Requires impact selection to complete before any test-job conclusion is
# trusted.
function Assert-RepositoryCheckSelector {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)]
        [string]$Name,

        [Parameter(Mandatory)]
        [string]$Result
    )

    if ($Result -ne 'success') {
        throw "$Name concluded $Result."
    }
}

# Enforces the result contract for one selected or intentionally skipped test
# job.
function Assert-RepositoryCheckJob {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)]
        [string]$Name,

        [Parameter(Mandatory)]
        [bool]$Selected,

        [Parameter(Mandatory)]
        [string]$Result
    )

    $expectedResult = if ($Selected) { 'success' } else { 'skipped' }
    if ($Result -ne $expectedResult) {
        throw "$Name was selected=$($Selected.ToString().ToLowerInvariant()) but concluded $Result."
    }
}
