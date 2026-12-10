// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Key Vault for storing the oxuser Windows password and SSH private/public keys.
// RBAC mode. A single role assignment grants the operators group read+write on secrets,
// covering both the deployer (during deploy.ps1) and operators (running Connect-Vm.ps1).

@description('The name of the Key Vault (must be globally unique across Azure).')
param keyVaultName string

@description('Azure region for the Key Vault.')
param location string

@description('Object ID of the Azure AD group that should have Key Vault Secrets Officer on this vault.')
param operatorsGroupObjectId string

@description('Tenant ID. Defaults to the deployment tenant.')
param tenantId string = subscription().tenantId

@description('Resource tags to apply.')
param tags object = {}

resource vault 'Microsoft.KeyVault/vaults@2023-07-01' = {
  name: keyVaultName
  location: location
  tags: tags
  properties: {
    tenantId: tenantId
    sku: {
      family: 'A'
      name: 'standard'
    }
    enableRbacAuthorization: true
    enableSoftDelete: true
    // Purge protection deliberately disabled: tear-down/rebuild cycles are part of
    // the load-test workflow. Soft-delete still guards accidental deletes for 90 days.
    softDeleteRetentionInDays: 90
    enablePurgeProtection: null
    publicNetworkAccess: 'Enabled'
    networkAcls: {
      bypass: 'AzureServices'
      defaultAction: 'Allow'
    }
  }
}

// Built-in role: Key Vault Secrets Officer (manage secrets but not certificates/keys).
// Reference: https://learn.microsoft.com/azure/role-based-access-control/built-in-roles#key-vault-secrets-officer
var keyVaultSecretsOfficerRoleId = 'b86a8fe4-44ce-4948-aee5-eccb2c155cd7'

resource secretsOfficer 'Microsoft.Authorization/roleAssignments@2022-04-01' = {
  // GUID derived from (scope, principal, role) so re-runs converge on the same assignment.
  name: guid(vault.id, operatorsGroupObjectId, keyVaultSecretsOfficerRoleId)
  scope: vault
  properties: {
    principalId: operatorsGroupObjectId
    principalType: 'Group'
    roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', keyVaultSecretsOfficerRoleId)
  }
}

output keyVaultId string = vault.id
output keyVaultName string = vault.name
output keyVaultUri string = vault.properties.vaultUri
