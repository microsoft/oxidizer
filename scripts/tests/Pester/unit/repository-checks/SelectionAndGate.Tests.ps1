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
            -AffectedSelection '--skip' `
            -ChangedPath @('docs/example.md')

        $selection.ReleaseScripts | Should -BeFalse
        $selection.SimdNoStd | Should -BeFalse
        $selection.InternityNoStdSerde | Should -BeFalse
        $selection.FeatureRegressionPackages | Should -BeNullOrEmpty
        $selection.MetabenchNativeContracts | Should -BeFalse
    }

    It 'selects the release-script runners for release test inputs' {
        $scriptSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--skip' `
            -ChangedPath @('scripts/release-packages.ps1')
        $workflowSelection = Get-RepositoryCheckSelection `
            -OsFamily windows `
            -AffectedSelection '--skip' `
            -ChangedPath @('.github/workflows/repository-checks.yml')
        $docsSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--skip' `
            -ChangedPath @('docs/releasing.md')
        $manifestSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--skip' `
            -ChangedPath @('crates/internity/Cargo.toml')
        $toolchainSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--skip' `
            -ChangedPath @('rust-toolchain.toml')
        $justfilesSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--skip' `
            -ChangedPath @('justfiles/anvil/mod.just')
        $cargoConfigSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--skip' `
            -ChangedPath @('.cargo/config.toml')
        $setupActionSelection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--skip' `
            -ChangedPath @('.github/actions/anvil-setup/action.yml')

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
            -AffectedSelection '--package fetch@0.22.0 --package bytesbuf@0.1.0' `
            -ChangedPath @()

        $selection.FeatureRegressionPackages | Should -Be @('fetch')
    }

    It 'widening from a workspace trip wire selects all OS-family checks' {
        $linux = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--workspace' `
            -ChangedPath @()
        $windows = Get-RepositoryCheckSelection `
            -OsFamily windows `
            -AffectedSelection '--workspace' `
            -ChangedPath @()
        $macos = Get-RepositoryCheckSelection `
            -OsFamily macos `
            -AffectedSelection '--workspace' `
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
            -AffectedSelection '--package internity@0.3.2' `
            -ChangedPath @()
        $windows = Get-RepositoryCheckSelection `
            -OsFamily windows `
            -AffectedSelection '--skip' `
            -ChangedPath @()
        $macos = Get-RepositoryCheckSelection `
            -OsFamily macos `
            -AffectedSelection '--package rallocator@0.5.0' `
            -ChangedPath @()

        $linux.InternityNoStdSerde | Should -BeTrue
        $windows.Internity32BitHandles | Should -BeFalse
        $macos.RallocatorMacos | Should -BeTrue
    }

    It 'rejects an unsupported Anvil selection instead of skipping checks' {
        {
            Get-RepositoryCheckSelection `
                -OsFamily linux `
                -AffectedSelection '--exclude metabench' `
                -ChangedPath @()
        } | Should -Throw
    }

    It 'writes one package as a JSON array for the dynamic matrix' {
        $selection = Get-RepositoryCheckSelection `
            -OsFamily linux `
            -AffectedSelection '--package fetch@0.22.0' `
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
