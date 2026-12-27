# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

set windows-shell := ["pwsh.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
set shell := ["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
set script-interpreter := ["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive"]
set unstable

_default:
    @just --list

# >>> anvil-managed: anvil-imports
import '.anvil/anvil.just'
# <<< anvil-managed: anvil-imports

# Repository-specific utilities outside Cargo Anvil.

# Test feature combinations excluded by all-features and no-default-features runs.
[arg("package", long, pattern='(?:compressors|coseva|fetch|http_headers|http_headers_simd)')]
[script("pwsh", "-NoProfile")]
test-feature-regressions package: anvil-tool-rustc-validate-prereqs
    #Requires -Version 7.4
    Set-StrictMode -Version Latest
    $ErrorActionPreference = 'Stop'
    $PSNativeCommandUseErrorActionPreference = $true
    $runs = switch ('{{ package }}') {
        'compressors' {
            @(
                @{
                    ExtraArgs = @('--features', 'deflate', '--test', 'public_api_raw_deflate')
                    RequiredTests = @(
                        'raw_deflate_pool_restores_raw_headers_without_the_zlib_feature: test'
                    )
                }
            )
        }
        'coseva' {
            # Keep the facade's dev-dependencies out of both no_std builds.
            $toolchainArgs = @({{anvil_stable_toolchain_arg}})
            if ($toolchainArgs.Count -gt 0) {
                $env:RUSTUP_TOOLCHAIN = $toolchainArgs[0].Substring(1)
            }
            rustup target add thumbv7em-none-eabi | Out-Host
            cargo check --locked -p coseva --lib --no-default-features --target thumbv7em-none-eabi | Out-Host
            if ([System.Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -eq 'X64') {
                $test = 'no_std_x86_features_match_compile_time_target_features'
                $isolated = @('test', '--locked', '-p', 'coseva_unsafe', '--no-default-features', '--lib', $test)
                $listed = cargo @isolated -- --list
                if (-not ($listed -match "::$test`: test$")) {
                    throw "required no_std dispatch test is missing: $test"
                }
                cargo @isolated | Out-Host
            }
            @(
                @{
                    ExtraArgs = @('--features', 'serde,index,derive,parallel', '--test', 'coseva_serde', '--test', 'coseva_index')
                    RequiredTests = @(
                        'deserializing_format_options_rejects_invalid_invariants: test',
                        'persisted_multibyte_separator_tails_are_rejected_without_multibyte_feature: test'
                    )
                }
            )
        }
        'fetch' {
            @(
                @{
                    ExtraArgs = @('--features', 'tokio,native-tls', '--test', 'native_backend_selection', '--test', 'native_tls_options')
                    RequiredTests = @(
                        'native_only_client_has_a_selected_backend: test',
                        'native_only_unpinned_tls_builds_with_explicit_transport_options_and_alpn: test'
                    )
                },
                @{
                    ExtraArgs = @('--features', 'arty,native-tls', '--test', 'fetch_arty_native_tls')
                    RequiredTests = @(
                        'arty_native_tls_automatic_backend_builds: test'
                    )
                }
            )
        }
        'http_headers' {
            @(
                @{
                    ExtraArgs = @('--features', 'serde', '--test', 'serde_core')
                    RequiredTests = @(
                        'core_types_round_trip_through_serde_without_http: test'
                    )
                },
                @{
                    ExtraArgs = @('--features', 'serde,headers-range', '--test', 'foundational_api', '--test', 'serde_core', '--test', 'feature_boundaries_range', '--test', 'field_lines_iteration', '--test', 'range_invariants')
                    RequiredTests = @(
                        'core_types_work_without_any_header_family_features: test',
                        'core_types_round_trip_through_serde_without_http: test',
                        'range_family_round_trips_at_runtime: test'
                    )
                }
            )
        }
        'http_headers_simd' {
            @(
                @{
                    ExtraArgs = @('--features', 'private-test-util', '--test', 'http_headers_simd_test_util', '--test', 'scanner_boundaries', '--test', 'uri_backend_boundaries')
                    RequiredTests = @(
                        'test_util_exports_backend_queries_and_thresholds: test'
                    )
                }
            )
        }
    }
    foreach ($run in $runs) {
        $testArgs = @('--locked', '--package', '{{ package }}', '--no-default-features') + $run.ExtraArgs
        $tests = & cargo {{ anvil_stable_toolchain_arg }} test @testArgs -- --list
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        $tests | Write-Output
        foreach ($required in $run.RequiredTests) {
            if ($tests -notcontains $required) {
                throw "required feature regression test is missing: $required"
            }
        }
        & cargo {{ anvil_stable_toolchain_arg }} test @testArgs
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    exit 0

# Apply license boilerplate headers.
license: anvil-license-headers-validate-prereqs
    cargo heather --fix

# Install the API compatibility tool used by the release planner.
setup-release-tools installer="install": (_install-tool "cargo-semver-checks" "0.51.0" installer)

# Run the Pester suite for the release-related PowerShell scripts.
[arg("scope", long, pattern='(?:unit|integration|scenarios)?')]
[script("pwsh", "-NoProfile")]
test-scripts scope="":
    $ErrorActionPreference = "Stop"
    & ./scripts/tests/Pester/Run-Tests.ps1 -Path "{{ scope }}"

# Verify the package-isolated no_std contract on native AArch64 Linux.
test-http-headers-simd-no-std-arm: (_test-http-headers-simd-no-std "aarch64-unknown-linux-gnu")

# Install the selected Rust target for baseline x86-family no_std tests.
[arg("target", long, pattern='(?:i586|i686|x86_64)-unknown-linux-gnu')]
[script("pwsh", "-NoProfile")]
setup-http-headers-simd-no-std-x86 target: anvil-build-setup
    $ErrorActionPreference = 'Stop'
    $toolchainArgs = @({{anvil_stable_toolchain_arg}})
    if ($toolchainArgs.Count -gt 0) {
        $env:RUSTUP_TOOLCHAIN = $toolchainArgs[0].Substring(1)
    }
    & rustup target add "{{ target }}"
    exit $LASTEXITCODE

# Verify baseline 64-bit or 32-bit x86 no_std dispatch on an x86-64 Linux host.
[arg("target", long, pattern='(?:i586|i686|x86_64)-unknown-linux-gnu')]
test-http-headers-simd-no-std-x86 target: (_test-http-headers-simd-no-std target)

[private]
[arg("target", pattern='(?:aarch64|i586|i686|x86_64)-unknown-linux-gnu')]
[script("pwsh", "-NoProfile")]
_test-http-headers-simd-no-std target: anvil-tool-rustc-validate-prereqs
    $ErrorActionPreference = 'Stop'
    $target = '{{ target }}'
    $hostArchitecture = if ($target -eq 'aarch64-unknown-linux-gnu') { 'Arm64' } else { 'X64' }
    if (-not $IsLinux -or [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne $hostArchitecture) {
        throw "isolated no_std tests for $target require a native $hostArchitecture Linux host"
    }
    if ($target -eq 'aarch64-unknown-linux-gnu') {
        $requiredTests = @(
            'dispatch::tests::no_std_neon_detection_matches_target_features: test',
            'arm::tests::neon_matches_scalar: test'
        )
    } else {
        $cpu = switch ($target) {
            'x86_64-unknown-linux-gnu' { 'x86-64' }
            'i686-unknown-linux-gnu' { 'pentium4' }
            'i586-unknown-linux-gnu' { 'pentium' }
        }
        # Encoded flags take precedence over inherited RUSTFLAGS and configured x86-64-v3.
        $env:CARGO_ENCODED_RUSTFLAGS = @("-Ctarget-cpu=$cpu", '-Ctarget-feature=-ssse3,-sse4.2') -join [char]31
        $requiredTests = @(
            'dispatch::tests::x86_feature_detection_matches_compile_time_or_runtime_support: test',
            'dispatch::tests::no_std_ssse3_detection_is_stable_after_caching: test',
            'dispatch::tests::no_std_sse42_detection_is_stable_after_caching: test'
        )
        if ($target -ne 'x86_64-unknown-linux-gnu') {
            $requiredTests += 'dispatch::tests::no_std_sse2_detection_matches_target_features: test'
        }
    }
    # Selecting the facade alongside this package would re-enable std.
    $testArgs = @('--locked', '--package', 'http_headers_simd', '--no-default-features', '--target', $target, '--tests')
    $tests = & cargo {{anvil_stable_toolchain_arg}} test @testArgs -- --list
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $tests | Write-Output
    # Fail if feature unification or target selection hides either path.
    foreach ($required in $requiredTests) {
        if ($tests -notcontains $required) {
            throw "required no_std test for $target is missing: $required"
        }
    }
    & cargo {{anvil_stable_toolchain_arg}} test @testArgs
    exit $LASTEXITCODE

# Install the Linux-only Callgrind benchmark runner.
[script("pwsh", "-NoProfile")]
setup-callgrind:
    $ErrorActionPreference = "Stop"
    & ./scripts/install-callgrind-tools.ps1

# Publish a GitHub release for a crate tag.
[arg("repository", long)]
[arg("tag", long)]
publish-gh-release $repository $tag: anvil-toolchain-nightly-validate-prereqs
    cargo '+{{ rust_nightly }}' -Zscript scripts/publish-gh-release.rs --repo "$env:repository" "$env:tag"
