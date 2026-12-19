# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.0

BeforeAll {
    . (Join-Path $PSScriptRoot '..\..\_common\TestHelpers.ps1')
    . (Join-Path (Get-OxiRepoRoot) 'scripts\lib\repository-checks.ps1')
}

Describe 'Get-RepositoryCheckSelection' {
    It 'keeps every Linux test unselected for docs-only changes' {
        $selection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '' `
            -ChangedPath @('docs/example.md')

        $selection.ReleaseScripts | Should -BeFalse
        $selection.SimdNoStd | Should -BeFalse
        $selection.InternityNoStdSerde | Should -BeFalse
        $selection.FeatureRegressionPackages | Should -BeNullOrEmpty
        $selection.MetabenchNativeContracts | Should -BeFalse
        $selection.RestOverGrpcPerformance | Should -BeFalse
    }

    It 'selects REST performance only for benchmark inputs on Linux' -ForEach @(
        @{ Path = 'crates/rest_over_grpc/src/transcode/overlay.rs' }
        @{ Path = 'crates/rest_over_grpc_tests/benches/rog_workloads.rs' }
        @{ Path = 'crates/routerama_macros/src/lib.rs' }
        @{ Path = 'crates/metabench/src/lib.rs' }
        @{ Path = 'crates/http_path_template/src/lib.rs' }
        @{ Path = 'scripts/compare-rest-over-grpc.ps1' }
        @{ Path = '.github/workflows/rest-over-grpc-performance.yml' }
        @{ Path = '.cargo/config.toml' }
    ) {
        $linux = Get-RepositoryCheckSelection -OsFamily linux -AffectedSelection '' -ChangedPath @($Path)
        $windows = Get-RepositoryCheckSelection -OsFamily windows -AffectedSelection '' -ChangedPath @($Path)
        $linux.RestOverGrpcPerformance | Should -BeTrue
        $windows.RestOverGrpcPerformance | Should -BeFalse
    }

    It 'skips REST performance for unrelated scripts even with workspace-wide impact' {
        $selection = Get-RepositoryCheckSelection -OsFamily linux -AffectedSelection 'rest_over_grpc_tests@0.0.0' `
            -ChangedPath @('scripts/release-packages.ps1')
        $outputPath = Join-Path $TestDrive 'performance.txt'
        Write-RepositoryCheckSelection -Selection $selection -OutputPath $outputPath
        Get-Content -LiteralPath $outputPath | Should -Contain 'rest_over_grpc_performance=false'
    }

    It 'selects the release-script runners for release test inputs' {
        $scriptSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '' `
            -ChangedPath @('scripts/release-packages.ps1')
        $workflowSelection = Get-RepositoryCheckSelection `
            -OsFamily windows `
            -AffectedSelection '' `
            -ChangedPath @('.github/workflows/repository-checks.yml')
        $docsSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '' `
            -ChangedPath @('docs/releasing.md')
        $manifestSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '' `
            -ChangedPath @('crates/internity/Cargo.toml')
        $toolchainSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '' `
            -ChangedPath @('rust-toolchain.toml')
        $justfilesSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '' `
            -ChangedPath @('.anvil/anvil.just')
        $cargoConfigSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '' `
            -ChangedPath @('.cargo/config.toml')
        $setupActionSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '' `
            -ChangedPath @('.anvil/github/actions/setup/action.yml')

        $scriptSelection.ReleaseScripts | Should -BeTrue
        $workflowSelection.ReleaseScripts | Should -BeTrue
        $docsSelection.ReleaseScripts | Should -BeFalse
        $manifestSelection.ReleaseScripts | Should -BeTrue
        $toolchainSelection.ReleaseScripts | Should -BeTrue
        $justfilesSelection.ReleaseScripts | Should -BeTrue
        $cargoConfigSelection.ReleaseScripts | Should -BeTrue
        $setupActionSelection.ReleaseScripts | Should -BeTrue
    }

    It 'selects feature regression entries as individual affected packages' {
        $selection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection "fetch@0.22.0`nbytesbuf@0.1.0`n" `
            -ChangedPath @()

        $selection.FeatureRegressionPackages | Should -Be @('fetch')
    }

    It 'selects all OS-family checks when every required package is affected' {
        $affected = "http_headers_simd@0.1.3`ninternity@0.3.2`ncompressors@0.1.0`nfetch@0.22.0`nmetabench@0.3.1`nrallocator@0.5.0`n"
        $linux = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection $affected `
            -ChangedPath @()
        $windows = Get-RepositoryCheckSelection `
            -OsFamily windows `
            -AffectedSelection $affected `
            -ChangedPath @()
        $macos = Get-RepositoryCheckSelection `
            -OsFamily macos `
            -AffectedSelection $affected `
            -ChangedPath @()

        $linux.SimdNoStd | Should -BeTrue
        $linux.InternityNoStdSerde | Should -BeTrue
        $linux.FeatureRegressionPackages | Should -Be @('compressors', 'fetch')
        $linux.MetabenchNativeContracts | Should -BeTrue
        $windows.Internity32BitHandles | Should -BeTrue
        $macos.RallocatorMacos | Should -BeTrue
    }

    It 'uses the affected package set for the current OS family only' {
        $linux = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection "internity@0.3.2`r`n" `
            -ChangedPath @()
        $windows = Get-RepositoryCheckSelection `
            -OsFamily windows `
            -AffectedSelection '' `
            -ChangedPath @()
        $macos = Get-RepositoryCheckSelection `
            -OsFamily macos `
            -AffectedSelection 'rallocator@0.5.0' `
            -ChangedPath @()

        $linux.InternityNoStdSerde | Should -BeTrue
        $windows.Internity32BitHandles | Should -BeFalse
        $macos.RallocatorMacos | Should -BeTrue
    }

    It 'rejects an invalid package identity instead of skipping checks' -ForEach @(
        @{ Affected = '--exclude metabench' }
        @{ Affected = 'fetch@' }
        @{ Affected = '@0.22.0' }
    ) {
        {
            Get-RepositoryCheckSelection `
                -OsFamily linux `
                -AffectedSelection $Affected `
                -ChangedPath @()
        } | Should -Throw
    }

    It 'writes one package as a JSON array for the dynamic matrix' {
        $selection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection 'fetch@0.22.0' `
            -ChangedPath @()
        $outputPath = Join-Path $TestDrive 'selection.txt'

        Write-RepositoryCheckSelection -Selection $selection -OutputPath $outputPath

        (Get-Content -LiteralPath $outputPath) |
            Should -Contain 'feature_regressions_matrix=["fetch"]'
        (Get-Content -LiteralPath $outputPath) |
            Should -Contain 'feature_regressions=true'
    }
}

Describe 'Assert-RepositoryCheckSelector' {
    It 'accepts a successful selection' {
        { Assert-RepositoryCheckSelector -Name select-linux -Result success } |
            Should -Not -Throw
    }

    It 'rejects unsuccessful selection' -ForEach @(
        @{ Result = 'failure' }
        @{ Result = 'cancelled' }
        @{ Result = 'skipped' }
    ) {
        { Assert-RepositoryCheckSelector -Name select-linux -Result $Result } |
            Should -Throw
    }
}

Describe 'Assert-RepositoryCheckJob' {
    It 'accepts success for a selected job' {
        { Assert-RepositoryCheckJob -Name selected -Selected $true -Result success } |
            Should -Not -Throw
    }

    It 'accepts only an intentional skip for an unselected job' {
        { Assert-RepositoryCheckJob -Name unselected -Selected $false -Result skipped } |
            Should -Not -Throw
    }

    It 'rejects failure, cancellation, or an unexpected skip for a selected job' -ForEach @(
        @{ Result = 'failure' }
        @{ Result = 'cancelled' }
        @{ Result = 'skipped' }
    ) {
        { Assert-RepositoryCheckJob -Name selected -Selected $true -Result $Result } |
            Should -Throw
    }

    It 'rejects a non-skipped conclusion for an unselected job' -ForEach @(
        @{ Result = 'success' }
        @{ Result = 'failure' }
        @{ Result = 'cancelled' }
    ) {
        { Assert-RepositoryCheckJob -Name unselected -Selected $false -Result $Result } |
            Should -Throw
    }
}
