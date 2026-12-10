// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// VNet + subnets + NSG + NAT Gateway + Bastion (Standard SKU) with native
// client and tunneling.

@description('Name prefix used for network resources (vnet, nsg, bastion, etc).')
param namePrefix string

@description('Azure region for all networking resources.')
param location string

@description('Address space for the load-test VNet.')
param vnetAddressPrefix string = '10.20.0.0/16'

@description('Subnet for AzureBastion. Must be exactly named AzureBastionSubnet and at least /26.')
param bastionSubnetPrefix string = '10.20.0.0/26'

@description('Subnet for the load test VM NICs.')
param loadTestSubnetPrefix string = '10.20.1.0/24'

@description('Resource tags to apply.')
param tags object = {}

// NSG for the load test subnet. Intra-VNet traffic (Bastion->VM SSH/RDP and
// VM<->VM load traffic on arbitrary ports) is permitted by Azure's built-in
// default `AllowVnetInBound` rule, so the only explicit rule we add is an
// Internet-inbound deny as defense-in-depth on top of the platform default
// `DenyAllInBound`.
resource nsg 'Microsoft.Network/networkSecurityGroups@2024-05-01' = {
  name: '${namePrefix}-nsg'
  location: location
  tags: tags
  properties: {
    securityRules: [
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

// NAT Gateway public IP. Provides explicit outbound (egress) for the load-test
// subnet so the subnet does not depend on implicit default outbound access.
resource natGatewayPip 'Microsoft.Network/publicIPAddresses@2024-05-01' = {
  name: '${namePrefix}-nat-pip'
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
  }
}

// NAT Gateway for the load-test subnet. Non-zonal (regional) — minimum
// redundancy is sufficient for a throwaway load-test environment. SNAT ports
// are allocated on demand, which the LB-outbound alternative cannot match.
resource natGateway 'Microsoft.Network/natGateways@2024-05-01' = {
  name: '${namePrefix}-nat'
  location: location
  tags: tags
  sku: {
    name: 'Standard'
  }
  properties: {
    idleTimeoutInMinutes: 4
    publicIpAddresses: [
      {
        id: natGatewayPip.id
      }
    ]
  }
}

resource vnet 'Microsoft.Network/virtualNetworks@2024-05-01' = {
  name: '${namePrefix}-vnet'
  location: location
  tags: tags
  properties: {
    addressSpace: {
      addressPrefixes: [vnetAddressPrefix]
    }
    subnets: [
      {
        // Name is fixed by Azure Bastion.
        name: 'AzureBastionSubnet'
        properties: {
          addressPrefix: bastionSubnetPrefix
          // Bastion egresses via its own public IP; it does not use subnet
          // default outbound, so disabling it is safe (SFI-NS2.6.1).
          defaultOutboundAccess: false
        }
      }
      {
        name: 'loadtest-subnet'
        properties: {
          addressPrefix: loadTestSubnetPrefix
          // Explicit egress is provided by the NAT Gateway; no reliance on the
          // (being-retired) implicit default outbound access (SFI-NS2.6.1).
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

// Bastion Public IP. Standard SKU is required by Bastion Standard tier.
resource bastionPip 'Microsoft.Network/publicIPAddresses@2024-05-01' = {
  name: '${namePrefix}-bastion-pip'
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
  }
}

// Bastion Standard tier. Tunneling enables `az network bastion tunnel` (native client
// RDP/SSH). enableShareableLink and enableIpConnect intentionally OFF — we only want
// authenticated Azure AD users with VM Reader to connect.
resource bastion 'Microsoft.Network/bastionHosts@2024-05-01' = {
  name: '${namePrefix}-bastion'
  location: location
  tags: tags
  sku: {
    name: 'Standard'
  }
  properties: {
    enableTunneling: true
    enableFileCopy: true
    enableShareableLink: false
    enableIpConnect: false
    enableKerberos: false
    // Default scale unit count (2). Sufficient for a single operator at a time.
    scaleUnits: 2
    ipConfigurations: [
      {
        name: 'IpConf'
        properties: {
          subnet: {
            id: '${vnet.id}/subnets/AzureBastionSubnet'
          }
          publicIPAddress: {
            id: bastionPip.id
          }
        }
      }
    ]
  }
}

output vnetId string = vnet.id
output loadTestSubnetId string = '${vnet.id}/subnets/loadtest-subnet'
output bastionId string = bastion.id
output bastionName string = bastion.name
output bastionPipId string = bastionPip.id
