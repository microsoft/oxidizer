// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Single Linux or Windows VM associated with a single-instance VMSS Flex.
// One module call = one VM + one VMSS + one NIC + (Windows only) one Managed Run Command.
//
// Topology rationale: The user wants VMSS Flex per-VM for the automation hooks
// (Auto OS Upgrade, fleet operations) without paying for actual fleet behavior.
// Capacity 0 on the VMSS itself means the VMSS owns no instances of its own —
// the VM resource is created independently and binds to the VMSS via the
// `virtualMachineScaleSet` property. This is the documented "VMSS Flex manual
// instance creation" pattern.

@description('VM name (also seed for VMSS name).')
param vmName string

@description('OS family.')
@allowed([
  'Linux'
  'Windows'
])
param osType string

@description('Azure region.')
param location string

@description('VM SKU.')
param vmSize string = 'Standard_HB176rs_v4'

@description('OS disk size in GiB.')
param osDiskSizeGB int = 512

@description('OS disk storage account type.')
param osDiskType string = 'Premium_LRS'

@description('Subnet resource ID for the NIC.')
param subnetId string

@description('Marketplace image reference for the VM.')
param imageReference object

@description('Local admin username.')
param adminUsername string = 'oxuser'

@description('OpenSSH public key (single line). Used for Linux VMs and Windows VMs.')
param sshPublicKey string

@description('Windows local admin password. Required for Windows VMs (ignored for Linux).')
@secure()
param windowsAdminPassword string = ''

@description('Raw PowerShell script content for the Windows first-boot installer. Required for Windows. Delivered via Microsoft.Compute/virtualMachines/runCommands which accepts large inline scripts without the command-line size limit that plagues CustomScriptExtension.')
@secure()
param windowsFirstBootScript string = ''

@description('Windows patch mode. The value is ignored for Linux.')
@allowed([
  'Manual'
  'AutomaticByPlatform'
])
param windowsPatchMode string = 'Manual'

@description('Linux cloud-init user data (base64 encoded). Required for Linux.')
@secure()
param linuxCloudInitBase64 string = ''

@description('Resource tags.')
param tags object = {}

var isWindows = osType == 'Windows'

// Windows patch settings derived from windowsPatchMode. `Manual` requires
// enableAutomaticUpdates=false and leaves assessmentMode at its image default
// Platform-managed patching applies to the marketplace image.
// `AutomaticByPlatform` lets Azure orchestrate patching on the next VM start.
var windowsAutomaticUpdates = windowsPatchMode == 'AutomaticByPlatform'
var windowsPatchSettings = windowsPatchMode == 'AutomaticByPlatform'
  ? {
      patchMode: 'AutomaticByPlatform'
      assessmentMode: 'AutomaticByPlatform'
      automaticByPlatformSettings: {
        rebootSetting: 'IfRequired'
      }
    }
  : {
      patchMode: 'Manual'
    }

resource nic 'Microsoft.Network/networkInterfaces@2024-05-01' = {
  name: '${vmName}-nic'
  location: location
  tags: tags
  properties: {
    ipConfigurations: [
      {
        name: 'ipconfig1'
        properties: {
          privateIPAllocationMethod: 'Dynamic'
          privateIPAddressVersion: 'IPv4'
          subnet: {
            id: subnetId
          }
        }
      }
    ]
  }
}

// VMSS Flex container with no VM profile and no SKU — pure automation hook
// for a single externally-created VM. The VM declares its own sku/profile and
// binds to this VMSS via the `virtualMachineScaleSet` property. Specifying a
// `sku` block here is rejected by ARM with "Sku cannot be specified for a
// Virtual Machine Scale Set without a Virtual Machine profile."
resource vmss 'Microsoft.Compute/virtualMachineScaleSets@2024-11-01' = {
  name: '${vmName}-vmss'
  location: location
  tags: tags
  properties: {
    orchestrationMode: 'Flexible'
    // Single fault domain — the user explicitly accepted minimum redundancy.
    platformFaultDomainCount: 1
  }
}

resource vmLinux 'Microsoft.Compute/virtualMachines@2024-11-01' = if (!isWindows) {
  name: vmName
  location: location
  tags: tags
  properties: {
    hardwareProfile: {
      vmSize: vmSize
    }
    virtualMachineScaleSet: {
      id: vmss.id
    }
    storageProfile: {
      imageReference: imageReference
      osDisk: {
        createOption: 'FromImage'
        diskSizeGB: osDiskSizeGB
        managedDisk: {
          storageAccountType: osDiskType
        }
        deleteOption: 'Delete'
      }
    }
    osProfile: {
      computerName: vmName
      adminUsername: adminUsername
      linuxConfiguration: {
        disablePasswordAuthentication: true
        ssh: {
          publicKeys: [
            {
              path: '/home/${adminUsername}/.ssh/authorized_keys'
              keyData: sshPublicKey
            }
          ]
        }
        provisionVMAgent: true
        patchSettings: {
          patchMode: 'ImageDefault'
        }
      }
      customData: linuxCloudInitBase64
    }
    networkProfile: {
      networkInterfaces: [
        {
          id: nic.id
          properties: {
            primary: true
            deleteOption: 'Delete'
          }
        }
      ]
    }
    securityProfile: {
      securityType: 'TrustedLaunch'
      encryptionAtHost: true
      uefiSettings: {
        secureBootEnabled: true
        vTpmEnabled: true
      }
    }
    diagnosticsProfile: {
      bootDiagnostics: {
        enabled: true
      }
    }
  }
}

resource vmWindows 'Microsoft.Compute/virtualMachines@2024-11-01' = if (isWindows) {
  name: vmName
  location: location
  tags: tags
  properties: {
    hardwareProfile: {
      vmSize: vmSize
    }
    virtualMachineScaleSet: {
      id: vmss.id
    }
    storageProfile: {
      imageReference: imageReference
      osDisk: {
        createOption: 'FromImage'
        diskSizeGB: osDiskSizeGB
        managedDisk: {
          storageAccountType: osDiskType
        }
        deleteOption: 'Delete'
      }
    }
    osProfile: {
      computerName: vmName
      adminUsername: adminUsername
      adminPassword: windowsAdminPassword
      windowsConfiguration: {
        provisionVMAgent: true
        enableAutomaticUpdates: windowsAutomaticUpdates
        patchSettings: windowsPatchSettings
      }
    }
    networkProfile: {
      networkInterfaces: [
        {
          id: nic.id
          properties: {
            primary: true
            deleteOption: 'Delete'
          }
        }
      ]
    }
    securityProfile: {
      securityType: 'TrustedLaunch'
      encryptionAtHost: true
      uefiSettings: {
        secureBootEnabled: true
        vTpmEnabled: true
      }
    }
    diagnosticsProfile: {
      bootDiagnostics: {
        enabled: true
      }
    }
  }
}

// Windows first-boot via VM run command. We deliberately use runCommands (the
// modern Microsoft.Compute/virtualMachines/runCommands resource) rather than the
// legacy CustomScriptExtension because:
//   - runCommands.properties.source.script accepts the full script body as a
//     plain string (no UTF-16-LE + base64 + 32 KiB command-line gymnastics).
//   - It exposes a first-class `parameters` collection so the SSH public key
//     can be passed as a named PowerShell parameter without string interpolation.
//   - Failures are surfaced into the deployment via treatFailureAsDeploymentFailure.
//
// First-boot is intentionally one-shot per VM, and there is deliberately no
// knob to re-run it in place. This mirrors Linux: the Linux first-boot payload
// (cloud-init customData) can only execute at VM creation and cannot be re-run
// on an existing VM, so we keep Windows symmetric rather than offering an
// in-place re-run that only one OS could honor. The run command has a fixed
// name, so once it has run ARM treats every subsequent redeploy as a no-op. To
// apply updated first-boot config, run teardown.ps1 without -Purge and then
// deploy.ps1. The scripts recreate the environment while preserving credentials
// through Key Vault soft-delete recovery.
resource runCommandWindows 'Microsoft.Compute/virtualMachines/runCommands@2024-11-01' = if (isWindows) {
  parent: vmWindows
  name: 'install-apps'
  location: location
  tags: tags
  properties: {
    source: {
      script: windowsFirstBootScript
    }
    parameters: [
      {
        name: 'SshPublicKey'
        value: sshPublicKey
      }
    ]
    asyncExecution: false
    timeoutInSeconds: 3600
    treatFailureAsDeploymentFailure: true
  }
}

output vmId string = isWindows ? vmWindows.id : vmLinux.id
output vmName string = vmName
output vmssId string = vmss.id
output privateIp string = nic.properties.ipConfigurations[0].properties.privateIPAddress
