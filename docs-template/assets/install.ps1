# Blowfish standalone toolchain installer for Windows (PowerShell 5.1+ / PowerShell 7+)
# Usage: irm https://dgawlik.github.io/blowfish-lang/install.ps1 | iex
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    } catch {
        # Ignore on platforms where ServicePointManager is managed by the OS.
    }

    $Version = if ($env:BF_VERSION) { $env:BF_VERSION.TrimStart('v') } else { '0.5.0' }
    $Repo = 'dgawlik/blowfish-lang'
    $BaseUrl = "https://github.com/$Repo/releases/download/v$Version"

    # Detect OS architecture reliably across PowerShell 5.1 (x64/x86/ARM64) and PowerShell 7+.
    $OsArch = $null
    try {
        $OsArch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    } catch {
        $OsArch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    }

    switch -Regex ($OsArch) {
        '^(Arm64|ARM64)$' { $Platform = 'win32-arm64' }
        '^(X64|AMD64)$'   { $Platform = 'win32-x64' }
        default {
            throw "Unsupported Windows architecture '$OsArch'. Blowfish provides win32-x64 and win32-arm64 standalone archives."
        }
    }

    $ArchiveName = "bf-$Version-$Platform-standalone.zip"
    $ArchiveUrl = "$BaseUrl/$ArchiveName"
    $SumsUrl = "$BaseUrl/SHA256SUMS"
    $InstallDir = if ($env:BF_INSTALL_DIR) { $env:BF_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Blowfish' }

    $TempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("bf-install-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $TempRoot -Force | Out-Null

    try {
        Write-Host "Installing Blowfish $Version ($Platform)..." -ForegroundColor Cyan

        $SumsPath = Join-Path $TempRoot 'SHA256SUMS'
        $ZipPath = Join-Path $TempRoot $ArchiveName

        Write-Host "  Downloading $ArchiveName..."
        Invoke-WebRequest -Uri $SumsUrl -OutFile $SumsPath -UseBasicParsing
        Invoke-WebRequest -Uri $ArchiveUrl -OutFile $ZipPath -UseBasicParsing

        # Verify SHA-256 against the release SHA256SUMS file.
        $ExpectedHash = $null
        foreach ($line in Get-Content -Path $SumsPath) {
            if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                if ($Matches[2] -eq $ArchiveName) {
                    $ExpectedHash = $Matches[1].ToLowerInvariant()
                    break
                }
            }
        }
        if (-not $ExpectedHash) {
            throw "Could not find checksum for '$ArchiveName' in SHA256SUMS."
        }

        $ActualHash = (Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($ActualHash -ne $ExpectedHash) {
            throw "SHA-256 mismatch for $ArchiveName (expected $ExpectedHash, got $ActualHash)."
        }
        Write-Host "  Verified SHA-256 checksum."

        $ExtractDir = Join-Path $TempRoot 'extracted'
        Expand-Archive -Path $ZipPath -DestinationPath $ExtractDir -Force

        $SourceDir = Join-Path $ExtractDir "bf-$Version-$Platform-standalone"
        if (-not (Test-Path (Join-Path $SourceDir 'bf.exe'))) {
            throw "Archive layout unexpected: bf.exe not found in $SourceDir."
        }

        # Replace existing installation cleanly so runtime/ always matches bf.exe.
        $ParentDir = Split-Path -Parent $InstallDir
        if ($ParentDir -and -not (Test-Path $ParentDir)) {
            New-Item -ItemType Directory -Path $ParentDir -Force | Out-Null
        }
        if (Test-Path $InstallDir) {
            Remove-Item -Path $InstallDir -Recurse -Force
        }
        Move-Item -Path $SourceDir -Destination $InstallDir

        if ($env:BF_NO_MODIFY_PATH -ne '1') {
            $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
            $NormalizedTarget = $InstallDir.TrimEnd('\')
            $Existing = @()
            if ($UserPath) {
                $Existing = $UserPath -split ';' | Where-Object { $_ -and $_.Trim() -ne '' }
            }
            $AlreadyInUserPath = $false
            foreach ($entry in $Existing) {
                if ($entry.Trim().TrimEnd('\').Equals($NormalizedTarget, [System.StringComparison]::OrdinalIgnoreCase)) {
                    $AlreadyInUserPath = $true
                    break
                }
            }
            if (-not $AlreadyInUserPath) {
                $NewUserPath = (@($Existing) + @($InstallDir)) -join ';'
                [Environment]::SetEnvironmentVariable('Path', $NewUserPath, 'User')
                Write-Host "  Added $InstallDir to your User PATH."
            }

            $SessionEntries = ($env:Path -split ';') | Where-Object { $_ -and $_.Trim() -ne '' }
            $AlreadyInSession = $false
            foreach ($entry in $SessionEntries) {
                if ($entry.Trim().TrimEnd('\').Equals($NormalizedTarget, [System.StringComparison]::OrdinalIgnoreCase)) {
                    $AlreadyInSession = $true
                    break
                }
            }
            if (-not $AlreadyInSession) {
                $env:Path = "$InstallDir;$env:Path"
            }
        }

        $InstalledVersion = (& (Join-Path $InstallDir 'bf.exe') --version).Trim()
        Write-Host ""
        Write-Host "Installed $InstalledVersion to $InstallDir" -ForegroundColor Green
        Write-Host "Run: bf --version"
        $Vsix = Get-ChildItem -Path $InstallDir -Filter '*.vsix' | Select-Object -First 1
        if ($Vsix) {
            Write-Host "Optional VS Code extension: code --install-extension `"$($Vsix.FullName)`""
        }
    } finally {
        if (Test-Path $TempRoot) {
            Remove-Item -Path $TempRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
