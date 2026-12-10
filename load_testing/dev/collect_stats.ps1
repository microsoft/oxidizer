# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

param(
    [string]$Example = "json"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$client = "$PSScriptRoot/../../target/release/http_load_client.exe"
$endpoint = "https://localhost:8080"
$aargs = @(
    "--concurrency", "100",
    "--example", $Example,
    "--duration", "30",
    "--compression", "gzip"
)

cargo build --release -p http_load_client

foreach ($worker_count in @(2, 8, 16)) {
foreach ($client_type in @("fetch-with-tokio", "reqwest")) {
    $cvs_file = "$PSScriptRoot/load_test_results_$($Example)_$($client_type)_$($worker_count).csv"

    for ($i = 1; $i -le 3; $i++) {
        Write-Host "Running test iteration $i with client type: $client_type and worker count: $worker_count"        
        & $client $endpoint @aargs --client $client_type --workers $worker_count --csv-output $cvs_file
    }
}
}
