# Cloud load testing

The cloud load-test environment measures complete HTTP workloads on two Azure VMs. The server VM and the client VM use private network addresses.

Use cloud load testing when a code change can affect network behavior, multi-thread behavior, or end-to-end throughput. Criterion runs local timing benchmarks. Callgrind counts processor instructions. Use Criterion and Callgrind for isolated operations.

## Prerequisites

Install Azure CLI and PowerShell 7.6 or later. Run `az login` and select the target subscription with `az account set --subscription <subscription-id>`.

The signed-in identity must create resources and role assignments. The script uses its active subscription when you do not pass `-SubscriptionId`.

The default `-BuildMode Local` uses WSL or a Linux host to build the `http_load_client` and `http_load_server` Rust components for the selected VM architecture. An x64 VM needs an x64 build environment. An Arm64 VM needs an Arm64 build environment.

Use `-BuildMode Remote` when the host does not have a matching Linux build environment. The client VM builds the Rust client and server from the current local working tree. This mode supports Windows ARM64 and any host without a matching WSL distribution.

Remote mode archives tracked and untracked working-tree files that exist on disk. It excludes Git data, build output, results, and cloud state. The script and the client VM use SHA-256 hashes to make sure that the source and bundle did not change during transfer.

## One-shot run

Run this command from the repository root:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 `
    -Action RunAll `
    -WslDistribution <distribution>
```

`RunAll` creates the VMs, builds and deploys the load-test bundle, runs the validation preset, and downloads the results. The command deletes the Azure resource group in a `finally` block.

To build the Rust binaries on the client VM, pass `-BuildMode Remote`:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 `
    -Action RunAll `
    -BuildMode Remote
```

Remote mode installs the Rust and native build tools on the client VM when they are absent. The first remote build takes longer. Later builds keep the Cargo target directory on the VM.

Remote mode cannot use `-SkipBuild`. The client VM must create the Rust bundle for each remote deployment.

When `-Components` includes a .NET component, the local host publishes that component for the selected Linux architecture. The script also adds the .NET client when `-ClientArgs` includes `dotnet`. It adds the .NET server when `-ServerRuntime dotnet` selects that server. The local host must have the required .NET SDK.

In local build mode, an omitted `-Components` value selects the Rust client and server. This default does not require a local .NET SDK unless the command selects a .NET client or server.

## Reuse warm VMs

A warm VM is a VM that already completed setup. A warm VM avoids the time and cost of a new deployment.

Run these commands for a baseline and a changed build:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Up
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Deploy
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Run -Label baseline
```

Add `-BuildMode Remote` to each `Deploy` command when the client VM must build the selected architecture.

Edit the code after the baseline run. Then deploy and run the changed build:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Deploy
pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Run -Label candidate
```

Use the same VM size, server configuration, client arguments, and preset for both runs. Compare the baseline and candidate CSV files after the candidate run.

Azure limits each `RunShellScript` invocation to 90 minutes. Split a multi-hour sweep into shorter `-Action Run` invocations.

Delete the environment when the comparison ends:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Down
```

## Read results

The script writes results under `load_testing/results/cloud/<run-id>/<job-id>/`. Each job directory contains CSV output, `client.log`, and `server.log`.

The CSV files include the client name, test example, protocol, worker count, and concurrency. They also include requests per second, success rate, latency percentiles, and server CPU use.

Use `completion_throughput` to compare request throughput. Use `lat_p50_ms`, `lat_p95_ms`, and `lat_p99_ms` to compare latency. Use `success_rate` to make sure that the workload completed. Use `srv_processor_usage_pct` to make sure that server CPU use stayed in the expected range.

Read `client.log` for client errors. Read `server.log` for process output and server errors.

Run the result action to download the latest job again:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action Results
```

## Cost and cleanup

The default x64 VM size is `Standard_D8s_v5`. The default Arm64 VM size is `Standard_D8ps_v6`. Both VMs use Trusted Launch with Secure Boot and vTPM.

The default x64 environment costs about $0.83 per hour before traffic and data charges. Azure prices vary by region and time.

Always run `-Action Down` at the end of a manual session. The environment also has Azure shutdown schedules and guest power-off timers.

List automated environments in the active subscription:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\environment\cloud\Invoke-CloudLoadTest.ps1 -Action List
```

Review the list for orphan resource groups. Pass the correct `-RunId` to `-Action Down` for each orphan that has local state.

Use the [manual load-test environment](../load_testing/environment/manual/README.md) when you need a persistent environment or a VM configuration that this automated suite does not provide.
