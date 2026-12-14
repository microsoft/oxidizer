# HTTP load testing

This directory contains the build and run scripts for the Rust and .NET HTTP load-test programs.

The Rust crates live in `crates/http_load_models`, `crates/http_load_client`, and `crates/http_load_server`. The .NET projects live in `dotnet/http_load_models`, `dotnet/http_load_client`, `dotnet/http_load_server`, and `dotnet/http_load_client_tests`.

The load generator supports these clients:

- `fetch-with-tokio`
- `arty-with-winhttp`, on Windows
- `reqwest-with-arty`
- `reqwest`
- `dotnet`

The Rust server supports the `axum` serving layer. The .NET server supports Kestrel and Windows HTTP.sys.

## Build

Run `build.ps1` from the repository:

```powershell
pwsh -NoProfile -File .\load_testing\build.ps1
```

Use `-Platform` to select `win-x64`, `win-arm64`, `linux-x64`, or `linux-arm64`. Use `-Components` to select a subset of the load clients and servers.
Each non-dry-run build replaces both `load_testing/bin` and `load_testing/load_testing.zip`. Select every platform and component needed for the payload in one invocation, or save the previous payload before rebuilding. A selective build does not preserve artifacts from an earlier build.

Linux Rust builds must run on a Linux host with a matching architecture. On Windows, the script uses WSL.

## Run a server

Start the Rust server:

```powershell
pwsh -NoProfile -File .\load_testing\server.ps1 -ServingLayer axum -Tls
```

Start the .NET HTTP.sys server on Windows:

HTTP.sys requires an existing Windows TLS certificate binding for the selected hostname or IP address and port. The command below requires a binding for `127.0.0.1:8080`. Run `netsh http show sslcert` to inspect installed bindings before starting the server. Create or install the required binding through your Windows certificate-management process. A non-elevated listener can also require a separate URL reservation.

```powershell
pwsh -NoProfile -File .\load_testing\server.ps1 -Dotnet `
    -ServingLayer httpsys -Tls -Hostname 127.0.0.1
```

## Run a client

List the available presets:

```powershell
pwsh -NoProfile -File .\load_testing\client.ps1 -ListPresets
```

Run a preset:

```powershell
pwsh -NoProfile -File .\load_testing\client.ps1 `
    -Server https://127.0.0.1:8080 `
    -Preset validation `
    -Clients fetch-with-tokio,reqwest
```

Use `-OutputDir` to isolate each invocation's CSV files. The launcher creates dated subdirectories below that path.

Use `-DryRun` to inspect the commands without starting a load client. Use `-RustBin` or `-DotnetBin` to test a binary outside `load_testing/bin`.

## Data

The clients write one CSV row for each completed load-test run. The Rust and .NET result schemas follow `test_data/http-client-csv-conformance.json`.

The `validation` preset exercises the hello-world, request-response, and streaming request-response scenarios.

## Manual Azure environment

The `cloud-manual` directory contains scripts and Bicep files for a persistent manual Azure test environment. See `cloud-manual/README.md`.

## Development checks

The CLI contract test validates build planning, client selection, and launcher command construction:

```powershell
pwsh -NoProfile -File .\load_testing\dev\verify-cli-contract.ps1
```
