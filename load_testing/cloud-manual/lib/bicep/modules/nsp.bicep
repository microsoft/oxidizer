// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Azure Network Security Perimeter (NSP) protecting the load-test Key Vault.
//
// Original user requirement was "NSP on the Bastion", but Azure Bastion is not
// on the list of NSP-associable resource types (the supported list is Key
// Vault, Storage, Cosmos DB, SQL, Service Bus, Event Hubs, App Configuration,
// Search, Monitor, Action Group, MS Graph, Redis, App Insights, Resource Graph,
// Sphere — see https://learn.microsoft.com/azure/private-link/network-security-perimeter-concepts).
// The KV is the natural alternative target: it holds the oxuser secrets, is the
// only data-plane resource in the environment, and is one of the most-tested
// NSP-supported types.
//
// Access pattern this perimeter is sized for:
//   - Operators run `deploy.ps1`
//     and `Get-Credentials.ps1` from their workstations over the public
//     internet from any source IP.
//   - VMs do NOT call the KV at runtime — secrets are injected at provisioning
//     time via Bicep params. No in-perimeter / private-endpoint scenarios.
//   - KV has no diagnostic settings, so no outbound rules are required.
//
// NSP only supports two inbound rule types for public traffic: IP-based
// (addressPrefixes / serviceTags) and subscription-based. The subscription
// rule was tried initially and rejected interactive AAD users with
// `ForbiddenByNsp` even though the operator held Owner on the load-test sub —
// per Microsoft, that rule only matches managed identities of resources in
// the listed subscription, not interactive user tokens. Since operators have
// no deterministic source IP either (work-from-anywhere), the only practical
// inbound rule is `addressPrefixes: ['0.0.0.0/0']`. The KV's AAD RBAC remains
// the actual identity gate; the NSP exists for compliance posture and the
// outbound data-exfiltration guarantee (no outbound rule = no public egress).

@description('Name prefix for NSP resources.')
param namePrefix string

@description('Azure region.')
param location string

@description('Resource ID of the Key Vault to associate to the perimeter.')
param keyVaultId string

@description('Resource tags.')
param tags object = {}

resource nsp 'Microsoft.Network/networkSecurityPerimeters@2024-06-01-preview' = {
  name: '${namePrefix}-nsp'
  location: location
  tags: tags
  properties: {}
}

// Single profile. Inbound allows any public source IP; KV RBAC remains the
// identity gate. See top-of-file comment for the rationale.
resource profile 'Microsoft.Network/networkSecurityPerimeters/profiles@2024-06-01-preview' = {
  parent: nsp
  name: 'default'
}

resource inboundPublic 'Microsoft.Network/networkSecurityPerimeters/profiles/accessRules@2024-06-01-preview' = {
  parent: profile
  name: 'allow-inbound-public'
  location: location
  properties: {
    direction: 'Inbound'
    addressPrefixes: [
      '0.0.0.0/0'
    ]
  }
}

resource kvAssoc 'Microsoft.Network/networkSecurityPerimeters/resourceAssociations@2024-06-01-preview' = {
  parent: nsp
  name: 'kv-assoc'
  location: location
  properties: {
    privateLinkResource: {
      id: keyVaultId
    }
    profile: {
      id: profile.id
    }
    accessMode: 'Enforced'
  }
}

output nspId string = nsp.id
output nspName string = nsp.name
