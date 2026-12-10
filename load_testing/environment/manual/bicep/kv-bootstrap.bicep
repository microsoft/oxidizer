// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Phase 1 of the deployment: creates the Key Vault and the role assignment so that
// deploy.ps1 can write the oxuser secrets before phase 2 (main.bicep) needs them.
// Kept deliberately tiny so the role-assignment propagation wait is short.

targetScope = 'resourceGroup'

@description('Globally-unique Key Vault name.')
param keyVaultName string

@description('Azure region.')
param location string = resourceGroup().location

@description('Object ID of the operators Azure AD group.')
param operatorsGroupObjectId string

@description('Resource tags.')
param tags object = {}

module keyvaultModule 'modules/keyvault.bicep' = {
  name: 'keyvault'
  params: {
    keyVaultName: keyVaultName
    location: location
    operatorsGroupObjectId: operatorsGroupObjectId
    tags: tags
  }
}

output keyVaultName string = keyvaultModule.outputs.keyVaultName
output keyVaultId string = keyvaultModule.outputs.keyVaultId
output keyVaultUri string = keyvaultModule.outputs.keyVaultUri
