// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Top-level deployment for the Oxidizer load test environment.
// Resource group scope. Consumed by ../deploy.ps1, which prepares the
// secrets (Windows password, SSH key pair, Windows installer script body)
// before invoking this template.
//
// All resource names are derived from `namePrefix` so the same template can
// be rerun against alternative environments by changing a single parameter.

targetScope = 'resourceGroup'

@description('Short prefix used to name every resource. Default `oxld` (Oxidizer Load test).')
param namePrefix string = 'oxld'

@description('Azure region. South Central US is the operational region for this environment.')
param location string = resourceGroup().location

@description('OpenSSH-format public key for the oxuser account on every VM.')
param sshPublicKey string

@description('Windows local admin password for oxuser. Passed through from deploy.ps1 (read out of Key Vault or freshly generated).')
@secure()
param windowsAdminPassword string

@description('Raw PowerShell script content for the Windows first-boot installer. deploy.ps1 reads Install-AppsWindows.ps1 and passes it through unmodified; the SSH key is supplied separately as a runCommand parameter.')
@secure()
param windowsFirstBootScript string

@description('Base64-encoded cloud-init YAML for Linux VMs.')
@secure()
param linuxCloudInitBase64 string

@description('Marketplace image reference for Linux VMs.')
param linuxMarketplaceImage object = {
  publisher: 'MicrosoftCBLMariner'
  offer: 'azure-linux-3'
  sku: 'azure-linux-3-gen2'
  version: 'latest'
}

@description('Marketplace image reference for Windows VMs.')
param windowsMarketplaceImage object = {
  publisher: 'MicrosoftWindowsServer'
  offer: 'WindowsServer'
  sku: '2025-datacenter-azure-edition'
  version: 'latest'
}

@description('VM SKU. HBv4 high-CPU SKU as required for load test workloads.')
param vmSize string = 'Standard_HB176rs_v4'

@description('OS disk size in GiB.')
param osDiskSizeGB int = 512

@description('Number of Linux VMs.')
param linuxVmCount int = 3

@description('Number of Windows VMs.')
param windowsVmCount int = 2

@description('Name of the Key Vault that holds the oxuser secrets. Created in phase 1 (kv-bootstrap.bicep). Used here as the NSP target.')
param keyVaultName string

@description('Resource tags applied to every resource.')
param tags object = {
  Environment: 'NonProd'
  Purpose: 'LoadTesting'
  ManagedBy: 'load_testing/environment/manual/deploy.ps1'
}

// ---------------- Modules ----------------
// NOTE: Key Vault and its role assignment are created by kv-bootstrap.bicep
// (a separate phase) so that deploy.ps1 can populate the secrets before this
// phase runs and consumes them. We reference it here as `existing` to feed its
// resource ID into the NSP association.

resource keyVault 'Microsoft.KeyVault/vaults@2023-07-01' existing = {
  name: keyVaultName
}

module networkModule 'modules/network.bicep' = {
  name: 'network'
  params: {
    namePrefix: namePrefix
    location: location
    tags: tags
  }
}

// NSP guards the Key Vault data plane. See modules/nsp.bicep for the
// rationale (Bastion is not NSP-associable; KV is the natural target).
module nspModule 'modules/nsp.bicep' = {
  name: 'nsp'
  params: {
    namePrefix: namePrefix
    location: location
    keyVaultId: keyVault.id
    tags: tags
  }
}

// SSH public key resource (per the user request: "stored as SSH key pair resource
// in same resource group"). This is a managed reference for operators; VMs get
// the key data inline via osProfile, they do not look it up from here.
resource sshPublicKeyResource 'Microsoft.Compute/sshPublicKeys@2024-11-01' = {
  name: '${namePrefix}-oxuser-ssh'
  location: location
  tags: tags
  properties: {
    publicKey: sshPublicKey
  }
}

// ---------------- Image references ----------------
// Resolve the storageProfile.imageReference object once based on
// useMarketplaceImages, then feed it into every VM module call. This keeps the
// vm.bicep module agnostic of the underlying image-source mechanism.

var linuxImageReference = linuxMarketplaceImage
var windowsImageReference = windowsMarketplaceImage

// The marketplace image supports platform-managed hotpatching.
var windowsPatchMode = 'AutomaticByPlatform'

// ---------------- Linux VMs ----------------

module linuxVms 'modules/vm.bicep' = [for i in range(1, linuxVmCount): {
  name: 'vm-lin-${i}'
  params: {
    vmName: '${namePrefix}-lin-${i}'
    osType: 'Linux'
    location: location
    vmSize: vmSize
    osDiskSizeGB: osDiskSizeGB
    subnetId: networkModule.outputs.loadTestSubnetId
    imageReference: linuxImageReference
    sshPublicKey: sshPublicKey
    linuxCloudInitBase64: linuxCloudInitBase64
    tags: tags
  }
}]

// ---------------- Windows VMs ----------------

module windowsVms 'modules/vm.bicep' = [for i in range(1, windowsVmCount): {
  name: 'vm-win-${i}'
  params: {
    vmName: '${namePrefix}-win-${i}'
    osType: 'Windows'
    location: location
    vmSize: vmSize
    osDiskSizeGB: osDiskSizeGB
    subnetId: networkModule.outputs.loadTestSubnetId
    imageReference: windowsImageReference
    sshPublicKey: sshPublicKey
    windowsAdminPassword: windowsAdminPassword
    windowsFirstBootScript: windowsFirstBootScript
    windowsPatchMode: windowsPatchMode
    tags: tags
  }
}]

// ---------------- Outputs ----------------

output bastionName string = networkModule.outputs.bastionName
output sshPublicKeyResourceId string = sshPublicKeyResource.id
output linuxVmNames array = [for i in range(1, linuxVmCount): '${namePrefix}-lin-${i}']
output windowsVmNames array = [for i in range(1, windowsVmCount): '${namePrefix}-win-${i}']
