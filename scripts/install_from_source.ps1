<#
.SYNOPSIS
    Builds the Blowfish distribution (`bf` and `bf-analyzer`) from local sources,
    stages it into an install directory, and adds it to your User PATH.

.DESCRIPTION
    Compiles `bf` and `bf-analyzer` in release mode from this repository, copies
    the binaries (plus `hello.bf`) into `-InstallDir` (default: `%LOCALAPPDATA%\Blowfish`),
    and adds `-InstallDir` to both your persistent User PATH and the current session PATH.

    When `-Standalone` is passed (and the standalone cross-runtime tools from
    `scripts/RELEASE.md` are present), also builds and stages `runtime/`
    (`libbf_standalone.a`, `bf_staticlib.lib`, `rust-lld.exe`, and MinGW CRT libs)
    so the installed toolchain works completely Cargo-free.

.PARAMETER InstallDir
    Destination directory for `bf.exe` and `bf-analyzer.exe`.
    Defaults to `$env:BF_INSTALL_DIR` or `%LOCALAPPDATA%\Blowfish`.

.PARAMETER Standalone
    Also build and bundle `runtime/` beside `bf.exe` for Cargo-free standalone builds.

.PARAMETER Vsix
    Also build and copy the VS Code `.vsix` extension into `-InstallDir`.

.PARAMETER NoPath
    Do not modify the persistent User PATH environment variable.

.EXAMPLE
    .\scripts\install_from_source.ps1

.EXAMPLE
    .\scripts\install_from_source.ps1 -Standalone -Vsix

.EXAMPLE
    .\scripts\install_from_source.ps1 -InstallDir "C:\tools\blowfish"
#>
[CmdletBinding()]
param(
    [string]$InstallDir = "",
    [switch]$Standalone,
    [switch]$Vsix,
    [switch]$NoPath
)

$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if (-not $InstallDir) {
    $InstallDir = if ($env:BF_INSTALL_DIR) { $env:BF_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Blowfish' }
}

$HostTriple = ((rustc -vV) | Select-String '^host:\s+(.+)$').Matches[0].Groups[1].Value.Trim()
$Arch = $HostTriple.Split('-')[0]
$Platform = if ($Arch -eq 'aarch64') { 'win32-arm64' } else { 'win32-x64' }

Write-Host "Building Blowfish distribution from source ($HostTriple)..." -ForegroundColor Cyan

Push-Location $RepoRoot
try {
    # 1. Build `bf` and `bf-analyzer` in release mode.
    $prevRustflags = $env:RUSTFLAGS
    if ($Standalone) {
        $env:RUSTFLAGS = "-C target-feature=+crt-static"
    }
    try {
        & cargo build --release --locked -p bf-cli -p bf-analyzer
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build for bf-cli and bf-analyzer failed (exit $LASTEXITCODE)"
        }
    } finally {
        $env:RUSTFLAGS = $prevRustflags
    }

    $ReleaseDir = Join-Path $RepoRoot "target\release"
    $BfSrc = Join-Path $ReleaseDir "bf.exe"
    $AnalyzerSrc = Join-Path $ReleaseDir "bf-analyzer.exe"
    if (-not (Test-Path $BfSrc)) { throw "Built binary not found: $BfSrc" }
    if (-not (Test-Path $AnalyzerSrc)) { throw "Built binary not found: $AnalyzerSrc" }

    # 2. Stage distribution into a temporary directory, then install cleanly.
    $StageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("bf-src-dist-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $StageDir -Force | Out-Null
    try {
        Copy-Item $BfSrc (Join-Path $StageDir "bf.exe")
        Copy-Item $AnalyzerSrc (Join-Path $StageDir "bf-analyzer.exe")
        $HelloSample = Join-Path $RepoRoot "docs\examples\index\hello.bf"
        if (Test-Path $HelloSample) {
            Copy-Item $HelloSample (Join-Path $StageDir "hello.bf")
        }

        if ($Standalone) {
            Write-Host "Staging Cargo-free standalone runtime/..." -ForegroundColor Cyan
            $GnuTarget = $HostTriple.Replace('msvc', 'gnullvm')
            $MingwRoot = Join-Path $RepoRoot "target\standalone\llvm-mingw-20261215-ucrt-aarch64"
            $MingwBin = Join-Path $MingwRoot "bin"
            $Sysroot = (rustc --print sysroot).Trim()
            $Lld = Join-Path $Sysroot "lib\rustlib\$HostTriple\bin\rust-lld.exe"
            if (-not (Test-Path $MingwBin)) {
                throw "Standalone MinGW tools not found at $MingwBin (see scripts/RELEASE.md)."
            }
            if (-not (Test-Path $Lld)) {
                throw "rust-lld.exe not found at $Lld."
            }

            $ccVar = "CC_" + $GnuTarget.Replace('-', '_')
            $arVar = "AR_" + $GnuTarget.Replace('-', '_')
            $prevCc = [Environment]::GetEnvironmentVariable($ccVar, 'Process')
            $prevAr = [Environment]::GetEnvironmentVariable($arVar, 'Process')
            [Environment]::SetEnvironmentVariable($ccVar, (Join-Path $MingwBin "$Arch-w64-mingw32-clang.exe"), 'Process')
            [Environment]::SetEnvironmentVariable($arVar, (Join-Path $MingwBin "llvm-ar.exe"), 'Process')
            try {
                & cargo build --release --locked --target $GnuTarget -p bf-standalone
                if ($LASTEXITCODE -ne 0) { throw "bf-standalone build failed" }
            } finally {
                [Environment]::SetEnvironmentVariable($ccVar, $prevCc, 'Process')
                [Environment]::SetEnvironmentVariable($arVar, $prevAr, 'Process')
            }

            & cargo build --release --locked -p bf-staticlib
            if ($LASTEXITCODE -ne 0) { throw "bf-staticlib build failed" }

            $RtDir = Join-Path $StageDir "runtime"
            New-Item -ItemType Directory -Path $RtDir -Force | Out-Null
            Copy-Item (Join-Path $RepoRoot "target\$GnuTarget\release\libbf_standalone.a") $RtDir
            Copy-Item (Join-Path $ReleaseDir "bf_staticlib.lib") $RtDir
            Copy-Item $Lld $RtDir

            $CrtDir = Join-Path $MingwRoot "$Arch-w64-mingw32\lib"
            $Builtins = Join-Path $MingwRoot "lib\clang\23\lib\windows\libclang_rt.builtins-$Arch.a"
            Copy-Item $Builtins (Join-Path $RtDir "libbuiltins.a")
            foreach ($obj in @("crt2.o", "crtbegin.o", "crtend.o")) {
                Copy-Item (Join-Path $CrtDir $obj) $RtDir
            }
            foreach ($lib in @(
                "mingw32", "unwind", "moldname", "mingwex", "msvcrt", "advapi32",
                "shell32", "user32", "kernel32", "ntdll", "ws2_32", "bcrypt",
                "bcryptprimitives", "userenv", "synchronization"
            )) {
                Copy-Item (Join-Path $CrtDir "lib$lib.a") $RtDir
            }
        }

        if ($Vsix) {
            Write-Host "Building VS Code extension VSIX..." -ForegroundColor Cyan
            $VscodeDir = Join-Path $RepoRoot "vscode"
            & npm.cmd run build --prefix $VscodeDir
            if ($LASTEXITCODE -ne 0) { throw "VS Code extension build failed" }
            $ExtPkg = Get-Content (Join-Path $VscodeDir "package.json") -Raw | ConvertFrom-Json
            $VsixName = "blowfish-$($ExtPkg.version)-$Platform.vsix"
            Copy-Item $AnalyzerSrc (Join-Path $VscodeDir "dist\bf-analyzer.exe") -Force
            Push-Location $VscodeDir
            try {
                & node (Join-Path $VscodeDir "node_modules\@vscode\vsce\vsce") package `
                    --allow-missing-repository --skip-license --no-dependencies `
                    --target $Platform --out (Join-Path $StageDir $VsixName)
                if ($LASTEXITCODE -ne 0) { throw "vsce package failed" }
            } finally {
                Pop-Location
            }
        }

        $ParentDir = Split-Path -Parent $InstallDir
        if ($ParentDir -and -not (Test-Path $ParentDir)) {
            New-Item -ItemType Directory -Path $ParentDir -Force | Out-Null
        }
        if (Test-Path $InstallDir) {
            Remove-Item -Path $InstallDir -Recurse -Force
        }
        Move-Item -Path $StageDir -Destination $InstallDir
    } finally {
        if (Test-Path $StageDir) {
            Remove-Item -Path $StageDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    # 3. Add InstallDir (containing `bf.exe` and `bf-analyzer.exe`) to User PATH & current session PATH.
    $NormalizedTarget = $InstallDir.TrimEnd('\')
    if (-not $NoPath) {
        $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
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
            Write-Host "  Added $InstallDir to your persistent User PATH."
        } else {
            Write-Host "  $InstallDir is already in your persistent User PATH."
        }
    }

    $SessionEntries = ($env:Path -split ';') | Where-Object { $_ -and $_.Trim() -ne '' }
    $AlreadyInSession = $false
    foreach ($entry in $SessionEntries) {
        if ($entry.Trim().TrimEnd('\').Equals($NormalizedTarget, [System.StringComparison]::OrdinalIgnoreCase)) {
            $AlreadyInSession = $true
            break
        }
    }
    if (-not $AlreadyInSession -and -not $NoPath) {
        $env:Path = "$InstallDir;$env:Path"
    }

    # 4. Verify installed binaries.
    $InstalledVersion = (& (Join-Path $InstallDir "bf.exe") --version).Trim()
    $AnalyzerBin = Join-Path $InstallDir "bf-analyzer.exe"
    Write-Host ""
    Write-Host "Built and installed $InstalledVersion from source to $InstallDir" -ForegroundColor Green
    Write-Host "  bf          -> $(Join-Path $InstallDir 'bf.exe')"
    Write-Host "  bf-analyzer -> $AnalyzerBin"
    if (-not $NoPath) {
        Write-Host "Both 'bf' and 'bf-analyzer' are now on your PATH."
    }
} finally {
    Pop-Location
}
