<#
.SYNOPSIS
    Install build and runtime dependencies for Agent 206 on Windows.

.DESCRIPTION
    Bootstraps native build tools, Perl, NASM, Git, WebView2 Runtime, Rust
    (via rustup with wasm32-unknown-unknown), and the pinned Dioxus CLI (dx)
    required to build Agent 206 on Windows.

    Why PowerShell rather than Rust (see AGENTS.md): this script bootstraps
    the MSVC C/C++ toolchain, system tools, and Rust itself before Cargo can
    compile or execute any Rust tooling in the repository. It works in both
    built-in Windows PowerShell 5.1 and PowerShell 7+ (pwsh).

.PARAMETER Headless
    Install only core CLI/gateway build dependencies (skips WebView2 Runtime
    and Dioxus CLI; still installs wasm32-unknown-unknown required by
    a206-extensions).

.PARAMETER SkipSystem
    Skip Windows system package installation (Visual Studio Build Tools, Git,
    Strawberry Perl, NASM, WebView2 Runtime).

.PARAMETER SkipRust
    Skip rustup, Rust toolchain, and wasm32-unknown-unknown target installation.

.PARAMETER SkipDx
    Skip Dioxus CLI (dx) installation.

.PARAMETER Yes
    Run non-interactively and accept package manager agreements automatically.

.PARAMETER DryRun
    Print the actions and commands that would run without modifying the system.

.PARAMETER Check
    Verify whether required dependencies are installed without making changes.

.EXAMPLE
    .\scripts\install-deps.ps1
    Install all desktop, GPUI, CLI, and web build dependencies.

.EXAMPLE
    .\scripts\install-deps.ps1 -Headless -Yes
    Non-interactive headless build setup.

.EXAMPLE
    .\scripts\install-deps.ps1 -Check
    Verify installed dependencies without modifying the system.
#>

[CmdletBinding()]
param(
    [switch]$Headless,
    [switch]$SkipSystem,
    [switch]$SkipRust,
    [switch]$SkipDx,
    [switch]$Yes,
    [switch]$DryRun,
    [switch]$Check
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $ScriptDir

function Write-Log {
    param([string]$Message)
    Write-Host "[agent206] $Message"
}

function Write-Warn {
    param([string]$Message)
    Write-Warning "[agent206] $Message"
}

function Test-Command {
    param([string]$Name)
    return [bool](Get-Command $Name -ErrorAction SilentlyContinue)
}

function Invoke-Step {
    param(
        [string]$Executable,
        [string[]]$Arguments = @()
    )
    if ($DryRun) {
        $argText = ($Arguments | ForEach-Object {
            if ($_ -match '\s') { '"' + $_ + '"' } else { $_ }
        }) -join ' '
        Write-Host "[dry-run] $Executable $argText"
        return
    }
    & $Executable @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "Command failed with exit code ${LASTEXITCODE}: $Executable $($Arguments -join ' ')"
    }
}

function Update-SessionPath {
    $machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $cargoBin = if ($env:CARGO_HOME) { Join-Path $env:CARGO_HOME 'bin' } else { Join-Path $HOME '.cargo\bin' }

    $parts = @()
    foreach ($entry in @($machinePath, $userPath, $cargoBin, $env:Path)) {
        if ($entry) {
            foreach ($p in ($entry -split ';')) {
                if ($p -and ($parts -notcontains $p)) {
                    $parts += $p
                }
            }
        }
    }
    $env:Path = $parts -join ';'
}

function Read-WorkspaceVersions {
    $rustMin = '1.100'
    $dxVer = '0.7.9'
    $cargoToml = Join-Path $RepoRoot 'Cargo.toml'

    if (Test-Path $cargoToml) {
        $lines = Get-Content $cargoToml
        foreach ($line in $lines) {
            if ($line -match '^rust-version\s*=\s*"([^"]+)"') {
                $rustMin = $Matches[1]
            }
            elseif ($line -match '^dioxus\s*=.*version\s*=\s*"=?([^"]+)"') {
                $dxVer = $Matches[1]
            }
        }
    }

    return [PSCustomObject]@{
        RustMinVersion   = $rustMin
        DioxusCliVersion = $dxVer
    }
}

function Test-VersionGe {
    param(
        [string]$Current,
        [string]$Minimum
    )
    $c = $Current -split '\.'
    $m = $Minimum -split '\.'
    if ($c.Length -lt 2 -or $m.Length -lt 2) { return $false }
    $cMaj = [int]$c[0]; $cMin = [int]$c[1]
    $mMaj = [int]$m[0]; $mMin = [int]$m[1]
    if ($cMaj -gt $mMaj) { return $true }
    if ($cMaj -lt $mMaj) { return $false }
    return ($cMin -ge $mMin)
}

function Get-PackageManager {
    if (Test-Command 'winget') { return 'winget' }
    if (Test-Command 'choco') { return 'choco' }
    if (Test-Command 'scoop') { return 'scoop' }
    return 'none'
}

function Get-VsWherePath {
    $vswherePaths = @(
        "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe",
        "${env:ProgramFiles}\Microsoft Visual Studio\Installer\vswhere.exe"
    )
    foreach ($vswhere in $vswherePaths) {
        if (Test-Path $vswhere) {
            return $vswhere
        }
    }
    return $null
}

function Get-ArchFromRustTriple {
    param([string]$Text)
    if (-not $Text) { return $null }
    if ($Text -match '(^|-)aarch64-') { return 'ARM64' }
    if ($Text -match '(^|-)(x86_64|i686)-') { return 'AMD64' }
    return $null
}

function Get-PeExecutableArch {
    param([string]$Path)
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) {
        return $null
    }
    $stream = $null
    try {
        $stream = [System.IO.File]::OpenRead($Path)
        $dosHeader = New-Object byte[] 64
        if ($stream.Read($dosHeader, 0, 64) -lt 64) { return $null }
        if ($dosHeader[0] -ne 0x4D -or $dosHeader[1] -ne 0x5A) { return $null }
        $peOffset = [System.BitConverter]::ToInt32($dosHeader, 0x3C)
        if ($peOffset -lt 64 -or ([long]$peOffset + 6) -gt $stream.Length) { return $null }
        [void]$stream.Seek($peOffset, [System.IO.SeekOrigin]::Begin)
        $peHeader = New-Object byte[] 6
        if ($stream.Read($peHeader, 0, 6) -lt 6) { return $null }
        if ($peHeader[0] -ne 0x50 -or $peHeader[1] -ne 0x45 -or $peHeader[2] -ne 0 -or $peHeader[3] -ne 0) {
            return $null
        }
        $machine = [System.BitConverter]::ToUInt16($peHeader, 4)
        if ($machine -eq 0xAA64) { return 'ARM64' }
        if ($machine -eq 0x8664 -or $machine -eq 0x014C) { return 'AMD64' }
    } catch {
        return $null
    } finally {
        if ($stream) { $stream.Dispose() }
    }
    return $null
}

function Format-ProcessArgument {
    param([string]$Arg)
    if ($Arg -match '[\s"]') {
        return '"' + ($Arg -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"'
    }
    return $Arg
}

function Get-EffectiveRustArch {
    $rustupCmd = Get-Command 'rustup' -ErrorAction SilentlyContinue
    if ($rustupCmd) {
        # Use read-only rustup queries so -DryRun never triggers rustup's proxy auto-install.
        $toolchains = @(& rustup toolchain list 2>$null)

        # 1. If the workspace's active/overridden toolchain is already installed, use its host arch.
        $activeEntry = $toolchains | Where-Object { $_ -match '\(active\b|\(override\b' } | Select-Object -First 1
        $arch = Get-ArchFromRustTriple $activeEntry
        if ($arch) { return $arch }

        # 2. If RUSTUP_TOOLCHAIN or rust-toolchain.toml names an explicit host triple, use it.
        if ($env:RUSTUP_TOOLCHAIN) {
            $arch = Get-ArchFromRustTriple $env:RUSTUP_TOOLCHAIN
            if ($arch) { return $arch }
        }
        $toolchainFile = Join-Path $RepoRoot 'rust-toolchain.toml'
        if (Test-Path $toolchainFile) {
            $channelMatch = Select-String -Path $toolchainFile -Pattern '^\s*channel\s*=\s*"([^"]+)"' | Select-Object -First 1
            if ($channelMatch) {
                $arch = Get-ArchFromRustTriple $channelMatch.Matches[0].Groups[1].Value.Trim()
                if ($arch) { return $arch }
            }
        }

        # 3. Otherwise, rustup resolves the workspace channel against its configured default host
        #    (settings.toml default_host_triple), not an unrelated installed global default toolchain.
        $rustupHome = (& rustup show home 2>$null | Select-Object -First 1)
        if (-not $rustupHome) {
            $rustupHome = if ($env:RUSTUP_HOME) {
                $env:RUSTUP_HOME
            } elseif ($env:USERPROFILE) {
                Join-Path $env:USERPROFILE '.rustup'
            } else {
                Join-Path $HOME '.rustup'
            }
        }
        $settingsFile = Join-Path $rustupHome 'settings.toml'
        if (Test-Path $settingsFile) {
            $hostMatch = Select-String -Path $settingsFile -Pattern '^\s*default_host_triple\s*=\s*"([^"]+)"' | Select-Object -First 1
            if ($hostMatch) {
                $arch = Get-ArchFromRustTriple $hostMatch.Matches[0].Groups[1].Value.Trim()
                if ($arch) { return $arch }
            }
        }

        # 4. Without an explicit default_host_triple, rustup defaults to its own executable arch.
        $arch = Get-PeExecutableArch $rustupCmd.Source
        if ($arch) { return $arch }
    } elseif (Test-Command 'rustc') {
        $hostLine = (& rustc -vV 2>$null | Select-String '^host:\s*(.+)$')
        if ($hostLine) {
            $arch = Get-ArchFromRustTriple $hostLine.Matches[0].Groups[1].Value.Trim()
            if ($arch) { return $arch }
        }
    }
    if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') {
        return 'ARM64'
    }
    return 'AMD64'
}

function Get-RequiredVcComponent {
    if ((Get-EffectiveRustArch) -eq 'ARM64') {
        return 'Microsoft.VisualStudio.Component.VC.Tools.ARM64'
    }
    return 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64'
}

function Test-MsvcInstalled {
    $requiredComponent = Get-RequiredVcComponent
    $vswhere = Get-VsWherePath
    if ($vswhere) {
        $install = & $vswhere -latest -prerelease -products * -requires $requiredComponent -property installationPath 2>$null
        if ($install) {
            return $true
        }
        return $false
    }
    if (Test-Command 'cl.exe') {
        return $true
    }
    return $false
}

function Get-ExistingBuildToolsPath {
    $vswhere = Get-VsWherePath
    if (-not $vswhere) {
        return $null
    }
    $path = & $vswhere -latest -prerelease -products Microsoft.VisualStudio.Product.BuildTools -property installationPath 2>$null
    if ($path) { return $path }
    return $null
}

function Test-NativePerl {
    # openssl-src (used by rusqlite's bundled-sqlcipher-vendored-openssl) needs
    # native Windows Perl (Strawberry Perl). Git for Windows' MSYS2 perl often
    # breaks path translation during OpenSSL's Configure/nmake build.
    if (Test-Path 'C:\Strawberry\perl\bin\perl.exe') {
        return $true
    }
    $cmd = Get-Command 'perl' -ErrorAction SilentlyContinue
    if (-not $cmd) {
        return $false
    }
    $src = $cmd.Source
    if ($src -match '\\Git\\usr\\bin\\perl\.exe$' -or $src -match '\\msys(64|32)\\usr\\bin\\perl\.exe$') {
        return $false
    }
    return $true
}

function Test-WebView2Installed {
    $regPaths = @(
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}',
        'HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}',
        'HKCU:\Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    )
    foreach ($path in $regPaths) {
        if (Test-Path $path) {
            $pv = Get-ItemPropertyValue -Path $path -Name 'pv' -ErrorAction SilentlyContinue
            if ($pv -and $pv -ne '0.0.0.0') {
                return $true
            }
        }
    }
    return $false
}

function Install-WingetPackage {
    param(
        [string]$Id,
        [string]$Override = ''
    )
    $wingetArgs = @('install', '--exact', '--id', $Id, '--source', 'winget')
    if ($Yes) {
        $wingetArgs += @('--accept-source-agreements', '--accept-package-agreements', '--silent')
    }
    if ($Override) {
        $wingetArgs += @('--override', $Override)
    }
    if ($DryRun) {
        Invoke-Step 'winget' $wingetArgs
        return
    }
    & winget @wingetArgs
    # -1978335189 (0x8A15002B) means the package is already installed with no upgrade applicable.
    if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne -1978335189) {
        throw "winget failed with exit code ${LASTEXITCODE} while installing $Id"
    }
}

function Install-ChocoPackage {
    param([string[]]$Packages)
    $chocoArgs = @('install') + $Packages
    if ($Yes) {
        $chocoArgs += '-y'
    }
    Invoke-Step 'choco' $chocoArgs
}

function Install-SystemDependencies {
    $pm = Get-PackageManager
    Write-Log "Detected Windows package manager: $pm"

    # 1. Visual Studio Build Tools (MSVC C/C++ compiler, nmake, Windows SDK)
    if (Test-MsvcInstalled) {
        Write-Log "Visual Studio C++ Build Tools (MSVC) already installed."
    } else {
        $vcComponent = Get-RequiredVcComponent
        $vsComponents = @('--add', 'Microsoft.VisualStudio.Workload.VCTools', '--includeRecommended', '--add', $vcComponent)
        $existingBt = Get-ExistingBuildToolsPath
        $vsSetup = @(
            "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\setup.exe",
            "${env:ProgramFiles}\Microsoft Visual Studio\Installer\setup.exe"
        ) | Where-Object { Test-Path $_ } | Select-Object -First 1

        if ($existingBt -and $vsSetup) {
            Write-Log "Adding Desktop development with C++ ($vcComponent) to existing Visual Studio Build Tools at $existingBt..."
            $modifyArgs = @('modify', '--installPath', $existingBt, '--quiet', '--norestart') + $vsComponents
            if ($DryRun) {
                Invoke-Step $vsSetup $modifyArgs
            } else {
                $quotedArgs = ($modifyArgs | ForEach-Object { Format-ProcessArgument $_ }) -join ' '
                $proc = Start-Process -FilePath $vsSetup -ArgumentList $quotedArgs -PassThru
                try {
                    # Caching Handle guarantees ExitCode is populated in Windows PowerShell 5.1 and
                    # prevents PID reuse while tracking the process tree.
                    $null = $proc.Handle
                    # setup.exe does not support the bootstrapper-only --wait flag and may hand off
                    # to child installer processes; wait only for the process tree rooted at $proc
                    # so unrelated Visual Studio Installer windows are never waited on.
                    $trackedPids = [System.Collections.Generic.HashSet[int]]::new()
                    [void]$trackedPids.Add($proc.Id)
                    do {
                        $allProcs = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
                        $added = $true
                        while ($added) {
                            $added = $false
                            foreach ($p in $allProcs) {
                                if ($trackedPids.Contains([int]$p.ParentProcessId) -and $trackedPids.Add([int]$p.ProcessId)) {
                                    $added = $true
                                }
                            }
                        }
                        $alive = @($allProcs | Where-Object { $trackedPids.Contains([int]$_.ProcessId) })
                        if ($alive.Count -gt 0) {
                            Start-Sleep -Seconds 2
                        }
                    } while ($alive.Count -gt 0)
                    $proc.WaitForExit()
                    $exitCode = $proc.ExitCode
                } finally {
                    $proc.Dispose()
                }
                if ($exitCode -ne 0 -and $exitCode -ne 3010) {
                    throw "Visual Studio Installer failed with exit code ${exitCode} while modifying $existingBt"
                }
                if ($exitCode -eq 3010) {
                    Write-Warn "Visual Studio Installer requested a reboot (exit code 3010)."
                }
            }
        } else {
            Write-Log "Installing Visual Studio Build Tools (Desktop development with C++ workload + Windows SDK)..."
            $vsOverride = "--wait --quiet --norestart $($vsComponents -join ' ')"
            switch ($pm) {
                'winget' {
                    Install-WingetPackage -Id 'Microsoft.VisualStudio.2022.BuildTools' -Override $vsOverride
                }
                'choco' {
                    Install-ChocoPackage -Packages @('visualstudio2022buildtools', 'visualstudio2022-workload-vctools')
                }
                default {
                    Write-Warn "Cannot install Visual Studio Build Tools automatically with package manager '$pm'."
                    Write-Warn "Download Visual Studio Build Tools from https://visualstudio.microsoft.com/visual-cpp-build-tools/ and select 'Desktop development with C++'."
                }
            }
        }
        if (-not $DryRun -and -not (Test-MsvcInstalled)) {
            throw "Visual Studio C++ component '$vcComponent' is still missing after setup. Add it in Visual Studio Installer and re-run."
        }
    }

    # 2. Git (used by crates/core/build.rs and Cargo git dependencies)
    if (Test-Command 'git') {
        Write-Log "Git already installed."
    } else {
        Write-Log "Installing Git..."
        switch ($pm) {
            'winget' { Install-WingetPackage -Id 'Git.Git' }
            'choco'  { Install-ChocoPackage -Packages @('git') }
            'scoop'  { Invoke-Step 'scoop' @('install', 'git') }
            default  { Write-Warn "Install Git manually from https://git-scm.com/download/win" }
        }
    }

    # 3. Strawberry Perl (required by openssl-src for vendored SQLCipher/OpenSSL)
    if (Test-NativePerl) {
        Write-Log "Native Windows Perl already installed."
    } else {
        if (Test-Command 'perl') {
            Write-Warn "Only MSYS2/Git Bash perl was found on PATH; openssl-src requires native Windows Perl (Strawberry Perl)."
        }
        Write-Log "Installing Strawberry Perl (required by vendored OpenSSL / SQLCipher)..."
        switch ($pm) {
            'winget' { Install-WingetPackage -Id 'StrawberryPerl.StrawberryPerl' }
            'choco'  { Install-ChocoPackage -Packages @('strawberryperl') }
            'scoop'  { Invoke-Step 'scoop' @('install', 'perl') }
            default  { Write-Warn "Install Strawberry Perl manually from https://strawberryperl.com/" }
        }
    }

    # 4. NASM (used by openssl-src MSVC assembly builds)
    if (Test-Command 'nasm') {
        Write-Log "NASM already installed."
    } else {
        Write-Log "Installing NASM (assembler used by vendored OpenSSL on MSVC)..."
        switch ($pm) {
            'winget' { Install-WingetPackage -Id 'NASM.NASM' }
            'choco'  { Install-ChocoPackage -Packages @('nasm') }
            'scoop'  { Invoke-Step 'scoop' @('install', 'nasm') }
            default  { Write-Warn "Install NASM manually from https://www.nasm.us/" }
        }
    }

    # 5. Microsoft Edge WebView2 Runtime (required by Dioxus desktop at runtime)
    if (-not $Headless) {
        if (Test-WebView2Installed) {
            Write-Log "Microsoft Edge WebView2 Runtime already installed."
        } else {
            Write-Log "Installing Microsoft Edge WebView2 Runtime..."
            switch ($pm) {
                'winget' { Install-WingetPackage -Id 'Microsoft.EdgeWebView2Runtime' }
                'choco'  { Install-ChocoPackage -Packages @('webview2-runtime') }
                default  { Write-Warn "Install Microsoft Edge WebView2 Runtime from https://developer.microsoft.com/microsoft-edge/webview2/" }
            }
        }
    }

    Update-SessionPath
    if (Test-Path 'C:\Strawberry\perl\bin') {
        $env:Path = "C:\Strawberry\perl\bin;$env:Path"
    }
}

function Install-RustToolchain {
    param([string]$RustMinVersion)

    Update-SessionPath

    if (-not (Test-Command 'rustup')) {
        Write-Log "Installing rustup and stable Rust toolchain..."
        $rustupTriple = if ((Get-EffectiveRustArch) -eq 'ARM64') {
            'aarch64-pc-windows-msvc'
        } else {
            'x86_64-pc-windows-msvc'
        }
        $rustupBase = "https://static.rust-lang.org/rustup/dist/$rustupTriple"
        $rustupUrl = "$rustupBase/rustup-init.exe"
        $rustupShaUrl = "$rustupBase/rustup-init.exe.sha256"
        $rustupExe = Join-Path $env:TEMP 'rustup-init.exe'
        $rustupShaFile = Join-Path $env:TEMP 'rustup-init.exe.sha256'

        if ($DryRun) {
            Write-Host "[dry-run] Invoke-WebRequest -Uri $rustupUrl -OutFile $rustupExe"
            Write-Host "[dry-run] Invoke-WebRequest -Uri $rustupShaUrl -OutFile $rustupShaFile"
            Write-Host "[dry-run] Verify SHA-256 and Authenticode signature of $rustupExe"
            Write-Host "[dry-run] $rustupExe -y --default-toolchain stable --component rustfmt --component clippy"
        } else {
            try {
                if ($PSVersionTable.PSVersion.Major -lt 6) {
                    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
                }
                Invoke-WebRequest -UseBasicParsing -Uri $rustupUrl -OutFile $rustupExe
                Invoke-WebRequest -UseBasicParsing -Uri $rustupShaUrl -OutFile $rustupShaFile
                $expectedSha = ((Get-Content -Raw $rustupShaFile).Trim() -split '\s+')[0].ToLowerInvariant()
                $actualSha = (Get-FileHash -Path $rustupExe -Algorithm SHA256).Hash.ToLowerInvariant()
                if (-not $expectedSha -or $actualSha -ne $expectedSha) {
                    throw "SHA-256 verification failed for rustup-init.exe (expected $expectedSha, got $actualSha)."
                }
                $sig = Get-AuthenticodeSignature -FilePath $rustupExe
                if ($sig.Status -ne 'Valid') {
                    throw "Authenticode signature verification failed for rustup-init.exe (status: $($sig.Status))."
                }
                Invoke-Step $rustupExe @('-y', '--default-toolchain', 'stable', '--component', 'rustfmt', '--component', 'clippy')
            } finally {
                if (Test-Path $rustupExe) {
                    Remove-Item -Force $rustupExe -ErrorAction SilentlyContinue
                }
                if (Test-Path $rustupShaFile) {
                    Remove-Item -Force $rustupShaFile -ErrorAction SilentlyContinue
                }
            }
        }
        Update-SessionPath
    } else {
        Write-Log "Ensuring Rust stable toolchain (with rustfmt and clippy) is installed..."
        Invoke-Step 'rustup' @('toolchain', 'install', 'stable', '--component', 'rustfmt', '--component', 'clippy')
    }

    if (-not $DryRun -and (Test-Command 'rustc')) {
        $rustcOut = (& rustc +stable --version 2>$null)
        if ($rustcOut -match 'rustc\s+([0-9]+\.[0-9]+)') {
            $currentRust = $Matches[1]
            if (-not (Test-VersionGe -Current $currentRust -Minimum $RustMinVersion)) {
                Write-Log "Installed stable rustc ($currentRust) is older than workspace MSRV ($RustMinVersion); updating..."
                Invoke-Step 'rustup' @('update', 'stable')
            }
        }
    }

    Write-Log "Adding wasm32-unknown-unknown target (required for bundled WASM extensions and web client)..."
    Invoke-Step 'rustup' @('target', 'add', 'wasm32-unknown-unknown', '--toolchain', 'stable')
}

function Install-DioxusCli {
    param([string]$DioxusCliVersion)

    if ($Headless -or $SkipDx) {
        return
    }

    if (Test-Command 'dx') {
        $installed = (& dx --version 2>$null) -join ' '
        if ($installed -like "*$DioxusCliVersion*") {
            Write-Log "Dioxus CLI ($installed) already matches workspace version $DioxusCliVersion."
            return
        }
        Write-Log "Installed Dioxus CLI ($installed) differs from workspace version $DioxusCliVersion; installing $DioxusCliVersion..."
    } else {
        Write-Log "Installing Dioxus CLI (dx) v$DioxusCliVersion..."
    }

    if (Test-Command 'cargo-binstall') {
        $binstallArgs = @('binstall')
        if ($Yes) { $binstallArgs += '--no-confirm' }
        $binstallArgs += "dioxus-cli@$DioxusCliVersion"
        Invoke-Step 'cargo' $binstallArgs
    } else {
        Invoke-Step 'cargo' @('+stable', 'install', 'dioxus-cli', '--version', $DioxusCliVersion, '--locked')
    }
}

function Test-Environment {
    param($Versions)

    Update-SessionPath
    $missing = $false
    Write-Log "Checking Agent 206 build dependencies on Windows (Headless=$Headless)..."

    if (Test-MsvcInstalled) {
        Write-Host "  [ok]      Visual Studio C++ Build Tools (MSVC)"
    } else {
        Write-Host "  [missing] Visual Studio C++ Build Tools (MSVC)"
        $missing = $true
    }

    if (Test-Command 'git') {
        Write-Host "  [ok]      git ($((Get-Command git).Source))"
    } else {
        Write-Host "  [missing] git"
        $missing = $true
    }

    if (Test-NativePerl) {
        Write-Host "  [ok]      native Windows Perl (Strawberry Perl)"
    } else {
        Write-Host "  [missing] native Windows Perl (Strawberry Perl; Git/MSYS2 perl is not sufficient for openssl-src)"
        $missing = $true
    }

    if (Test-Command 'nasm') {
        Write-Host "  [ok]      nasm ($((Get-Command nasm).Source))"
    } else {
        Write-Host "  [missing] nasm"
        $missing = $true
    }

    if (-not $Headless) {
        if (Test-WebView2Installed) {
            Write-Host "  [ok]      Microsoft Edge WebView2 Runtime"
        } else {
            Write-Host "  [missing] Microsoft Edge WebView2 Runtime"
            $missing = $true
        }
    }

    if ((Test-Command 'rustup') -and (Test-Command 'rustc') -and (Test-Command 'cargo')) {
        $rustcOut = (& rustc +stable --version 2>$null)
        if ($rustcOut -match 'rustc\s+([0-9]+\.[0-9]+)' -and (Test-VersionGe -Current $Matches[1] -Minimum $Versions.RustMinVersion)) {
            Write-Host "  [ok]      rustc stable $($Matches[1]) (MSRV $($Versions.RustMinVersion))"
        } else {
            Write-Host "  [missing] rustc stable >= $($Versions.RustMinVersion) (found: $rustcOut)"
            $missing = $true
        }

        $targets = (& rustup target list --installed --toolchain stable 2>$null)
        if ($targets -contains 'wasm32-unknown-unknown') {
            Write-Host "  [ok]      rustup target wasm32-unknown-unknown"
        } else {
            Write-Host "  [missing] rustup target wasm32-unknown-unknown"
            $missing = $true
        }
    } else {
        Write-Host "  [missing] rustup / rustc / cargo"
        $missing = $true
    }

    if (-not $Headless -and -not $SkipDx) {
        if (Test-Command 'dx') {
            $dxOut = (& dx --version 2>$null) -join ' '
            if ($dxOut -like "*$($Versions.DioxusCliVersion)*") {
                Write-Host "  [ok]      dioxus-cli ($dxOut)"
            } else {
                Write-Host "  [missing] dioxus-cli $($Versions.DioxusCliVersion) (found: $dxOut)"
                $missing = $true
            }
        } else {
            Write-Host "  [missing] dioxus-cli $($Versions.DioxusCliVersion) (dx)"
            $missing = $true
        }
    }

    if ($missing) {
        Write-Error "One or more dependencies are missing. Run .\scripts\install-deps.ps1 to install them."
        exit 1
    }

    Write-Log "All checked dependencies are installed."
}

$Versions = Read-WorkspaceVersions

if ($Check) {
    Test-Environment -Versions $Versions
    exit 0
}

if (-not $SkipSystem) {
    Install-SystemDependencies
}

if (-not $SkipRust) {
    Install-RustToolchain -RustMinVersion $Versions.RustMinVersion
}

if (-not $SkipDx -and -not $Headless) {
    Install-DioxusCli -DioxusCliVersion $Versions.DioxusCliVersion
}

Write-Host ""
if ($DryRun) {
    Write-Log "Dry run complete; no changes were made."
} else {
    Write-Log "Dependency installation complete."
    Write-Log "Open a new terminal if newly installed tools (git, perl, nasm, cargo, dx) are not yet on your interactive PATH."
    Write-Log "Note: On Windows, ensure Strawberry Perl appears before Git's usr\bin on PATH (or set OPENSSL_SRC_PERL=C:\Strawberry\perl\bin\perl.exe) when building."
}
