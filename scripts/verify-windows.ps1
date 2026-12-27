# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Default verification never binds to a physical interface. Opt in only on
# a test LAN. The optional WebView smoke test uses its own throwaway profile.

[CmdletBinding()]
param(
    [switch]$Offline,
    [switch]$IncludeLan,
    [switch]$Release,
    [switch]$BrowserUI,
    [switch]$SelfCheck,
    [string]$Python = "python"
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
$Core = Join-Path $RepoRoot "core\Cargo.toml"
$Desktop = Join-Path $RepoRoot "apps\windows\src-tauri\Cargo.toml"
$OriginalOffline = $env:CARGO_NET_OFFLINE
$OriginalTemp = $env:TEMP
$OriginalTmp = $env:TMP
$OriginalThreads = $env:RUST_TEST_THREADS

function Invoke-ZTransferCheck {
    param([string]$Program, [string[]]$Options)
    & $Program @Options
    if ($LASTEXITCODE -ne 0) {
        throw "Failed ($LASTEXITCODE) $Program $($Options -join ' ')"
    }
}

function Get-ZTransferTarget {
    param([string]$Manifest)
    $Raw = & cargo metadata --locked --no-deps --format-version 1 --manifest-path $Manifest
    if ($LASTEXITCODE -ne 0) { throw "Cannot determine Cargo output directory" }
    return ($Raw | ConvertFrom-Json).target_directory
}

function Invoke-ZTransferSelfCheck {
    param([string]$Executable)
    $Scratch = Join-Path $RepoRoot ("test-artifacts\self-check-" + [guid]::NewGuid().ToString("N"))
    $Paths = @{
        LOCALAPPDATA = (Join-Path $Scratch "Local")
        APPDATA = (Join-Path $Scratch "Roaming")
        USERPROFILE = (Join-Path $Scratch "Profile")
        WEBVIEW2_USER_DATA_FOLDER = (Join-Path $Scratch "WebView")
    }
    $Saved = @{}
    foreach ($Name in $Paths.Keys) {
        $Saved[$Name] = [Environment]::GetEnvironmentVariable($Name, "Process")
    }
    try {
        foreach ($Name in $Paths.Keys) {
            New-Item -ItemType Directory -Path $Paths[$Name] -Force | Out-Null
            [Environment]::SetEnvironmentVariable($Name, $Paths[$Name], "Process")
        }
        $Log = Join-Path $Scratch "startup.log"
        $Process = Start-Process -FilePath $Executable -ArgumentList "--self-check" -WindowStyle Hidden -PassThru -WorkingDirectory $Scratch -RedirectStandardError $Log
        if (-not $Process.WaitForExit(30000)) {
            throw "Startup did not finish in 30 seconds. Test PID $($Process.Id), log $Log"
        }
        $Process.Refresh()
        $Lines = Get-Content -LiteralPath $Log -Raw
        if ($Process.ExitCode -ne 0 -or $Lines -notmatch "startup, state and UI ready" -or $Lines -notmatch "engine shut down") {
            throw "Self-check failed ($($Process.ExitCode)). Inspect $Log"
        }
        Write-Host "WebView ready and engine stopped. Log $Log"
    } finally {
        foreach ($Name in $Paths.Keys) {
            [Environment]::SetEnvironmentVariable($Name, $Saved[$Name], "Process")
        }
    }
}

Push-Location -LiteralPath $RepoRoot
try {
    # Rust tests create real application profiles. The 64-bit offset test
    # can allocate many GiB on a non-sparse volume. Keep all scratch data
    # beside the build so it does not exhaust a small Windows system disk.
    $Scratch = Join-Path $RepoRoot "test-artifacts\windows-temp"
    New-Item -ItemType Directory -Path $Scratch -Force | Out-Null
    $env:TMP = $Scratch
    $env:TEMP = $Scratch
    if (-not $OriginalThreads) { $env:RUST_TEST_THREADS = "4" }
    Write-Host "Test files in $Scratch. Rust test threads $env:RUST_TEST_THREADS"
    if ($Offline) { $env:CARGO_NET_OFFLINE = "true" }
    Invoke-ZTransferCheck "rustc" @("--version")
    Invoke-ZTransferCheck "cargo" @("--version")
    Invoke-ZTransferCheck "node" @("--version")

    Write-Host "Checking core formatting and lint"
    Invoke-ZTransferCheck "cargo" @("fmt","--all","--manifest-path",$Core,"--","--check")
    Invoke-ZTransferCheck "cargo" @("clippy","--locked","--workspace","--all-targets","--manifest-path",$Core,"--","-D","warnings")
    $Tests = @("test","--locked","--workspace","--no-fail-fast","--manifest-path",$Core)
    if (-not $IncludeLan) {
        Write-Host "Loopback only. Skipping one LAN multicast test. Use -IncludeLan on a test network."
        $Tests += @("--","--skip","test_three_tier_visibility_and_lan_discovery")
    }
    Invoke-ZTransferCheck "cargo" $Tests

    Write-Host "Checking desktop Rust and presentation tests"
    Invoke-ZTransferCheck "cargo" @("fmt","--manifest-path",$Desktop,"--","--check")
    Invoke-ZTransferCheck "cargo" @("clippy","--locked","--all-targets","--manifest-path",$Desktop,"--","-D","warnings")
    Invoke-ZTransferCheck "cargo" @("test","--locked","--manifest-path",$Desktop)
    foreach ($File in Get-ChildItem -LiteralPath "apps\windows\ui" -File -Filter "*.js") {
        Invoke-ZTransferCheck "node" @("--check",$File.FullName)
    }
    $DesktopTests = @(Get-ChildItem -LiteralPath "apps\windows\tests" -File -Filter "*.test.js" | ForEach-Object { $_.FullName })
    $MobileTests = @(Get-ChildItem -LiteralPath "apps\harmony\tests" -File -Filter "*.test.mjs" | ForEach-Object { $_.FullName })
    if (-not $DesktopTests.Count -or -not $MobileTests.Count) { throw "Missing JS or ArkTS tests" }
    Invoke-ZTransferCheck "node" (@("--test") + $DesktopTests)
    Invoke-ZTransferCheck "node" (@("--test") + $MobileTests)

    if ($BrowserUI) {
        Invoke-ZTransferCheck "cargo" @("build","--locked","--manifest-path",$Core,"-p","ztransfer-core","--example","qr_interop")
        $QR = Join-Path (Get-ZTransferTarget $Core) "debug\examples\qr_interop.exe"
        Invoke-ZTransferCheck $Python @("-B","-X","utf8","apps\windows\tests\browser_ui.py","--qr-tool",$QR)
    }
    $Build = @("build","--locked","--manifest-path",$Desktop)
    $Mode = "debug"
    if ($Release) {
        $Build += "--release"
        $Mode = "release"
    }
    Invoke-ZTransferCheck "cargo" $Build
    $Executable = Join-Path (Get-ZTransferTarget $Desktop) "$Mode\ztransfer-windows.exe"
    if (-not (Test-Path -LiteralPath $Executable -PathType Leaf)) { throw "Missing $Executable" }
    Get-FileHash -LiteralPath $Executable -Algorithm SHA256
    if ($SelfCheck) { Invoke-ZTransferSelfCheck $Executable }
    Write-Host "Requested Windows checks passed" -ForegroundColor Green
} finally {
    $env:TEMP = $OriginalTemp
    $env:TMP = $OriginalTmp
    $env:RUST_TEST_THREADS = $OriginalThreads
    $env:CARGO_NET_OFFLINE = $OriginalOffline
    Pop-Location
}
