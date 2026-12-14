# Automated cloud load-test environment

This environment runs the HTTP load test on two private Azure VMs. One VM hosts the server. The other VM runs the client.

The entrypoint is `Invoke-CloudLoadTest.ps1`. It uses the active Azure CLI subscription when you do not pass `-SubscriptionId`.

## Prerequisites

Install PowerShell 7.6 or later, Azure CLI, and the OpenSSH client that provides `ssh-keygen`. The automation uses `ssh-keygen` to create an ephemeral key for VM provisioning.

Sign in with `az login`. Sign-in must resolve to an Azure user because the preflight calls `az ad signed-in-user show`; service principals are not supported. At the target subscription scope, the user must have `Owner`, `User Access Administrator`, or `Role Based Access Control Administrator`, including a qualifying group or inherited assignment. The user must also have permission to create resources and role assignments. See the [operator guide](../../docs/cloud-load-testing.md) for the complete prerequisites.

The default `-BuildMode Local` builds the `http_load_client` and `http_load_server` Rust components. It requires a Linux build environment that matches the selected VM architecture. On Windows, install WSL and the Rust build tools for that architecture.

Use `-BuildMode Remote` when the host does not have a matching Linux build environment. The client VM builds the Rust `http_load_client` and `http_load_server` binaries from the current local working tree. This mode supports Windows ARM64 hosts and other hosts without a matching WSL or Linux environment.

The signed-in user receives role-based access to the run's Blob Storage account. The account enables its public HTTPS endpoint (`publicNetworkAccess: 'Enabled'`) so the local operator can transfer bundles and results. It disables anonymous Blob access and shared-key access (`allowSharedKeyAccess: false`). Azure role-based access control (RBAC) authorizes data access.

## Run once

The following command creates the environment, builds a bundle, runs the validation preset, downloads results, and deletes the resources:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 `
    -Action RunAll `
    -WslDistribution <distribution>
```

Use a remote build when the local host cannot build for the VM architecture:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 `
    -Action RunAll `
    -BuildMode Remote
```

`-BuildMode Remote` sends Git-tracked files, including local edits, and non-ignored untracked files to the client VM. It builds the Rust client and server there. You cannot combine this mode with `-SkipBuild`.

`RunAll` attempts automatic teardown in a `finally` block, including when the run fails. If teardown fails or is interrupted, retry it with `-Action Down -RunId <run-id>`.

If you select a .NET component with `-Components`, the local host publishes that component for the selected Linux architecture. The script also adds the .NET client when `-ClientArgs` includes `dotnet`. It adds the .NET server when you select `-ServerRuntime dotnet`. The local host must have the required .NET SDK.

## Keep VMs for repeated runs

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$script = '.\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1'
$runId = "warm-$((Get-Date).ToUniversalTime().ToString('yyyyMMdd-HHmmss'))-$([guid]::NewGuid().ToString('N').Substring(0, 6))"
$stateFile = ".\load_testing\cloud-auto\.state\$runId.json"

try {
    pwsh -NoProfile -File $script -Action Up -RunId $runId
    pwsh -NoProfile -File $script -Action Deploy -RunId $runId
    pwsh -NoProfile -File $script -Action Run -RunId $runId -Label baseline
    pwsh -NoProfile -File $script -Action Deploy -RunId $runId
    pwsh -NoProfile -File $script -Action Run -RunId $runId -Label candidate
}
finally {
    if (Test-Path -LiteralPath $stateFile -PathType Leaf) {
        pwsh -NoProfile -File $script -Action Down -RunId $runId
    }
}
```

Pass `-BuildMode Remote` to each `Deploy` action when the VMs should build the changed working tree.

Pass `-RunId <run-id>` when more than one state file exists.

## Select a workload

The `Run` action uses the `validation` preset by default. Pass `-Preset <name>` or `-ClientArgs <client-arguments>` to select other load-client arguments.

The following configuration deploys and selects the .NET server:

```powershell
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$script = '.\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1'
$runId = '<run-id>'

pwsh -NoProfile -File $script -Action Deploy -RunId $runId -ServerRuntime dotnet
pwsh -NoProfile -File $script `
    -Action Run `
    -RunId $runId `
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

pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Results
pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Status
pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action List
pwsh -NoProfile -File .\load_testing\cloud-auto\Invoke-CloudLoadTest.ps1 -Action Down
```

The script writes downloaded results under `load_testing/results/cloud/<run-id>/<job-id>/`. The `Results` action reads blobs from the run's Storage Account, so it must run before `Down` or another teardown removes the Azure resources.

The default x64 VM size is `Standard_D8s_v5`. The default Arm64 VM size is `Standard_D8ps_v6`. Both VMs use Trusted Launch with Secure Boot and vTPM.

Default x64 VMs cost about $0.83 per hour before traffic and data charges. Run `-Action Down` at the end of every manual session.

Azure limits each `RunShellScript` invocation to 90 minutes. Split a multi-hour sweep into shorter `-Action Run` invocations.

See [`docs/cloud-load-testing.md`](../../docs/cloud-load-testing.md) for the full operator guide.
