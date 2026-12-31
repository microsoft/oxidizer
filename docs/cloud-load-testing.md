# Cloud load testing

The cloud load-test environment measures complete HTTP workloads on two Azure VMs. The server VM and the client VM use private network addresses.

Use cloud load testing when a code change can affect network behavior, multi-thread behavior, or end-to-end throughput. Criterion runs local timing benchmarks. Callgrind counts processor instructions. Use Criterion and Callgrind for isolated operations.

## Prerequisites

Install Azure CLI, PowerShell 7.6 or later, and the OpenSSH client that provides `ssh-keygen`. The `Up` and `RunAll` actions use `ssh-keygen` to create an ephemeral key for Azure Linux VM provisioning. They do not expose SSH to the network.

Run `az login` and select the target subscription with `az account set --subscription <subscription-id>`. Azure CLI sign-in must resolve to an Azure user. The preflight checks this with `az ad signed-in-user show`, so it does not support service-principal sign-in.

The preflight requires the signed-in user to hold `Owner`, `User Access Administrator`, or `Role Based Access Control Administrator` at the target subscription scope. A qualifying direct, group, or inherited assignment satisfies this requirement. The user must also have permission to create the required Azure resources and role assignments. The script uses the active subscription when you do not pass `-SubscriptionId`.

The default `-BuildMode Local` uses WSL or a Linux host to build the `http_load_client` and `http_load_server` Rust components for the selected VM architecture. An x64 VM needs an x64 build environment. An Arm64 VM needs an Arm64 build environment.

Use `-BuildMode Remote` when the host does not have a matching Linux build environment. The client VM builds the Rust client and server from the current local working tree. This mode supports Windows ARM64 and any host without a matching WSL distribution.

Remote mode archives every Git-tracked file, including uncommitted local modifications, and every non-ignored untracked file. It excludes `.gitignore`d files, Git data, build output, results, and cloud state. The script and the client VM use SHA-256 hashes to make sure that the source and bundle did not change during transfer.

## One-shot run

Run this command from the repository root:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 `
    -Action RunAll `
    -WslDistribution <distribution>
```

`RunAll` creates the VMs, builds and deploys the load-test bundle, runs the validation preset, and downloads the results. It attempts to delete the Azure resource group in a `finally` block, including when the run fails. If cleanup fails or is interrupted, retry it with the same run ID:

```powershell
pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 `
    -Action Down `
    -RunId <run-id>
```

`RunAll` teardown deletes the resource group and its Blob storage irreversibly, even when result collection fails. When transient errors may require another attempt to retrieve results, use the warm-VM workflow described below. It leaves the Azure resources available between `Results` attempts.

To build the Rust binaries on the client VM, pass `-BuildMode Remote`:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 `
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

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Up
pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Deploy
pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Run -Label baseline
```

Add `-BuildMode Remote` to each `Deploy` command when the client VM must build the selected architecture.

Edit the code after the baseline run. Then deploy and run the changed build:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Deploy
pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Run -Label candidate
```

Use the same VM size, server configuration, client arguments, and preset for both runs. Compare the baseline and candidate CSV files after the candidate run.

Azure limits each `RunShellScript` invocation to 90 minutes. Split a multi-hour sweep into shorter `-Action Run` invocations.

Delete the environment when the comparison ends:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Down
```

## Read results

The script writes results under `load_testing/results/cloud/<run-id>/<job-id>/`. A normal run produces `client.log`, `server.log`, and CSV files in the job directory. A failed or interrupted run may produce only partial results, such as logs without CSV files.

The CSV files include the client name, test example, protocol, worker count, and concurrency. They also include requests per second, success rate, latency percentiles, and server CPU use.

Use `completion_throughput` to compare request throughput. Use `lat_p50_ms`, `lat_p95_ms`, and `lat_p99_ms` to compare latency. Use `success_rate` to make sure that the workload completed. Use `srv_processor_usage_pct` to make sure that server CPU use stayed in the expected range.

Read `client.log` for client errors. Read `server.log` for process output and server errors.

Run the result action to download blobs for the latest job from the run's Storage Account:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Results
```

`-Action Results` is available only while the run's Azure resources exist. Run it before `-Action Down` or the `RunAll` teardown removes the resource group.

## Cost and cleanup

The default x64 VM size is `Standard_D8s_v5`. The default Arm64 VM size is `Standard_D8ps_v6`. Both VMs use Trusted Launch with Secure Boot and vTPM.

The default x64 environment costs about $0.83 per hour before traffic and data charges. Azure prices vary by region and time.

Always run `-Action Down` at the end of a manual session. The environment also has Azure shutdown schedules and guest power-off timers. The `ExpiresAtUtc` tag is advisory. VM auto-shutdown stops the VMs and halts their compute billing, but the Storage Account and network address translation (NAT) resources remain until an operator deletes the resource group.

List automated environments in the active subscription:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action List
```

Review the list for orphan resource groups. Pass the correct `-RunId` to `-Action Down` for each orphan that has local state.

If the local `.state/<run-id>.json` file is gone, recover a confirmed orphan only after direct validation. Select the expected subscription, verify the resource group name, and confirm its `ManagedBy`, `RunId`, and `Owner` tags. If those values identify the expected cloud load-test run, delete the resource group directly:

```powershell
az account set --subscription <subscription-id>
az group show --name <resource-group> --query '{Name:name,ManagedBy:tags.ManagedBy,RunId:tags.RunId,Owner:tags.Owner}'
az group delete --name <resource-group> --yes
```

Ask the resource-group owner to perform this recovery when you cannot validate or delete the resource group.

Use the [manual load-test environment](../load_testing/cloud-manual/README.md) when you need a persistent environment or a VM configuration that this automated suite does not provide.
