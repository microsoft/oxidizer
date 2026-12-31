# Manual Azure load-test environment

This directory provisions an Azure environment for the HTTP load tests. The environment contains Linux and Windows virtual machines, a virtual network, Azure Bastion, and a Key Vault for access credentials.

The scripts use the active Azure CLI login. Provide a subscription ID and an operator group name. The group receives access to the Key Vault.

## Prerequisites

Install PowerShell 7.6 or later, Azure CLI 2.60 or later, and an OpenSSH client. Sign in with `az login`. The account must create resources and role assignments in the target subscription.

The signed-in account also needs Key Vault secret access. Membership in the operators group, including transitive membership, normally provides this access after role assignment. Equivalent Key Vault data-plane access granted independently also works. See `deploy.ps1` help for the remaining prerequisites.

## Provision

Run the deployment from the repository root:

```powershell
pwsh -NoProfile -File .\load_testing\cloud-manual\deploy.ps1 `
    -SubscriptionId <subscription-id> `
    -OperatorsGroupName <group-name> `
    -ResourceGroupName <resource-group> `
    -NamePrefix loadtest
```

The script registers required providers, creates the resource group, stores VM credentials in Key Vault, and deploys the Bicep templates. The script requests deallocation of the VMs after deployment and fails if any request cannot be submitted.

Use `-VmSku <sku>` to select another VM size. Use `-NoDeallocate` to leave the VMs running after deployment.

## Connect

Start a VM and open Azure Bastion tunnels:

```powershell
pwsh -NoProfile -File .\load_testing\cloud-manual\Connect-Vm.ps1 `
    -SubscriptionId <subscription-id> `
    -ResourceGroupName <resource-group> `
    -NamePrefix loadtest `
    -VmName lin-1
```

Use `win-1` to connect to a Windows VM. The script prints the SSH or RDP command.

Retrieve the SSH key before connecting from a new workstation:

```powershell
pwsh -NoProfile -File .\load_testing\cloud-manual\Get-Credentials.ps1 `
    -SubscriptionId <subscription-id> `
    -ResourceGroupName <resource-group> `
    -NamePrefix loadtest `
    -Output SshKey
```

Omit `-Output` to copy the Windows password to the clipboard for RDP:

```powershell
pwsh -NoProfile -File .\load_testing\cloud-manual\Get-Credentials.ps1 `
    -SubscriptionId <subscription-id> `
    -ResourceGroupName <resource-group> `
    -NamePrefix loadtest
```

## Stop

Deallocate one or more VMs after a test:

```powershell
pwsh -NoProfile -File .\load_testing\cloud-manual\Stop-Vm.ps1 `
    -SubscriptionId <subscription-id> `
    -ResourceGroupName <resource-group> `
    -NamePrefix loadtest `
    -VmName lin-1
```

For a dedicated load-test resource group, use `-All` instead of `-VmName`. This mode ignores `-NamePrefix` and deallocates every VM in the resource group.

## Status

Read the resource group and VM states without changing any resources:

```powershell
pwsh -NoProfile -File .\load_testing\cloud-manual\status.ps1 `
    -SubscriptionId <subscription-id> `
    -ResourceGroupName <resource-group> `
    -NamePrefix loadtest
```

## Remove

Delete the resource group:

```powershell
pwsh -NoProfile -File .\load_testing\cloud-manual\teardown.ps1 `
    -SubscriptionId <subscription-id> `
    -ResourceGroupName <resource-group> `
    -NamePrefix loadtest
```

The normal teardown keeps the soft-deleted Key Vault. Pass `-Purge` only when you also want to replace all stored credentials.
