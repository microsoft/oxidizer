#!/usr/bin/env pwsh
# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# Mimalloc benchmark: compares default allocator vs mimalloc across HTTP clients

#Requires -Version 7.6
Set-StrictMode -Version Latest
$PSNativeCommandUseErrorActionPreference = $true

$ErrorActionPreference = "Stop"

$ScriptDir = $PSScriptRoot
$ProjectDir = (Resolve-Path -LiteralPath (Join-Path (Join-Path $ScriptDir '..') '..')).Path

$Url = "https://localhost:8080"
$CommonArgs = @(
    "--concurrency", "100",
    "--example", "json",
    "--workers", "24",
    "--duration", "120",
    "--compression", "gzip"
)
$Clients = @("fetch-with-tokio", "reqwest")

function Run-Test($Client, $Features = $null) {
    $label = if ($Features) { "with $Features" } else { "default allocator" }
    Write-Host "`n>> Testing $Client ($label)" -ForegroundColor Cyan

    $cargoArgs = @("run", "--release", "-p", "http_load_client")
    if ($Features) { $cargoArgs += "--features", $Features }
    $cargoArgs += "--", $Url, "--client", $Client
    $cargoArgs += $CommonArgs

    Push-Location -LiteralPath $ProjectDir
    try {
        & cargo @cargoArgs
        if ($LASTEXITCODE -ne 0) { throw "Test failed: $Client ($label)" }
    }
    finally {
        Pop-Location
    }
}

Write-Host "=== Mimalloc Benchmark ===" -ForegroundColor Yellow

foreach ($client in $Clients) { Run-Test $client }
foreach ($client in $Clients) { Run-Test $client "mimalloc" }

Write-Host "`n=== Benchmark Complete ===" -ForegroundColor Green
