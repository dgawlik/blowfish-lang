<#
.SYNOPSIS
    Runs all Blowfish language examples under `tests/` (`run`, `golden`, `compile_fail`)
    and verifies exit codes, stdout/stderr expectations, golden IR snapshots, and compile-fail diagnostics.

.DESCRIPTION
    Supported inline directives inside `.bf` files:
      // @exit <code>        Expected process exit code (default: 0 for `run`/`golden`).
      // @stdout <line>      Expected stdout line (repeat for multi-line exact match).
      // @stderr <substring> Expected substring in stderr.
      // @error <substring>  For `compile_fail`: compilation must fail and emit `<substring>`.

.PARAMETER Filter
    Optional wildcard/substring filter matched against relative `.bf` paths (e.g. `*trap*`, `fib`).

.PARAMETER Release
    Build and run `bf` in `--release` mode.

.PARAMETER SkipBuild
    Skip `cargo build -p bf-cli` and use the existing `bf.exe`.

.PARAMETER ShowOutput
    Print captured stdout/stderr for passing tests too.
#>
[CmdletBinding()]
param(
    [string]$Filter = "",
    [switch]$Release,
    [switch]$SkipBuild,
    [switch]$ShowOutput
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$TestsDir = Join-Path $Root "tests"
$Utf8 = New-Object System.Text.UTF8Encoding($false)

# Ensure console can render UTF-8 characters cleanly when attached to a terminal.
try { [Console]::OutputEncoding = $Utf8 } catch { }

if (-not $SkipBuild) {
    Write-Host "Building bf-cli..." -ForegroundColor Cyan
    $buildArgs = @("build", "-p", "bf-cli")
    if ($Release) { $buildArgs += "--release" }
    Push-Location $Root
    try {
        & cargo @buildArgs
        if ($LASTEXITCODE -ne 0) {
            Write-Host "Build failed with exit code $LASTEXITCODE" -ForegroundColor Red
            exit $LASTEXITCODE
        }
    } finally {
        Pop-Location
    }
}

$ProfileDir = if ($Release) { "release" } else { "debug" }
$BfExe = Join-Path $Root "target\$ProfileDir\bf.exe"
if (-not (Test-Path $BfExe)) {
    Write-Host "ERROR: Could not find $BfExe. Run without -SkipBuild first." -ForegroundColor Red
    exit 1
}

function Invoke-Bf {
    param([string[]]$Arguments)
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $BfExe
    $psi.WorkingDirectory = $Root
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = $Utf8
    $psi.StandardErrorEncoding = $Utf8
    $quoted = $Arguments | ForEach-Object {
        if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ }
    }
    $psi.Arguments = ($quoted -join ' ')

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = [System.Diagnostics.Process]::Start($psi)
    $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
    $stderrTask = $proc.StandardError.ReadToEndAsync()
    $proc.WaitForExit()
    $sw.Stop()

    return [PSCustomObject]@{
        ExitCode = $proc.ExitCode
        Stdout   = ($stdoutTask.Result -replace "`r`n", "`n")
        Stderr   = ($stderrTask.Result -replace "`r`n", "`n")
        ElapsedMs = $sw.ElapsedMilliseconds
    }
}

function Parse-Directives {
    param([string]$FilePath)
    $content = [System.IO.File]::ReadAllText($FilePath, $Utf8)
    $lines = $content -split "`r?`n"

    $expectedExit = $null
    $expectedStdout = New-Object System.Collections.Generic.List[string]
    $expectedStderr = New-Object System.Collections.Generic.List[string]
    $expectedErrors = New-Object System.Collections.Generic.List[string]

    foreach ($line in $lines) {
        $t = $line.Trim()
        if ($t -match '^//\s*@exit\s+(-?\d+)$') {
            $expectedExit = [int]$Matches[1]
        } elseif ($t -match '^//\s*@stdout(?:\s+(.*))?$') {
            $val = if ($null -ne $Matches[1]) { $Matches[1] } else { "" }
            $expectedStdout.Add($val)
        } elseif ($t -match '^//\s*@stderr\s+(.+)$') {
            $expectedStderr.Add($Matches[1].Trim())
        } elseif ($t -match '^//\s*@error\s+(.+)$') {
            $expectedErrors.Add($Matches[1].Trim())
        }
    }

    return [PSCustomObject]@{
        Exit   = $expectedExit
        Stdout = $expectedStdout
        Stderr = $expectedStderr
        Errors = $expectedErrors
    }
}

function Get-RelativePath {
    param([string]$FullPath)
    return $FullPath.Substring($Root.Length + 1).Replace('\', '/')
}

$passed = 0
$failed = 0
$failures = New-Object System.Collections.Generic.List[object]

function Record-Result {
    param(
        [string]$Category,
        [string]$RelPath,
        [bool]$Ok,
        [int]$ExitCode,
        [long]$ElapsedMs,
        [string]$Detail,
        [string]$Stdout = "",
        [string]$Stderr = ""
    )
    if ($Ok) {
        $script:passed++
        Write-Host ("  [PASS] {0,-13} {1,-48} exit={2,-3} ({3,4} ms)" -f $Category, $RelPath, $ExitCode, $ElapsedMs) -ForegroundColor Green
        if ($ShowOutput) {
            if ($Stdout) { Write-Host "    stdout: $($Stdout.TrimEnd())" -ForegroundColor DarkGray }
            if ($Stderr) { Write-Host "    stderr: $($Stderr.TrimEnd())" -ForegroundColor DarkGray }
        }
    } else {
        $script:failed++
        Write-Host ("  [FAIL] {0,-13} {1,-48} exit={2,-3} ({3,4} ms)" -f $Category, $RelPath, $ExitCode, $ElapsedMs) -ForegroundColor Red
        Write-Host ("         -> {0}" -f $Detail) -ForegroundColor Yellow
        $script:failures.Add([PSCustomObject]@{
            Category = $Category
            Path     = $RelPath
            Detail   = $Detail
            Stdout   = $Stdout
            Stderr   = $Stderr
        })
    }
}

function Matches-Filter {
    param([string]$RelPath)
    if ([string]::IsNullOrWhiteSpace($Filter)) { return $true }
    if ($Filter.Contains('*') -or $Filter.Contains('?')) {
        return ($RelPath -like $Filter)
    }
    return ($RelPath.IndexOf($Filter, [System.StringComparison]::OrdinalIgnoreCase) -ge 0)
}

Write-Host ""
Write-Host "Running Blowfish language examples in tests/..." -ForegroundColor Cyan

# 1. tests/run/*.bf — Execute on Cranelift JIT and verify @exit, @stdout, @stderr
$runDir = Join-Path $TestsDir "run"
if (Test-Path $runDir) {
    $runFiles = Get-ChildItem -Path $runDir -Filter "*.bf" -File | Sort-Object Name
    foreach ($file in $runFiles) {
        $rel = Get-RelativePath $file.FullName
        if (-not (Matches-Filter $rel)) { continue }

        $dir = Parse-Directives $file.FullName
        $wantExit = if ($null -ne $dir.Exit) { $dir.Exit } else { 0 }
        $res = Invoke-Bf @("run", $file.FullName)

        $reasons = New-Object System.Collections.Generic.List[string]
        if ($res.ExitCode -ne $wantExit) {
            $reasons.Add("expected exit $wantExit, got $($res.ExitCode)")
        }
        if ($dir.Stdout.Count -gt 0) {
            $expectedText = ($dir.Stdout -join "`n") + "`n"
            if ($res.Stdout -ne $expectedText) {
                $reasons.Add("stdout mismatch (expected $($dir.Stdout.Count) lines)")
            }
        }
        foreach ($sub in $dir.Stderr) {
            if ($res.Stderr.IndexOf($sub, [System.StringComparison]::Ordinal) -lt 0) {
                $reasons.Add("stderr missing '$sub'")
            }
        }

        Record-Result -Category "run" -RelPath $rel -Ok ($reasons.Count -eq 0) `
            -ExitCode $res.ExitCode -ElapsedMs $res.ElapsedMs `
            -Detail ($reasons -join "; ") -Stdout $res.Stdout -Stderr $res.Stderr
    }
}

# 2. tests/golden/*.bf — Verify .perceus & .clif golden snapshots AND execute via `bf run`
$goldenDir = Join-Path $TestsDir "golden"
if (Test-Path $goldenDir) {
    $goldenFiles = Get-ChildItem -Path $goldenDir -Filter "*.bf" -File | Sort-Object Name
    foreach ($file in $goldenFiles) {
        $rel = Get-RelativePath $file.FullName
        if (-not (Matches-Filter $rel)) { continue }

        $reasons = New-Object System.Collections.Generic.List[string]
        $totalMs = 0L

        # Perceus IR snapshot
        $pRes = Invoke-Bf @("dump", "perceus", $file.FullName)
        $totalMs += $pRes.ElapsedMs
        $pGoldenPath = [System.IO.Path]::ChangeExtension($file.FullName, ".perceus")
        if ($pRes.ExitCode -ne 0) {
            $reasons.Add("bf dump perceus failed (exit $($pRes.ExitCode))")
        } elseif (Test-Path $pGoldenPath) {
            $pExpected = ([System.IO.File]::ReadAllText($pGoldenPath, $Utf8) -replace "`r`n", "`n")
            if ($pRes.Stdout -ne $pExpected) {
                $reasons.Add("Perceus IR golden mismatch vs $([System.IO.Path]::GetFileName($pGoldenPath))")
            }
        }

        # Pre-opt CLIF snapshot
        $cRes = Invoke-Bf @("dump", "clif", "--pass", "pre-opt", $file.FullName)
        $totalMs += $cRes.ElapsedMs
        $cGoldenPath = [System.IO.Path]::ChangeExtension($file.FullName, ".clif")
        if ($cRes.ExitCode -ne 0) {
            $reasons.Add("bf dump clif failed (exit $($cRes.ExitCode))")
        } elseif (Test-Path $cGoldenPath) {
            $cExpected = ([System.IO.File]::ReadAllText($cGoldenPath, $Utf8) -replace "`r`n", "`n")
            if ($cRes.Stdout -ne $cExpected) {
                $reasons.Add("CLIF IR golden mismatch vs $([System.IO.Path]::GetFileName($cGoldenPath))")
            }
        }

        # Also execute the golden example on Cranelift JIT
        $dir = Parse-Directives $file.FullName
        $wantExit = if ($null -ne $dir.Exit) { $dir.Exit } else { 0 }
        $rRes = Invoke-Bf @("run", $file.FullName)
        $totalMs += $rRes.ElapsedMs
        if ($rRes.ExitCode -ne $wantExit) {
            $reasons.Add("bf run expected exit $wantExit, got $($rRes.ExitCode)")
        }

        Record-Result -Category "golden+run" -RelPath $rel -Ok ($reasons.Count -eq 0) `
            -ExitCode $rRes.ExitCode -ElapsedMs $totalMs `
            -Detail ($reasons -join "; ") -Stdout $rRes.Stdout -Stderr $rRes.Stderr
    }
}

# 3. tests/compile_fail/*.bf — Must fail compilation and emit every `// @error` diagnostic
$cfDir = Join-Path $TestsDir "compile_fail"
if (Test-Path $cfDir) {
    $cfFiles = Get-ChildItem -Path $cfDir -Filter "*.bf" -File | Sort-Object Name
    foreach ($file in $cfFiles) {
        $rel = Get-RelativePath $file.FullName
        if (-not (Matches-Filter $rel)) { continue }

        $dir = Parse-Directives $file.FullName
        $res = Invoke-Bf @("dump", "perceus", $file.FullName)
        $reasons = New-Object System.Collections.Generic.List[string]

        if ($res.ExitCode -eq 0) {
            $reasons.Add("expected compile error, but compilation succeeded")
        }
        if ($dir.Errors.Count -eq 0) {
            $reasons.Add("missing '// @error <CODE>' directive")
        } else {
            foreach ($errCode in $dir.Errors) {
                if ($res.Stderr.IndexOf($errCode, [System.StringComparison]::Ordinal) -lt 0) {
                    $reasons.Add("stderr missing expected error '$errCode'")
                }
            }
        }

        Record-Result -Category "compile_fail" -RelPath $rel -Ok ($reasons.Count -eq 0) `
            -ExitCode $res.ExitCode -ElapsedMs $res.ElapsedMs `
            -Detail ($reasons -join "; ") -Stdout $res.Stdout -Stderr $res.Stderr
    }
}

$total = $passed + $failed
Write-Host ""
if ($failed -eq 0) {
    Write-Host "Summary: $passed / $total passed, 0 failed." -ForegroundColor Green
    exit 0
} else {
    Write-Host "Summary: $passed / $total passed, $failed failed." -ForegroundColor Red
    Write-Host ""
    Write-Host "Failure details:" -ForegroundColor Yellow
    foreach ($f in $failures) {
        Write-Host "  [$($f.Category)] $($f.Path): $($f.Detail)" -ForegroundColor Red
        if ($f.Stdout) { Write-Host "    stdout:`n$($f.Stdout.TrimEnd())" -ForegroundColor DarkGray }
        if ($f.Stderr) { Write-Host "    stderr:`n$($f.Stderr.TrimEnd())" -ForegroundColor DarkGray }
    }
    exit 1
}
