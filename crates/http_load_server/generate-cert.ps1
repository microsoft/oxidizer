# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

<# Generate a cross-platform self-signed dev TLS certificate and unencrypted PKCS#8 key. #>
#!/usr/bin/pwsh

#Requires -Version 7.6

param(
  [string[]]$DnsName = @('localhost'),
  [int]$Days = 365,
  [string]$OutDir = '.',
  [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Create the output folder once so both PEM writes use the same destination.
$null = New-Item -ItemType Directory -Path $OutDir -Force

$certPem = Join-Path $OutDir 'cert.pem'
$keyPem = Join-Path $OutDir 'key.pem'
if (-not $Force) {
  foreach ($path in $certPem, $keyPem) {
    if (Test-Path -LiteralPath $path) {
      throw "File exists: $path (use -Force)"
    }
  }
}

# This established size supports the local TLS consumers while avoiding
# unnecessarily large keys for development certificates.
$rsa = [System.Security.Cryptography.RSA]::Create(2048)
try {
  $commonName = ($DnsName | Select-Object -First 1)
  if ([string]::IsNullOrWhiteSpace($commonName)) {
    throw 'DnsName must contain at least one non-empty name.'
  }

  $request = [System.Security.Cryptography.X509Certificates.CertificateRequest]::new(
    "CN=$commonName",
    $rsa,
    [System.Security.Cryptography.HashAlgorithmName]::SHA256,
    [System.Security.Cryptography.RSASignaturePadding]::Pkcs1
  )

  $keyUsage = [System.Security.Cryptography.X509Certificates.X509KeyUsageExtension]::new(
    [System.Security.Cryptography.X509Certificates.X509KeyUsageFlags]::DigitalSignature,
    $false
  )
  $request.CertificateExtensions.Add($keyUsage)

  $serverAuthentication = [System.Security.Cryptography.OidCollection]::new()
  $null = $serverAuthentication.Add(
    [System.Security.Cryptography.Oid]::new('1.3.6.1.5.5.7.3.1')
  )
  $request.CertificateExtensions.Add(
    [System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new(
      $serverAuthentication,
      $false
    )
  )

  $subjectAlternativeNames =
    [System.Security.Cryptography.X509Certificates.SubjectAlternativeNameBuilder]::new()
  $allDnsNames = @($DnsName + @('localhost')) | Select-Object -Unique
  foreach ($name in $allDnsNames) {
    if (-not [string]::IsNullOrWhiteSpace($name)) {
      $subjectAlternativeNames.AddDnsName($name)
    }
  }
  $subjectAlternativeNames.AddIpAddress([System.Net.IPAddress]::Parse('127.0.0.1'))
  $subjectAlternativeNames.AddIpAddress([System.Net.IPAddress]::Parse('::1'))
  $request.CertificateExtensions.Add($subjectAlternativeNames.Build())

  # Backdating avoids a small host-clock skew during a local TLS handshake.
  $notBefore = [DateTimeOffset]::UtcNow.AddMinutes(-5)
  $certificate = $request.CreateSelfSigned($notBefore, $notBefore.AddDays($Days))
  try {
    Set-Content -LiteralPath $certPem -Value $certificate.ExportCertificatePem() -Encoding ascii -NoNewline
    Set-Content -LiteralPath $keyPem -Value $rsa.ExportPkcs8PrivateKeyPem() -Encoding ascii -NoNewline
  }
  finally {
    $certificate.Dispose()
  }
}
finally {
  $rsa.Dispose()
}

Write-Host "Created:"
Write-Host "  $certPem  (certificate)"
Write-Host "  $keyPem   (private key, PKCS#8, unencrypted)"
Write-Host "DNS: $($allDnsNames -join ', ') | IP: 127.0.0.1, ::1"
