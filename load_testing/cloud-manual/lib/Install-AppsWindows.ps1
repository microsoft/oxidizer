# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

<#
.SYNOPSIS
    First-boot installer for HTTP load test Windows VMs.

.DESCRIPTION
    Runs as the `install-apps` Managed Run Command on Windows Server VMs when
    they are created. Re-running the installer manually is safe, but Azure does
    not rerun the fixed-name command during a normal redeploy. To apply changed
    bootstrap content, tear down the environment without -Purge and deploy it
    again.

    Performs:
      - OpenSSH Server install + service start + firewall rule + key-only auth
        with special handling for the 'oxuser' administrator account
        (administrators_authorized_keys is a separate file from per-user keys).
      - oxuser local account: PasswordNeverExpires + default shell = pwsh.
      - display/sleep/auto-lock disabled so RDP sessions stay awake.
      - PowerShell 7.6 install (silent MSI).
      - .NET SDK install (dotnet-install.ps1, channel 10.0 to match the net10.0
        load-test projects, whose framework-dependent binaries run on this runtime).
      - Visual Studio Build Tools 2022 (silent, only the bits Rust needs: MSVC v143
        toolset + Windows 11 SDK).
      - 7-Zip (latest stable, machine-wide).
      - rustup + stable + nightly toolchains under the oxuser profile.
      - inbound Windows Firewall rules for load-test TCP and HTTP/3 UDP traffic.

.PARAMETER SshPublicKey
    The PEM-formatted OpenSSH public key that the deploy.ps1 generated for oxuser.

.NOTES
    Logs to C:\WindowsAzure\Logs\oxld-firstboot\install.log (Azure VM Agent log dir
    is preserved across boots). The runCommand's own stdout/stderr is additionally
    captured under
    C:\Packages\Plugins\Microsoft.CPlat.Core.RunCommandWindows\<version>\Status\.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$SshPublicKey
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference    = 'SilentlyContinue'
# NOTE: Azure's Windows runCommand executes this script under Windows PowerShell
# 5.1 because this bootstrap script installs PowerShell 7.6. PowerShell 7
# features such as $PSNativeCommandUseErrorActionPreference are unavailable in
# this one script. Native command failures are checked explicitly via
# $LASTEXITCODE below.
$LogDir  = 'C:\WindowsAzure\Logs\oxld-firstboot'
$LogPath = Join-Path $LogDir 'install.log'
$null = New-Item -ItemType Directory -Path $LogDir -Force

function Write-Log {
    param([string]$Message)
    $stamp = (Get-Date -Format 'o')
    "$stamp $Message" | Tee-Object -FilePath $LogPath -Append | Out-Host
}

function Invoke-Download {
    param(
        [Parameter(Mandatory = $true)] [string]$Uri,
        [Parameter(Mandatory = $true)] [string]$OutFile
    )
    Write-Log "Downloading $Uri -> $OutFile"
    Invoke-WebRequest -Uri $Uri -OutFile $OutFile -UseBasicParsing
}

function Invoke-RequiredNative {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [Parameter()][object[]]$ArgumentList = @()
    )

    & $FilePath @ArgumentList
    $exitCode = $LASTEXITCODE
    if ($exitCode -ne 0) {
        throw "$([IO.Path]::GetFileName($FilePath)) failed with exit code $exitCode."
    }
}

function Add-MachinePathEntry {
    param([Parameter(Mandatory = $true)][string]$Path)
    $current = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    if (($current -split ';') -notcontains $Path) {
        [Environment]::SetEnvironmentVariable('Path', "$current;$Path", 'Machine')
        $env:Path = "$env:Path;$Path"
        Write-Log "Added '$Path' to machine PATH"
    }
}

# Reads the installed shell version used by the idempotent bootstrap path.
function Get-InstalledPowerShellVersion {
    param([Parameter(Mandatory = $true)][string]$Path)
    if (-not (Test-Path $Path)) { return [version]'0.0' }
    $versionText = Invoke-RequiredNative -FilePath $Path -ArgumentList @(
        '-NoLogo', '-NoProfile', '-NonInteractive', '-Command',
        '$PSVersionTable.PSVersion.ToString()'
    )
    return [version]$versionText
}

try {
    Write-Log '=== oxld-firstboot starting ==='

    # --- 1. oxuser local account: password never expires + default shell = pwsh ----
    Write-Log 'Configuring oxuser local account'
    $oxuser = Get-LocalUser -Name 'oxuser' -ErrorAction Stop
    Set-LocalUser -SID $oxuser.SID -PasswordNeverExpires $true
    # Force the security baseline to honor 'never expires' even if the policy says otherwise.
    Invoke-RequiredNative -FilePath 'net.exe' -ArgumentList @('accounts', '/maxpwage:UNLIMITED') | Out-Null

    # Stop Server Manager auto-launching at logon (the "Do not start Server
    # Manager automatically at logon" checkbox). Set it machine-wide so it
    # applies to every account, and disable the logon scheduled task too.
    Write-Log 'Disabling Server Manager auto-launch at logon'
    New-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\ServerManager' -Name DoNotOpenServerManagerAtLogon -Value 1 -PropertyType DWord -Force | Out-Null
    Disable-ScheduledTask -TaskPath '\Microsoft\Windows\Server Manager\' -TaskName 'ServerManager' -ErrorAction SilentlyContinue | Out-Null

    # Keep interactive sessions awake: turn off the display power-off, sleep, and
    # auto-lock so a connected RDP session doesn't lock after ~10 minutes idle.
    Write-Log 'Disabling display power-off, sleep, and auto-lock'
    Invoke-RequiredNative -FilePath 'powercfg.exe' -ArgumentList @('/change', 'monitor-timeout-ac', '0') | Out-Null
    Invoke-RequiredNative -FilePath 'powercfg.exe' -ArgumentList @('/change', 'monitor-timeout-dc', '0') | Out-Null
    Invoke-RequiredNative -FilePath 'powercfg.exe' -ArgumentList @('/change', 'standby-timeout-ac', '0') | Out-Null
    Invoke-RequiredNative -FilePath 'powercfg.exe' -ArgumentList @('/change', 'standby-timeout-dc', '0') | Out-Null
    # Machine inactivity limit = 0 disables the policy-driven auto-lock for every account.
    New-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' -Name InactivityTimeoutSecs -Value 0 -PropertyType DWord -Force | Out-Null
    # Turn off the (secure) screensaver for new profiles via the default user
    # hive. .DEFAULT lives under HKEY_USERS, so reach it with the Registry::
    # provider path rather than a non-existent HKLM:\.DEFAULT.
    New-ItemProperty -Path 'Registry::HKEY_USERS\.DEFAULT\Control Panel\Desktop' -Name ScreenSaveActive -Value '0' -PropertyType String -Force | Out-Null
    New-ItemProperty -Path 'Registry::HKEY_USERS\.DEFAULT\Control Panel\Desktop' -Name ScreenSaverIsSecure -Value '0' -PropertyType String -Force | Out-Null

    # --- 2. OpenSSH Server ------------------------------------------------------
    Write-Log 'Installing OpenSSH Server feature'
    $sshFeature = Get-WindowsCapability -Online -Name 'OpenSSH.Server~~~~0.0.1.0'
    if ($sshFeature.State -ne 'Installed') {
        Add-WindowsCapability -Online -Name 'OpenSSH.Server~~~~0.0.1.0' | Out-Null
    }

    Set-Service -Name sshd -StartupType Automatic
    Start-Service -Name sshd

    # Firewall rule (Bastion talks to it over VNet, but the local firewall must allow it).
    if (-not (Get-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -ErrorAction SilentlyContinue)) {
        New-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -DisplayName 'OpenSSH Server (sshd)' `
            -Enabled True -Direction Inbound -Protocol TCP -Action Allow -LocalPort 22 | Out-Null
    }

    # Additional inbound firewall rules. Windows blocks ICMP echo (ping) by
    # default, which makes basic reachability checks fail; allow it for both
    # IPv4 (type 8) and IPv6 (type 128). Also open the ports our load-test
    # utilities commonly listen on for both TCP and HTTP/3 UDP traffic.
    # The Bastion tunnel still gates external
    # access; these rules only unblock the host-local Windows Firewall.
    $loadTestPorts = 80, 443, 5000, 8080
    Write-Log "Adding firewall rules for ICMP echo (ping), TCP, and HTTP/3 UDP ports $($loadTestPorts -join ', ')"
    if (-not (Get-NetFirewallRule -Name 'Allow-ICMPv4-Echo-In' -ErrorAction SilentlyContinue)) {
        New-NetFirewallRule -Name 'Allow-ICMPv4-Echo-In' -DisplayName 'Allow ICMPv4 Echo Request (ping)' `
            -Enabled True -Direction Inbound -Protocol ICMPv4 -IcmpType 8 -Action Allow | Out-Null
    }
    if (-not (Get-NetFirewallRule -Name 'Allow-ICMPv6-Echo-In' -ErrorAction SilentlyContinue)) {
        New-NetFirewallRule -Name 'Allow-ICMPv6-Echo-In' -DisplayName 'Allow ICMPv6 Echo Request (ping)' `
            -Enabled True -Direction Inbound -Protocol ICMPv6 -IcmpType 128 -Action Allow | Out-Null
    }
    # Recreate the named rules so manually re-running first-boot setup converges
    # existing VMs when the desired port lists change.
    Remove-NetFirewallRule -Name 'Allow-LoadTest-TCP-In' -ErrorAction SilentlyContinue
    New-NetFirewallRule -Name 'Allow-LoadTest-TCP-In' -DisplayName 'Allow load-test TCP ports' `
        -Enabled True -Direction Inbound -Protocol TCP -Action Allow -LocalPort $loadTestPorts | Out-Null

    Remove-NetFirewallRule -Name 'Allow-LoadTest-UDP-In' -ErrorAction SilentlyContinue
    New-NetFirewallRule -Name 'Allow-LoadTest-UDP-In' -DisplayName 'Allow HTTP/3 UDP ports' `
        -Enabled True -Direction Inbound -Protocol UDP -Action Allow -LocalPort $loadTestPorts | Out-Null

    # --- 3. SSH key placement (admin user gotcha) -------------------------------
    # Windows OpenSSH treats local Administrators specially: their authorized_keys
    # MUST live in C:\ProgramData\ssh\administrators_authorized_keys, not per-user.
    # oxuser is an Administrator (VM admin), so we populate the shared admin file.
    Write-Log 'Placing SSH public key for oxuser (administrator path)'
    $adminAuthKeys = 'C:\ProgramData\ssh\administrators_authorized_keys'
    Set-Content -Path $adminAuthKeys -Value $SshPublicKey -Encoding ascii -Force

    # Tighten ACL: only SYSTEM + Administrators may read. OpenSSH refuses to load
    # the file otherwise.
    Invoke-RequiredNative -FilePath 'icacls.exe' -ArgumentList @(
        $adminAuthKeys, '/inheritance:r'
    ) | Out-Null
    Invoke-RequiredNative -FilePath 'icacls.exe' -ArgumentList @(
        $adminAuthKeys, '/grant', 'SYSTEM:F', 'BUILTIN\Administrators:F'
    ) | Out-Null

    # Also stash a per-user copy in case oxuser is ever demoted to non-admin.
    $oxuserSsh = 'C:\Users\oxuser\.ssh'
    $null = New-Item -ItemType Directory -Path $oxuserSsh -Force
    Set-Content -Path (Join-Path $oxuserSsh 'authorized_keys') -Value $SshPublicKey -Encoding ascii -Force
    $oxuserAuthKeys = Join-Path $oxuserSsh 'authorized_keys'
    Invoke-RequiredNative -FilePath 'icacls.exe' -ArgumentList @(
        $oxuserAuthKeys, '/inheritance:r'
    ) | Out-Null
    Invoke-RequiredNative -FilePath 'icacls.exe' -ArgumentList @(
        $oxuserAuthKeys, '/grant', 'oxuser:F', 'SYSTEM:F', 'BUILTIN\Administrators:F'
    ) | Out-Null

    # --- 4. Enforce key-only auth in sshd_config --------------------------------
    Write-Log 'Configuring sshd for key-only auth + default shell pwsh'
    $sshdConfig = 'C:\ProgramData\ssh\sshd_config'
    $contents   = Get-Content -Path $sshdConfig -Raw
    # Remove any existing directives we manage to keep this idempotent.
    $contents = ($contents -split "`r?`n" | Where-Object {
        $_ -notmatch '^\s*PasswordAuthentication\b' -and
        $_ -notmatch '^\s*PubkeyAuthentication\b' -and
        $_ -notmatch '^\s*ChallengeResponseAuthentication\b'
    }) -join "`n"
    $managedAuthentication = @(
        '',
        '# Managed by oxld-firstboot',
        'PasswordAuthentication no',
        'PubkeyAuthentication yes',
        'ChallengeResponseAuthentication no'
    )
    $lines = @($contents -split "`r?`n")
    $firstMatchIndex = [Array]::FindIndex(
        [string[]]$lines,
        [Predicate[string]]{ param($line) $line -match '^\s*Match\b' }
    )
    if ($firstMatchIndex -lt 0) {
        $contents = (($lines + $managedAuthentication) -join "`n") + "`n"
    }
    else {
        $beforeMatch = @($lines | Select-Object -First $firstMatchIndex)
        $fromMatch = @($lines | Select-Object -Skip $firstMatchIndex)
        $contents = (($beforeMatch + $managedAuthentication + $fromMatch) -join "`n") + "`n"
    }
    Set-Content -Path $sshdConfig -Value $contents -Encoding ascii -Force
    Invoke-RequiredNative -FilePath 'C:\Windows\System32\OpenSSH\sshd.exe' -ArgumentList @(
        '-t', '-f', $sshdConfig
    ) | Out-Null
    Restart-Service -Name sshd

    # Default shell for SSH sessions = PowerShell 7.6 (installed below). If pwsh
    # isn't on disk yet, fall back to Windows PowerShell so SSH still works during
    # the install gap.
    $pwshExe = 'C:\Program Files\PowerShell\7\pwsh.exe'
    $defaultShell = if (Test-Path $pwshExe) { $pwshExe } else { "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" }
    New-ItemProperty -Path 'HKLM:\SOFTWARE\OpenSSH' -Name DefaultShell -Value $defaultShell -PropertyType String -Force | Out-Null

    # --- 5. PowerShell 7.6 -----------------------------------------------------
    $pwshVersion = '7.6.10'
    $installedPwshVersion = Get-InstalledPowerShellVersion -Path $pwshExe
    if ($installedPwshVersion -lt [version]$pwshVersion) {
        # Pin the release instead of following the moving latest-release URL.
        Write-Log "Installing PowerShell $pwshVersion"
        $pwshMsiSha256 = '7d8daea48b450d4d62fcd1ac4d6faa7ac2db5e11aba5061ee81b7496adca8c07'
        $pwshMsi = "https://github.com/PowerShell/PowerShell/releases/download/v$pwshVersion/PowerShell-$pwshVersion-win-x64.msi"
        $tmp = Join-Path $env:TEMP "PowerShell-$pwshVersion-win-x64.msi"
        Invoke-Download -Uri $pwshMsi -OutFile $tmp
        if ((Get-FileHash -LiteralPath $tmp -Algorithm SHA256).Hash -ine $pwshMsiSha256) {
            throw 'PowerShell installer hash does not match the pinned release.'
        }
        # Quote filesystem-path arguments: Start-Process -ArgumentList joins the
        # array with spaces and does not quote individual elements.
        $msi = Start-Process msiexec.exe -ArgumentList @(
            '/i', "`"$tmp`"",
            '/quiet', '/norestart',
            'ADD_PATH=1', 'REGISTER_MANIFEST=1', 'USE_MU=1', 'ENABLE_MU=1'
        ) -Wait -PassThru
        Remove-Item -LiteralPath $tmp -Force
        # Windows Installer uses 3010 for a successful install that requires a
        # reboot. The installed shell is usable now, and the runCommand supports
        # leaving the reboot to the VM operator after first boot completes.
        if ($msi.ExitCode -ne 0 -and $msi.ExitCode -ne 3010) {
            throw "PowerShell MSI install failed with exit code $($msi.ExitCode)."
        }
        if ($msi.ExitCode -eq 3010) {
            Write-Log 'PowerShell installation completed; a reboot is required.'
        }
        $installedPwshVersion = Get-InstalledPowerShellVersion -Path $pwshExe
        if ($installedPwshVersion -lt [version]$pwshVersion) {
            throw "Installed PowerShell $installedPwshVersion does not satisfy the pinned $pwshVersion version."
        }
        # Re-point sshd DefaultShell now that pwsh exists.
        New-ItemProperty -Path 'HKLM:\SOFTWARE\OpenSSH' -Name DefaultShell -Value $pwshExe -PropertyType String -Force | Out-Null
        Restart-Service -Name sshd
    }

    # --- 6. .NET SDK ------------------------------------------------------------
    $dotnetExe = 'C:\Program Files\dotnet\dotnet.exe'
    $dotnet10Sdk = if (Test-Path $dotnetExe) {
        Invoke-RequiredNative -FilePath $dotnetExe -ArgumentList @('--list-sdks') |
            Where-Object { $_ -match '^10\.' } |
            Select-Object -First 1
    }
    if (-not $dotnet10Sdk) {
        # Pin to the 10.0 channel so it matches the net10.0 TargetFramework of the
        # load-test projects. The load-test binaries are framework-dependent, so
        # this host runtime is what actually runs them. It also keeps `dotnet
        # dev-certs` in lockstep with the .NET 10 server: a mismatched-major dev
        # cert is rejected by Kestrel as "could not be found or is out of date"
        # even when `--check` reports it valid, and it lets on-VM `dotnet publish`
        # build the net10 projects. Bump this channel in step with the projects'
        # TargetFramework.
        Write-Log 'Installing .NET SDK (10.0 channel)'
        $installScript = "$env:TEMP\dotnet-install.ps1"
        Invoke-Download -Uri 'https://dot.net/v1/dotnet-install.ps1' -OutFile $installScript
        & $installScript -Channel 10.0 -InstallDir 'C:\Program Files\dotnet'
        Remove-Item $installScript -Force
        Add-MachinePathEntry 'C:\Program Files\dotnet'
        [Environment]::SetEnvironmentVariable('DOTNET_ROOT', 'C:\Program Files\dotnet', 'Machine')
    }

    # --- 7. Visual Studio Build Tools 2022 (MSVC + Windows SDK for Rust) -------
    $vsBuildToolsRoot = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools'
    if (-not (Test-Path $vsBuildToolsRoot)) {
        Write-Log 'Installing Visual Studio Build Tools 2022 (Rust prerequisite)'
        $vsBootstrap = "$env:TEMP\vs_buildtools.exe"
        Invoke-Download -Uri 'https://aka.ms/vs/17/release/vs_buildtools.exe' -OutFile $vsBootstrap
        # --installPath MUST be quoted: Start-Process -ArgumentList joins the
        # array with spaces and does NOT quote elements. Unquoted, the installer
        # truncates 'C:\Program Files (x86)\...' at the first space and installs
        # into C:\Program — which then makes Windows warn at every logon about a
        # "file or folder called C:\Program".
        $vsArgs = @(
            '--quiet', '--wait', '--norestart', '--nocache',
            '--installPath', "`"$vsBuildToolsRoot`"",
            '--add', 'Microsoft.VisualStudio.Workload.VCTools',
            '--add', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
            '--add', 'Microsoft.VisualStudio.Component.Windows11SDK.22621',
            '--includeRecommended'
        )
        $vs = Start-Process -FilePath $vsBootstrap -ArgumentList $vsArgs -Wait -PassThru
        Remove-Item $vsBootstrap -Force
        # 3010 = success, reboot required; both 0 and 3010 are OK.
        if ($vs.ExitCode -ne 0 -and $vs.ExitCode -ne 3010) {
            throw "VS Build Tools install failed with exit code $($vs.ExitCode)"
        }
        if (-not (Test-Path $vsBuildToolsRoot)) {
            throw "VS Build Tools did not install to expected path $vsBuildToolsRoot."
        }
    }

    # --- 8. 7-Zip --------------------------------------------------------------
    $sevenZipExe = 'C:\Program Files\7-Zip\7z.exe'
    if (-not (Test-Path $sevenZipExe)) {
        Write-Log 'Installing 7-Zip (latest stable x64)'
        # Resolve the current MSI from the download page so we don't pin a stale version.
        $dl = Invoke-WebRequest -UseBasicParsing -Uri 'https://www.7-zip.org/download.html'
        $rel = ($dl.Content | Select-String -Pattern 'a/7z[0-9]+-x64\.msi' -AllMatches).Matches[0].Value
        $sevenZipMsi = "https://www.7-zip.org/$rel"
        $tmp = "$env:TEMP\7zip.msi"
        Invoke-Download -Uri $sevenZipMsi -OutFile $tmp
        $msi = Start-Process msiexec.exe -ArgumentList @('/i', "`"$tmp`"", '/quiet', '/norestart') -Wait -PassThru
        Remove-Item $tmp -Force
        if ($msi.ExitCode -ne 0 -and $msi.ExitCode -ne 3010) {
            throw "7-Zip MSI install failed with exit code $($msi.ExitCode)"
        }
        if ($msi.ExitCode -eq 3010) {
            Write-Log '7-Zip installation completed; a reboot is required.'
        }
        Add-MachinePathEntry 'C:\Program Files\7-Zip'
    }

    # --- 9. rustup + stable + nightly under the oxuser profile -----------------
    # rustup is per-user. We must install as oxuser so toolchains land in
    # C:\Users\oxuser\.cargo and behave as expected for SSH/RDP sessions.
    $cargoBin = 'C:\Users\oxuser\.cargo\bin'
    $rustupPath = Join-Path $cargoBin 'rustup.exe'
    $env:CARGO_HOME  = 'C:\Users\oxuser\.cargo'
    $env:RUSTUP_HOME = 'C:\Users\oxuser\.rustup'
    $null = New-Item -ItemType Directory -Path $env:CARGO_HOME, $env:RUSTUP_HOME -Force
    if (-not (Test-Path -LiteralPath $rustupPath)) {
        Write-Log 'Installing rustup for oxuser'
        $rustupExe = "$env:TEMP\rustup-init.exe"
        Invoke-Download -Uri 'https://win.rustup.rs/x86_64' -OutFile $rustupExe

        # Managed Run Command runs as SYSTEM. Explicit homes place all rustup
        # state in oxuser's profile; the ACL and PATH steps below make that state
        # usable from SSH and RDP sessions.
        $rustupArgs = @(
            '-y',
            '--no-modify-path',
            '--default-toolchain', 'stable',
            '--profile', 'default'
        )
        $proc = Start-Process -FilePath $rustupExe -ArgumentList $rustupArgs -Wait -PassThru -NoNewWindow
        if ($proc.ExitCode -ne 0) {
            throw "rustup-init failed with exit code $($proc.ExitCode)"
        }
        Remove-Item $rustupExe -Force
    }

    Write-Log 'Ensuring stable, nightly, and nightly rust-src are installed for oxuser'
    Invoke-RequiredNative -FilePath $rustupPath -ArgumentList @(
        'toolchain', 'install', 'stable', '--profile', 'default'
    ) | Out-Null
    Invoke-RequiredNative -FilePath $rustupPath -ArgumentList @(
        'toolchain', 'install', 'nightly', '--profile', 'default'
    ) | Out-Null
    Invoke-RequiredNative -FilePath $rustupPath -ArgumentList @(
        'component', 'add', 'rust-src', '--toolchain', 'nightly'
    ) | Out-Null

    # Hand ownership to oxuser.
    Invoke-RequiredNative -FilePath 'icacls.exe' -ArgumentList @(
        'C:\Users\oxuser\.cargo', '/grant', 'oxuser:(OI)(CI)F', '/T', '/C'
    ) | Out-Null
    Invoke-RequiredNative -FilePath 'icacls.exe' -ArgumentList @(
        'C:\Users\oxuser\.rustup', '/grant', 'oxuser:(OI)(CI)F', '/T', '/C'
    ) | Out-Null

    # Managed Run Command runs as SYSTEM, so edit oxuser's Environment hive
    # directly when that profile has not loaded into HKEY_USERS.
    $sid = (Get-LocalUser oxuser).SID.Value
    $hivePath = "Registry::HKEY_USERS\$sid\Environment"
    $loaded = $false
    if (-not (Test-Path $hivePath)) {
        $ntDat = 'C:\Users\oxuser\NTUSER.DAT'
        if (Test-Path $ntDat) {
            Invoke-RequiredNative -FilePath 'reg.exe' -ArgumentList @(
                'LOAD', "HKU\$sid", $ntDat
            ) | Out-Null
            $loaded = $true
        }
    }
    try {
        if (Test-Path $hivePath) {
            $userPath = ''
            $pathProperty = Get-ItemProperty -Path $hivePath -Name Path -ErrorAction SilentlyContinue
            if ($null -ne $pathProperty -and $null -ne $pathProperty.PSObject.Properties['Path']) {
                $userPath = [string]$pathProperty.Path
            }
            if (($userPath -split ';') -notcontains $cargoBin) {
                if ($userPath) { $userPath = "$userPath;$cargoBin" } else { $userPath = $cargoBin }
                New-ItemProperty -Path $hivePath -Name Path -Value $userPath -PropertyType ExpandString -Force | Out-Null
            }
        }
    }
    finally {
        if ($loaded) {
            Invoke-RequiredNative -FilePath 'reg.exe' -ArgumentList @(
                'UNLOAD', "HKU\$sid"
            ) | Out-Null
        }
    }

    Add-MachinePathEntry $cargoBin
    Invoke-RequiredNative -FilePath $rustupPath -ArgumentList @(
        'run', 'stable', 'rustc', '--version'
    ) | Out-Null
    Invoke-RequiredNative -FilePath $rustupPath -ArgumentList @(
        'run', 'nightly', 'rustc', '--version'
    ) | Out-Null

    Write-Log '=== oxld-firstboot complete ==='
}
catch {
    Write-Log "FATAL: $($_.Exception.Message)"
    Write-Log $_.ScriptStackTrace
    throw
}
