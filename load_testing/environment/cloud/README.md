# Automated cloud load-test environment

This environment runs the HTTP load test on two private Azure VMs. One VM hosts the server. The other VM runs the client.

The entrypoint is `Invoke-CloudLoadTest.ps1`. It uses the active Azure CLI subscription when you do not pass `-SubscriptionId`.

## Prerequisites

Sign in with `az login`.

The default `-BuildMode Local` builds the `http_load_client` and `http_load_server` Rust components. It requires a Linux build environment that matches the selected VM architecture. On Windows, install WSL and the Rust build tools for that architecture.

Use `-BuildMode Remote` when the host does not have a matching Linux build environment. The client VM builds the Rust `http_load_client` and `http_load_server` binaries from the current local working tree. This mode supports Windows ARM64 hosts and other hosts without a matching WSL or Linux environment.

The signed-in identity must create resources and role assignments. It receives access to the private Blob Storage account.

## Run once

The following command creates the environment, builds a bundle, runs the validation preset, downloads results, and deletes the resources:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 `
    -Action RunAll `
    -WslDistribution <distribution>
```

Use a remote build when the local host cannot build for the VM architecture:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 `
    -Action RunAll `
    -BuildMode Remote
```

`-BuildMode Remote` sends tracked and untracked working-tree files to the client VM. It builds the Rust client and server there. You cannot combine this mode with `-SkipBuild`.

If you select a .NET component with `-Components`, the local host publishes that component for the selected Linux architecture. The script also adds the .NET client when `-ClientArgs` includes `dotnet`. It adds the .NET server when you select `-ServerRuntime dotnet`. The local host must have the required .NET SDK.

## Keep VMs for repeated runs

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Up
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Deploy
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Run -Label baseline
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Deploy
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Run -Label candidate
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Down
```

Pass `-BuildMode Remote` to each `Deploy` action when the VMs should build the changed working tree.

Pass `-RunId <run-id>` when more than one state file exists.

## Select a workload

The `Run` action uses the `validation` preset by default. Pass `-Preset <name>` or `-ClientArgs <client-arguments>` to select other load-client arguments.

The following configuration selects the .NET server:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 `
    -Action Run `
    -Label dotnet `
    -ServerRuntime dotnet
```

Pass `-Tls:$false` for an HTTP run. Pass `-Processors 0-3` to limit the server process to that CPU list.

## Read and remove runs

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Results
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Status
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action List
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Down
```

The script writes downloaded results under `load_testing/results/cloud/<run-id>/<job-id>/`.

The default x64 VM size is `Standard_D8s_v5`. The default Arm64 VM size is `Standard_D8ps_v6`. Both VMs use Trusted Launch with Secure Boot and vTPM.

Default x64 VMs cost about $0.83 per hour before traffic and data charges. Run `-Action Down` at the end of every manual session.

Azure limits each `RunShellScript` invocation to 90 minutes. Split a multi-hour sweep into shorter `-Action Run` invocations.

See [`docs/cloud-load-testing.md`](../../../docs/cloud-load-testing.md) for the full operator guide.
