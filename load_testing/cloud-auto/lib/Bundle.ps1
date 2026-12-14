# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Creates a content-addressed Linux load test archive for both guest VMs.
function New-CloudLoadTestBundle {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
        [string]$WslDistribution,
        [string[]]$Components,
        [switch]$SkipBuild
    )

    $cloudRoot = Split-Path -Parent $PSScriptRoot
    $loadTestingRoot = Split-Path -Parent $cloudRoot
    $buildScript = Join-Path $loadTestingRoot 'build.ps1'
    $stagingDirectory = Join-Path ([IO.Path]::GetTempPath()) ("ox-cloud-bundle-" + [Guid]::NewGuid().ToString('N'))
    $archivePath = Join-Path ([IO.Path]::GetTempPath()) ("bundle-" + [Guid]::NewGuid().ToString('N') + '.tar.gz')

    try {
        if (-not $SkipBuild) {
            $buildArguments = @{
                Platform = "linux-$Architecture"
            }
            if ($WslDistribution) {
                $buildArguments.WslDistribution = $WslDistribution
            }
            if ($Components) {
                $buildArguments.Components = $Components
            }
            & $buildScript @buildArguments | Out-Host
        }

        [void](New-Item -ItemType Directory -Path $stagingDirectory -Force)
        $binarySource = Join-Path (Join-Path $loadTestingRoot 'bin') $Architecture
        if (-not (Test-Path -LiteralPath $binarySource -PathType Container)) {
            throw "Built binaries are missing for '$Architecture': $binarySource"
        }

        $binaryDestination = Join-Path (Join-Path $stagingDirectory 'bin') $Architecture
        [void](New-Item -ItemType Directory -Path $binaryDestination -Force)
        Copy-Item -Path (Join-Path $binarySource '*') -Destination $binaryDestination -Recurse -Force
        foreach ($file in @('client.ps1', 'server.ps1')) {
            Copy-Item -LiteralPath (Join-Path $loadTestingRoot $file) `
                -Destination $stagingDirectory -Force
        }
        foreach ($directory in @('lib', 'test_data')) {
            Copy-Item -LiteralPath (Join-Path $loadTestingRoot $directory) `
                -Destination $stagingDirectory -Recurse -Force
        }

        $tar = @(Get-Command 'tar' -CommandType Application -ErrorAction Stop)[0].Source
        & $tar -czf $archivePath -C $stagingDirectory .
        $sha256 = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
        $namedArchivePath = Join-Path ([IO.Path]::GetTempPath()) "bundle-$sha256.tar.gz"
        Move-Item -LiteralPath $archivePath -Destination $namedArchivePath -Force

        [pscustomobject]@{
            Path         = $namedArchivePath
            BlobName     = [IO.Path]::GetFileName($namedArchivePath)
            Sha256       = $sha256
            Architecture = $Architecture
        }
    }
    finally {
        Remove-Item -LiteralPath $stagingDirectory -Recurse -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $archivePath -Force -ErrorAction SilentlyContinue
    }
}

# Runs Git without a native argument length limit and preserves NUL-delimited paths.
function Invoke-CloudGit {
        [CmdletBinding()]
        param(
            [Parameter(Mandatory)][string]$WorkingDirectory,
            [Parameter(Mandatory)][string[]]$Arguments
        )

        $git = @(Get-Command 'git' -CommandType Application -ErrorAction Stop)[0].Source
        $startInfo = [Diagnostics.ProcessStartInfo]::new()
        $startInfo.FileName = $git
        $startInfo.WorkingDirectory = $WorkingDirectory
        $startInfo.UseShellExecute = $false
        $startInfo.RedirectStandardOutput = $true
        $startInfo.RedirectStandardError = $true
        $startInfo.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
        $startInfo.StandardErrorEncoding = [Text.UTF8Encoding]::new($false)
        foreach ($argument in $Arguments) {
            $startInfo.ArgumentList.Add($argument)
        }

        $process = [Diagnostics.Process]::new()
        $process.StartInfo = $startInfo
        if (-not $process.Start()) {
            throw 'Git did not start.'
        }

        $outputTask = $process.StandardOutput.ReadToEndAsync()
        $errorTask = $process.StandardError.ReadToEndAsync()
        $process.WaitForExit()
        $output = $outputTask.GetAwaiter().GetResult()
        $errorOutput = $errorTask.GetAwaiter().GetResult()
        $exitCode = $process.ExitCode
        $process.Dispose()
        if ($exitCode -ne 0) {
            throw "Git failed with exit code ${exitCode}: $errorOutput"
        }

        $output
}

# Creates a content-addressed source archive from the current working tree for a VM build.
function New-CloudSourceArchive {
        [CmdletBinding()]
        param(
            [ValidateSet('x64', 'arm64')]
            [string]$DotnetArchitecture
        )

        $cloudRoot = Split-Path -Parent $PSScriptRoot
        $repositoryRoot = (
            Invoke-CloudGit -WorkingDirectory $cloudRoot -Arguments @(
                'rev-parse', '--show-toplevel'
            )
        ).Trim().Replace('\', '/')
        $excludedPrefixes = @(
            '.git/',
            'target/',
            'load_testing/bin/',
            'load_testing/results/',
            'load_testing/cloud-auto/.state/'
        )
        $paths = @(
            (
                Invoke-CloudGit -WorkingDirectory $repositoryRoot -Arguments @(
                    '-c', 'core.quotepath=false',
                    'ls-files',
                    '-co',
                    '--exclude-standard',
                    '-z'
                )
            ).Split([char]0, [StringSplitOptions]::RemoveEmptyEntries) |
                ForEach-Object { $_.Replace('\', '/') } |
                Where-Object {
                    $path = $_
                    -not ($excludedPrefixes | Where-Object { $path.StartsWith($_, [StringComparison]::OrdinalIgnoreCase) })
                } |
                Where-Object {
                    Test-Path -LiteralPath (Join-Path $repositoryRoot $_) -PathType Leaf
                }
        )

        if ($DotnetArchitecture) {
            $dotnetBinRoot = Join-Path $repositoryRoot "load_testing\bin\$DotnetArchitecture"
            if (-not (Test-Path -LiteralPath $dotnetBinRoot -PathType Container)) {
                throw "The locally published .NET payload is missing: $dotnetBinRoot"
            }
            $paths += @(
                Get-ChildItem -LiteralPath $dotnetBinRoot -File -Recurse |
                    ForEach-Object {
                        $relative = [IO.Path]::GetRelativePath($repositoryRoot, $_.FullName)
                        $relative.Replace('\', '/')
                    }
            )
        }

        foreach ($path in $paths) {
            if (
                $path.Contains("`r") -or
                $path.Contains("`n") -or
                $path.StartsWith('-', [StringComparison]::Ordinal)
            ) {
                throw "Source path '$path' cannot be represented safely in the archive file list."
            }
        }

        $uniquePaths = [Collections.Generic.HashSet[string]]::new(
            [StringComparer]::Ordinal
        )
        foreach ($path in $paths) {
            [void]$uniquePaths.Add($path)
        }
        $paths = [string[]]::new($uniquePaths.Count)
        $uniquePaths.CopyTo($paths)
        [Array]::Sort($paths, [StringComparer]::Ordinal)
        if ($paths.Count -eq 0) {
            throw 'Git did not report any files for the remote build source archive.'
        }

        $temporaryDirectory = Join-Path ([IO.Path]::GetTempPath()) (
            'ox-cloud-source-' + [Guid]::NewGuid().ToString('N')
        )
        $archivePath = Join-Path $temporaryDirectory 'source.tar.gz'
        $fileListPath = Join-Path $temporaryDirectory 'source-files.txt'
        try {
            [void](New-Item -ItemType Directory -Path $temporaryDirectory -Force)
            $fileList = ($paths -join "`0") + "`0"
            [IO.File]::WriteAllBytes(
                $fileListPath,
                [Text.UTF8Encoding]::new($false).GetBytes($fileList)
            )

            $tar = @(Get-Command 'tar' -CommandType Application -ErrorAction Stop)[0].Source
            & $tar --null -czf $archivePath -C $repositoryRoot -T $fileListPath
            $sha256 = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
            $namedArchivePath = Join-Path $temporaryDirectory "source-$sha256.tar.gz"
            Move-Item -LiteralPath $archivePath -Destination $namedArchivePath -Force

            [pscustomobject]@{
                Path     = $namedArchivePath
                BlobName = [IO.Path]::GetFileName($namedArchivePath)
                Sha256   = $sha256
            }
        }
        catch {
            Remove-Item -LiteralPath $temporaryDirectory -Recurse -Force -ErrorAction SilentlyContinue
            throw
        }
        finally {
            Remove-Item -LiteralPath $archivePath -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath $fileListPath -Force -ErrorAction SilentlyContinue
        }
}
