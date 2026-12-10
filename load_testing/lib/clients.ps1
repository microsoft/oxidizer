# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# ============================================================================
# Client roster and capability matrix.
#
# The roster describes which load-client binaries exist, how they are invoked,
# and what each one can actually do. The engine consults the capability matrix
# before every launch: a client that cannot honour a resolved configuration
# (for example the .NET client asked for the `standard` pipeline) is skipped
# with a clear warning rather than launched to fail.
#
# This matrix mirrors the option surface of the load-client executables. It must
# stay in lockstep with those binaries: whenever an exe gains, drops or narrows
# an option, update both this file and load_testing/AGENTS.md (the human-readable
# source of truth that documents the full option surface and each client's
# supported subset).
# ============================================================================

#Requires -Version 7.6
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Get-ClientRoster {
    [CmdletBinding()]
    param()

    # The Rust binary hosts several client flavours that share one full capability
    # superset. Every dimension the engine controls per run is represented so an
    # incompatible request is caught before launch.
    $rustCapabilities = @{
        Protocols   = @('http1', 'http2')
        Pipelines   = @('minimal', 'standard')
        Examples    = @('hello-world', 'request-response', 'request-response-streaming', 'json', 'json-transform', 'alloc', 'fanout', 'dependency', 'techempower-json')
        Sharing     = @('shared', 'per-worker', 'per-task')
        Compression = @('none', 'gzip', 'deflate', 'brotli')
    }

    # WinHTTP is the Rust binary's only HTTP/3-capable transport.
    $winHttpCapabilities = $rustCapabilities.Clone()
    $winHttpCapabilities.Protocols = @('http1', 'http2', 'http3')
    # WinHTTP owns gzip/deflate negotiation, so algorithm-specific requests cannot
    # be attributed honestly. Its baseline run reports the effective mode as native.
    $winHttpCapabilities.Compression = @('none')

    # This is the first Windows build supported by fetch_winhttp's platform contract.
    $winHttpMinimumWindowsBuild = 22000

    # The .NET client supports a strict subset (verified against Program.cs).
    $dotnetCapabilities = @{
        Protocols   = @('http1', 'http2', 'http3')
        Pipelines   = @('minimal')
        Examples    = @('hello-world', 'request-response', 'request-response-streaming', 'json')
        Sharing     = @('shared', 'per-worker')
        Compression = @('none', 'gzip', 'deflate')
    }

    # WinHTTP requires Windows. The other Rust clients are portable.
    # SupportsServerMeasurement marks clients that can collect the server's
    # measurement window when requested.
    @(
        [pscustomobject]@{
            Name                  = 'fetch-with-tokio'
            Binary                = 'http_load_client'
            ClientFlag            = 'fetch-with-tokio'
            RequiresTlsForHttp2   = $false
            MinimumWindowsBuild   = $null
            WindowsOnly           = $false
            SupportsServerMeasurement = $true
            SupportsRate          = $true
            RequiresQuicForHttp3  = $false
            Capabilities          = $rustCapabilities
        }
        [pscustomobject]@{
            Name                  = 'arty-with-winhttp'
            Binary                = 'http_load_client'
            ClientFlag            = 'arty-with-winhttp'
            RequiresTlsForHttp2   = $true
            MinimumWindowsBuild   = $winHttpMinimumWindowsBuild
            WindowsOnly           = $true
            SupportsServerMeasurement = $true
            SupportsRate          = $true
            RequiresQuicForHttp3  = $false
            Capabilities          = $winHttpCapabilities
        }
        [pscustomobject]@{
            Name                  = 'reqwest-with-arty'
            Binary                = 'http_load_client'
            ClientFlag            = 'reqwest-with-arty'
            RequiresTlsForHttp2   = $false
            MinimumWindowsBuild   = $null
            WindowsOnly           = $false
            SupportsServerMeasurement = $true
            SupportsRate          = $true
            RequiresQuicForHttp3  = $false
            Capabilities          = $rustCapabilities
        }
        [pscustomobject]@{
            Name                  = 'reqwest'
            Binary                = 'http_load_client'
            ClientFlag            = 'reqwest'
            RequiresTlsForHttp2   = $false
            MinimumWindowsBuild   = $null
            WindowsOnly           = $false
            SupportsServerMeasurement = $true
            SupportsRate          = $true
            RequiresQuicForHttp3  = $false
            Capabilities          = $rustCapabilities
        }
        [pscustomobject]@{
            Name                  = 'dotnet'
            Binary                = 'http_load_client_dotnet'
            ClientFlag            = $null
            RequiresTlsForHttp2   = $false
            MinimumWindowsBuild   = $null
            WindowsOnly           = $false
            SupportsServerMeasurement = $false
            SupportsRate          = $false
            RequiresQuicForHttp3  = $true
            Capabilities          = $dotnetCapabilities
        }
    )
}

# Selects the roster entries eligible on this host from an operator-supplied name
# list. There is no default set: a client list must always be specified, so a run
# never silently launches an unintended roster. Throws on an empty list or an
# unknown name so both omissions and typos fail loudly.
function Select-Clients {
    [CmdletBinding()]
    param(
        [string[]]$RequestedNames
    )

    $roster = Get-ClientRoster
    $known = $roster.Name

    $requested = @($RequestedNames | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($requested.Count -eq 0) {
        throw "No clients specified. The -Clients parameter is required; choose one or more of: $($known -join ', ')."
    }

    $unknown = $requested | Where-Object { $_ -notin $known }
    if ($unknown) {
        throw "Unknown client(s): $($unknown -join ', '). Known clients: $($known -join ', ')."
    }
    $roster = $roster | Where-Object { $_.Name -in $requested }

    $roster | Where-Object { -not ($_.WindowsOnly -and -not $IsWindows) }
}

# Resolves an operator-supplied override path to an absolute file path, failing
# fast with a clear message when it is missing or points at a directory.
function Resolve-OverrideBinaryPath {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Label
    )

    $resolved = Resolve-Path -LiteralPath $Path -ErrorAction SilentlyContinue
    if (-not $resolved) { throw "$Label path not found: $Path" }
    if (-not (Test-Path -LiteralPath $resolved.Path -PathType Leaf)) {
        throw "$Label must point to an executable file, not a directory: $($resolved.Path)"
    }
    $resolved.Path
}

# Builds a binary-name -> executable-path map from operator-supplied -RustBin /
# -DotnetBin paths, so a specific build can be exercised without copying it into
# bin/. The binary name each path maps to is taken from the roster so it stays
# correct if a roster binary is ever renamed. -RustBin covers every Rust client
# flavour (fetch-with-tokio, arty-with-winhttp, reqwest, reqwest-with-arty).
# because they all share one binary.
function Resolve-BinaryOverrides {
    [CmdletBinding()]
    param(
        [string]$RustBin,
        [string]$DotnetBin
    )

    $roster = Get-ClientRoster
    $overrides = @{}
    if ($RustBin) {
        $rustBinary = ($roster | Where-Object { $_.Name -eq 'fetch-with-tokio' }).Binary
        $overrides[$rustBinary] = Resolve-OverrideBinaryPath -Path $RustBin -Label '-RustBin'
    }
    if ($DotnetBin) {
        $dotnetBinary = ($roster | Where-Object { $_.Name -eq 'dotnet' }).Binary
        $overrides[$dotnetBinary] = Resolve-OverrideBinaryPath -Path $DotnetBin -Label '-DotnetBin'
    }
    $overrides
}

# Returns $null when the client can run the given configuration, otherwise a
# short reason describing the first unsupported dimension.
function Get-ClientSkipReason {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][pscustomobject]$Client,
        [Parameter(Mandatory)][string]$Server,
        [Parameter(Mandatory)][string]$Protocol,
        [Parameter(Mandatory)][string]$Pipeline,
        [Parameter(Mandatory)][string]$Compression,
        [Parameter(Mandatory)][string]$ClientSharing,
        [Parameter(Mandatory)][string]$Example,
        [AllowNull()]$Rate,
        [Parameter(Mandatory)][bool]$MeasureServer
    )

    $caps = $Client.Capabilities

    if ($Client.MinimumWindowsBuild -and
        [Environment]::OSVersion.Version.Build -lt $Client.MinimumWindowsBuild) {
        return "requires Windows build $($Client.MinimumWindowsBuild) or later"
    }

    if ($Client.RequiresTlsForHttp2 -and
        $Protocol.ToLowerInvariant() -eq 'http2' -and
        ([uri]$Server).Scheme -ne 'https') {
        return 'requires HTTPS for HTTP/2 because WinHTTP does not support h2c'
    }

    if ($Protocol.ToLowerInvariant() -notin $caps.Protocols) {
        return "does not support protocol '$Protocol'"
    }
    if ($Protocol.ToLowerInvariant() -eq 'http3' -and
        ([uri]$Server).Scheme -ne 'https') {
        return 'requires HTTPS for HTTP/3'
    }
    if ($Protocol.ToLowerInvariant() -eq 'http3' -and
        $Client.RequiresQuicForHttp3 -and
        -not [System.Net.Quic.QuicConnection]::IsSupported) {
        return 'requires a supported QUIC implementation for HTTP/3'
    }
    if ($Client.Name -eq 'dotnet' -and
        $Protocol.ToLowerInvariant() -eq 'http3' -and
        $Compression.ToLowerInvariant() -ne 'none') {
        return 'load-testing HTTP/3 supports only identity responses'
    }
    if ($Pipeline.ToLowerInvariant() -notin $caps.Pipelines) {
        return "does not support pipeline '$Pipeline'"
    }
    if ($Client.Name -eq 'arty-with-winhttp' -and
        $Compression.ToLowerInvariant() -ne 'none') {
        return 'uses transport-controlled gzip/deflate compression (reported as native)'
    }
    if ($Compression.ToLowerInvariant() -notin $caps.Compression) {
        return "does not support compression '$Compression'"
    }
    if ($ClientSharing.ToLowerInvariant() -notin $caps.Sharing) {
        return "does not support client sharing '$ClientSharing'"
    }
    if ($Example.ToLowerInvariant() -notin $caps.Examples) {
        return "does not support example '$Example'"
    }
    if ($null -ne $Rate -and -not $Client.SupportsRate) {
        return 'does not support constant offered rate'
    }
    if ($MeasureServer -and -not $Client.SupportsServerMeasurement) {
        return 'does not support server measurement collection'
    }

    $null
}
