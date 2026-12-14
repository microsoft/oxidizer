// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

targetScope = 'resourceGroup'

@description('Azure region for the load test environment.')
param location string = resourceGroup().location

@description('Lowercase resource name prefix. Use letters and digits.')
@minLength(3)
@maxLength(12)
param prefix string = 'oxload'

@description('Unique identifier for this load test environment.')
param runId string = uniqueString(resourceGroup().id, deployment().name)

@description('UTC creation time written to resource tags.')
param createdUtc string

@description('UTC expiry time written to resource tags.')
param expiresUtc string

@description('Owner written to resource tags.')
param owner string

@description('VM processor architecture.')
@allowed([
  'x64'
  'arm64'
])
param architecture string = 'x64'

@description('Server VM SKU. An empty value selects the architecture default.')
param serverVmSize string = ''

@description('Client VM SKU. An empty value selects the architecture default.')
param clientVmSize string = ''

@description('Whether VM network interfaces use accelerated networking.')
param enableAcceleratedNetworking bool = true

@description('Daily UTC shutdown time in HHmm format.')
param autoShutdownTimeUtc string = '2359'

@description('Minutes after boot before guest operating systems power off.')
@minValue(5)
param autoPoweroffMinutes int = 240

@description('Linux administrator account name.')
param adminUsername string = 'oxload'

@description('OpenSSH public key for the private VM administrator account.')
@secure()
param sshPublicKey string

var tags = {
  Environment: 'NonProd'
  Purpose: 'AutomatedLoadTest'
  ManagedBy: 'oxidizer-cloud-load-test'
  RunId: runId
  CreatedUtc: createdUtc
  ExpiresUtc: expiresUtc
  Owner: owner
}
var cleanPrefix = replace(toLower(prefix), '-', '')
var storageAccountName = take('${cleanPrefix}${uniqueString(resourceGroup().id, runId)}', 24)
var serverVmName = 'vm-server'
var clientVmName = 'vm-client'
var selectedServerVmSize = empty(serverVmSize) ? (architecture == 'arm64' ? 'Standard_D8ps_v6' : 'Standard_D8s_v5') : serverVmSize
var selectedClientVmSize = empty(clientVmSize) ? (architecture == 'arm64' ? 'Standard_D8ps_v6' : 'Standard_D8s_v5') : clientVmSize
var benchmarkVms = [
  {
    name: serverVmName
    vmSize: selectedServerVmSize
  }
  {
    name: clientVmName
    vmSize: selectedClientVmSize
  }
]
var imageReference = architecture == 'arm64' ? {
  publisher: 'Canonical'
  offer: 'ubuntu-24_04-lts'
  sku: 'server-arm64'
  version: 'latest'
} : {
  publisher: 'Canonical'
  offer: 'ubuntu-24_04-lts'
  sku: 'server'
  version: 'latest'
}
var blobContributorRoleId = subscriptionResourceId(
  'Microsoft.Authorization/roleDefinitions',
  'ba92f5b4-2d11-453d-a403-e96b0029c9fe'
)
var cloudInitTemplate = loadTextContent('cloud-init.yaml')
var cloudInitWithPoweroff = replace(cloudInitTemplate, '__AUTO_POWEROFF_MINUTES__', string(autoPoweroffMinutes))
var renderedCloudInit = replace(
  cloudInitWithPoweroff,
  '__BLOB_HELPER_BASE64__',
  base64(loadTextContent('guest/blob-helper.sh'))
)

resource nsg 'Microsoft.Network/networkSecurityGroups@2024-05-01' = {
  name: '${prefix}-nsg'
  location: location
  tags: tags
  properties: {
    securityRules: [
      {
        name: 'AllowVnetInbound'
        properties: {
          priority: 100
          direction: 'Inbound'
          access: 'Allow'
          protocol: '*'
          sourceAddressPrefix: 'VirtualNetwork'
          sourcePortRange: '*'
          destinationAddressPrefix: 'VirtualNetwork'
          destinationPortRange: '*'
        }
      }
      {
        name: 'DenyInternetInbound'
        properties: {
          priority: 4000
          direction: 'Inbound'
          access: 'Deny'
          protocol: '*'
          sourceAddressPrefix: 'Internet'
          sourcePortRange: '*'
          destinationAddressPrefix: '*'
          destinationPortRange: '*'
        }
      }
    ]
  }
}

resource natPublicIp 'Microsoft.Network/publicIPAddresses@2024-05-01' = {
  name: '${prefix}-nat-pip'
  location: location
  tags: tags
  sku: {
    name: 'Standard'
    tier: 'Regional'
  }
  properties: {
    publicIPAllocationMethod: 'Static'
    publicIPAddressVersion: 'IPv4'
    idleTimeoutInMinutes: 4
    ipTags: [
      {
        ipTagType: 'FirstPartyUsage'
        tag: '/NonProd'
      }
    ]
  }
}

resource natGateway 'Microsoft.Network/natGateways@2024-05-01' = {
  name: '${prefix}-nat'
  location: location
  tags: tags
  sku: {
    name: 'Standard'
  }
  properties: {
    idleTimeoutInMinutes: 4
    publicIpAddresses: [
      {
        id: natPublicIp.id
      }
    ]
  }
}

resource virtualNetwork 'Microsoft.Network/virtualNetworks@2024-05-01' = {
  name: '${prefix}-vnet'
  location: location
  tags: tags
  properties: {
    addressSpace: {
      addressPrefixes: [
        '10.30.0.0/16'
      ]
    }
    subnets: [
      {
        name: 'private-subnet'
        properties: {
          addressPrefix: '10.30.1.0/24'
          defaultOutboundAccess: false
          natGateway: {
            id: natGateway.id
          }
          networkSecurityGroup: {
            id: nsg.id
          }
        }
      }
    ]
  }
}

resource storage 'Microsoft.Storage/storageAccounts@2023-05-01' = {
  name: storageAccountName
  location: location
  tags: tags
  kind: 'StorageV2'
  sku: {
    name: 'Standard_LRS'
  }
  properties: {
    accessTier: 'Hot'
    allowBlobPublicAccess: false
    allowSharedKeyAccess: false
    minimumTlsVersion: 'TLS1_2'
    // The operator transfers artifacts and results over the internet with Azure AD RBAC; private networking would require VPN or bastion connectivity.
    publicNetworkAccess: 'Enabled'
    supportsHttpsTrafficOnly: true
  }
}

resource artifactsContainer 'Microsoft.Storage/storageAccounts/blobServices/containers@2023-05-01' = {
  name: '${storage.name}/default/artifacts'
  properties: {
    publicAccess: 'None'
  }
}

resource resultsContainer 'Microsoft.Storage/storageAccounts/blobServices/containers@2023-05-01' = {
  name: '${storage.name}/default/results'
  properties: {
    publicAccess: 'None'
  }
}

resource vmNics 'Microsoft.Network/networkInterfaces@2024-05-01' = [for vm in benchmarkVms: {
  name: '${vm.name}-nic'
  location: location
  tags: tags
  properties: {
    enableAcceleratedNetworking: enableAcceleratedNetworking
    ipConfigurations: [
      {
        name: 'ipconfig1'
        properties: {
          privateIPAllocationMethod: 'Dynamic'
          privateIPAddressVersion: 'IPv4'
          subnet: {
            id: '${virtualNetwork.id}/subnets/private-subnet'
          }
        }
      }
    ]
  }
}]

resource vms 'Microsoft.Compute/virtualMachines@2024-11-01' = [for (vm, index) in benchmarkVms: {
  name: vm.name
  location: location
  tags: tags
  identity: {
    type: 'SystemAssigned'
  }
  properties: {
    hardwareProfile: {
      vmSize: vm.vmSize
    }
    storageProfile: {
      imageReference: imageReference
      // Premium managed storage with read-write caching supplies fast, consistent OS and build I/O, and the larger disk leaves headroom for Rust builds on these short-lived VMs.
      osDisk: {
        createOption: 'FromImage'
        caching: 'ReadWrite'
        diskSizeGB: 128
        managedDisk: {
          storageAccountType: 'Premium_LRS'
        }
        deleteOption: 'Delete'
      }
    }
    osProfile: {
      computerName: vm.name
      adminUsername: adminUsername
      customData: base64(renderedCloudInit)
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
    }
    networkProfile: {
      networkInterfaces: [
        {
          id: vmNics[index].id
          properties: {
            primary: true
            deleteOption: 'Delete'
          }
        }
      ]
    }
    securityProfile: {
      securityType: 'TrustedLaunch'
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
}]

resource blobContributors 'Microsoft.Authorization/roleAssignments@2022-04-01' = [for (vm, index) in benchmarkVms: {
  name: guid(resourceGroup().id, storage.id, vms[index].id, runId, blobContributorRoleId)
  scope: storage
  properties: {
    principalId: vms[index].identity.principalId
    principalType: 'ServicePrincipal'
    roleDefinitionId: blobContributorRoleId
  }
}]

resource autoShutdowns 'Microsoft.DevTestLab/schedules@2018-09-15' = [for (vm, index) in benchmarkVms: {
  name: 'shutdown-computevm-${vm.name}'
  location: location
  tags: tags
  properties: {
    status: 'Enabled'
    taskType: 'ComputeVmShutdownTask'
    dailyRecurrence: {
      time: autoShutdownTimeUtc
    }
    timeZoneId: 'UTC'
    targetResourceId: vms[index].id
  }
}]

output storageAccountName string = storage.name
output serverVmName string = vms[0].name
output clientVmName string = vms[1].name
output serverPrivateIp string = vmNics[0].properties.ipConfigurations[0].properties.privateIPAddress
output clientPrivateIp string = vmNics[1].properties.ipConfigurations[0].properties.privateIPAddress
output artifactsContainer string = 'artifacts'
output resultsContainer string = 'results'
