# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# PowerShell script to start the HTTP load server.

[CmdletBinding()]
param(
    # Port to listen on. Both the Rust and .NET servers default to 8080.
    [int]$port = 8080,

    [switch]$tls,

    # Serve HTTP/3 exclusively. Requires .NET Kestrel and -tls.
    [switch]$http3,

    # Launcher baseline: a 100 ms wait models an I/O-bound handler. Direct binaries default to no
    # delay; changing this launcher baseline changes the standard experiment rather than CLI parity.
    [ValidateRange(0, [int]::MaxValue)]
    [int]$logicalLatency = 100,
    [switch]$dotnet,

    # Defaults to axum for Rust and kestrel for .NET.
    [ValidateSet('axum', 'kestrel', 'httpsys')]
    [string]$servingLayer,

    # HTTP.sys URL-prefix host. Use the receiver's private IP or DNS name for remote clients.
    [string]$hostname,

    # HTTP.sys only: request receives kept outstanding across the whole server, ASP.NET Core's
    # MaxAccepts. Defaults to five per processor in both servers.
    [ValidateRange(1, [int]::MaxValue)]
    [int]$maxReceives,

    # HTTP.sys only: requests HTTP.sys holds before rejecting new ones, ASP.NET Core's
    # RequestQueueLimit. Defaults to 1000 in both servers.
    [ValidateRange(1, [int]::MaxValue)]
    [int]$requestQueueLimit,

    # Base URL called by the dependency scenario.
    [string]$dependency,

    # One sequential call is the smallest dependency workload. These defaults mirror both server
    # binaries and apply only when -Dependency is configured.
    [ValidateRange(1, [int]::MaxValue)]
    [int]$dependencyCalls = 1,

    [ValidateSet('sequential', 'parallel')]
    [string]$dependencyMode = 'sequential',

    # Optional processor set to confine the server to, e.g. "0-9" or "0-3,8,10-11".
    # Indices are machine-wide; on Windows the set may span processor groups (via a
    # Job Object), on Linux it maps to taskset --cpu-list.
    [string]$processors
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

if (-not $servingLayer) {
    $servingLayer = if ($dotnet) { 'kestrel' } else { 'axum' }
}
if ($dotnet -and $servingLayer -notin @('kestrel', 'httpsys')) {
    throw "With -dotnet, -ServingLayer must be kestrel or httpsys."
}
if (-not $dotnet -and $servingLayer -ne 'axum') {
    throw "The $servingLayer serving layer requires -dotnet."
}
if ($servingLayer -eq 'httpsys' -and -not $IsWindows) {
    throw 'The httpsys serving layer requires Windows.'
}
if ($PSBoundParameters.ContainsKey('hostname')) {
    if ($servingLayer -ne 'httpsys') {
        throw '-Hostname applies only to the httpsys serving layer.'
    }
    if ([string]::IsNullOrWhiteSpace($hostname)) {
        throw '-Hostname must be a non-empty host name or IP address.'
    }
}

if ($http3 -and -not $dotnet) {
    throw "The -http3 flag requires -dotnet because the Rust load server does not implement HTTP/3."
}
if ($http3 -and -not $tls) {
    throw "The -http3 flag requires -tls because HTTP/3 is transported over QUIC with TLS."
}
if ($http3 -and $servingLayer -ne 'kestrel') {
    throw 'The -http3 flag requires the kestrel serving layer; the HTTP.sys load server supports HTTP/1.1 and HTTP/2.'
}

# Reuse the load-client engine library for processor-affinity handling. Every file
# defines functions only (plus one module-scoped constant) with no load-time side
# effects, so dot-source order does not matter.
foreach ($module in Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'lib') -Filter '*.ps1' | Sort-Object Name) {
    . $module.FullName
}

Write-Host "=== HTTP Load Server Startup ===" -ForegroundColor Green
Write-Host ""

# Report local IP addresses
Write-Host "Local IP Addresses:" -ForegroundColor Yellow
[System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() |
    Where-Object {
        $_.OperationalStatus -eq [System.Net.NetworkInformation.OperationalStatus]::Up
    } |
    ForEach-Object {
        $interface = $_
        $interface.GetIPProperties().UnicastAddresses |
            Where-Object {
                $_.Address.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetwork -and
                -not [System.Net.IPAddress]::IsLoopback($_.Address)
            } |
            ForEach-Object {
                Write-Host "  $($_.Address) ($($interface.Name))" -ForegroundColor Cyan
            }
    }

$extraArgs = @(
    "--port"
    $port
)

Write-Host "Port: $port" -ForegroundColor Yellow

if ($servingLayer -ne 'kestrel') {
    $extraArgs += @('--serving-layer', $servingLayer)
}
Write-Host "Serving layer: $servingLayer" -ForegroundColor Yellow
if ($PSBoundParameters.ContainsKey('hostname')) {
    $extraArgs += @('--hostname', $hostname)
}
if ($servingLayer -eq 'httpsys') {
    $effectiveHostname = if ($hostname) { $hostname } else { 'localhost' }
    Write-Host "HTTP.sys hostname: $effectiveHostname" -ForegroundColor Yellow
}
if ($PSBoundParameters.ContainsKey('maxReceives')) {
    if ($servingLayer -ne 'httpsys') {
        throw '-MaxReceives applies only to the httpsys serving layer.'
    }
    $extraArgs += @('--max-receives', $maxReceives)
    Write-Host "HTTP.sys max receives: $maxReceives" -ForegroundColor Yellow
}
if ($PSBoundParameters.ContainsKey('requestQueueLimit')) {
    if ($servingLayer -ne 'httpsys') {
        throw '-RequestQueueLimit applies only to the httpsys serving layer.'
    }
    $extraArgs += @('--request-queue-limit', $requestQueueLimit)
    Write-Host "HTTP.sys request queue limit: $requestQueueLimit" -ForegroundColor Yellow
}

if ($dependency) {
    $extraArgs += "--dependency"
    $extraArgs += $dependency
    $extraArgs += "--dependency-calls"
    $extraArgs += $dependencyCalls
    $extraArgs += "--dependency-mode"
    $extraArgs += $dependencyMode
    Write-Host "Dependency: $dependency ($dependencyCalls calls, $dependencyMode)" -ForegroundColor Yellow
}

if ($logicalLatency -gt 0) {
    $extraArgs += "--logical-latency"
    $extraArgs += $logicalLatency
    Write-Host "Logical latency: $logicalLatency ms" -ForegroundColor Yellow
}

if ($http3) {
    $extraArgs += "--http3"
    Write-Host "HTTP protocols: HTTP/3 only" -ForegroundColor Yellow
} elseif ($tls) {
    Write-Host "HTTP protocols: HTTP/1.1 and HTTP/2 with TLS" -ForegroundColor Yellow
} elseif ($servingLayer -eq 'httpsys') {
    Write-Host "HTTP protocols: HTTP/1.1 only (HTTP/2 requires TLS)" -ForegroundColor Yellow
} elseif ($servingLayer -eq 'kestrel') {
    Write-Host "HTTP protocols: HTTP/2 only without TLS; HTTP/1.1 and HTTP/2 with TLS" -ForegroundColor Yellow
} else {
    Write-Host "HTTP protocols: HTTP/1.1 and HTTP/2" -ForegroundColor Yellow
}

if ($tls) {
    if ($servingLayer -eq 'httpsys') {
        $extraArgs += '--tls'
        Write-Host 'HTTP.sys uses an existing Windows TLS certificate binding; see README.md.' -ForegroundColor Yellow
    } elseif ($dotnet) {
        # .NET server uses ASP.NET Core dev certificates
        Write-Host ""
        Write-Host "Ensuring ASP.NET Core dev certificates are installed..." -ForegroundColor Yellow

        # A missing or untrusted certificate is an expected probe result.
        $previousNativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        try {
            $PSNativeCommandUseErrorActionPreference = $false
            $null = dotnet dev-certs https --check --trust 2>&1
            $certificateCheckExitCode = $LASTEXITCODE
        }
        finally {
            $PSNativeCommandUseErrorActionPreference = $previousNativeErrorPreference
        }
        if ($certificateCheckExitCode -ne 0) {
            Write-Host "Installing and trusting ASP.NET Core dev certificates..." -ForegroundColor Yellow
            dotnet dev-certs https --trust
        } else {
            Write-Host "ASP.NET Core dev certificates are already installed and trusted" -ForegroundColor Cyan
        }

        $extraArgs += "--tls"
    } else {
        # Rust server uses custom PEM certificates
        $certPath = Join-Path $PSScriptRoot "cert.pem"
        $keyPath = Join-Path $PSScriptRoot "key.pem"

        # Generate certificates if they do not exist.
        if (-not ((Test-Path -LiteralPath $certPath) -and (Test-Path -LiteralPath $keyPath))) {
            Write-Host ""
            Write-Host "TLS certificates not found. Generating certificates..." -ForegroundColor Yellow
            & (Join-Path (Join-Path $PSScriptRoot 'bin') 'generate-cert.ps1') `
                -OutDir $PSScriptRoot
        }

        $extraArgs += "--cert"
        $extraArgs += $certPath
        $extraArgs += "--key"
        $extraArgs += $keyPath
    }

    Write-Host ""
    Write-Host "Enabling TLS" -ForegroundColor Yellow
} else {
    Write-Host ""
    Write-Host "Running without TLS (HTTP only)" -ForegroundColor Yellow
}

# Select the executable based on runtime choice
$executableName = if ($dotnet) {
    Write-Host "Using .NET server implementation" -ForegroundColor Cyan
    'http_load_server_dotnet'
} else {
    Write-Host "Using Rust server implementation" -ForegroundColor Cyan
    'http_load_server'
}
$executable = Join-Path (Get-PlatformBinDir -Root $PSScriptRoot) `
    "$executableName$(Get-ExeExtension)"

# Resolve optional processor pinning using the shared affinity planner. On Windows
# the server is launched inside a Job Object confined to the set; on Linux the set
# maps to a taskset prefix. With no -processors the server runs unpinned.
$serverProcessors = @()
$launchFile = $executable
$launchArgs = $extraArgs
if ($processors) {
    $affinity = Get-AffinityPlan -Processors $processors
    Write-Host ""
    Write-Host "Processor affinity: $($affinity.Display)" -ForegroundColor Yellow
    $serverProcessors = $affinity.WindowsProcessors
    if ($affinity.LinuxWrapper) {
        $launchFile = $affinity.LinuxWrapper.FileName
        $launchArgs = @($affinity.LinuxWrapper.PrefixArgs) + $executable + $extraArgs
    }
}

$processorBudget = if ($processors) { (ConvertTo-ProcessorList -Spec $processors).Count } else { Get-ProcessorCount }
$launchArgs += @('--processors', [string]$processorBudget)

Write-Host ""
Write-Host "Starting HTTP load server" -ForegroundColor Yellow
Write-Host "Press Ctrl+C to stop the server" -ForegroundColor Gray
Write-Host ""

$exitCode = Invoke-AffinedProcess -FilePath $launchFile -ArgumentList $launchArgs -WindowsProcessors $serverProcessors
exit $exitCode
