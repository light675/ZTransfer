# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Local Windows verification script for ZTransfer core + Windows Tauri client.

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")

function Invoke-Native {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [Parameter(Mandatory = $true)][string[]]$Arguments
    )
    & $FilePath @Arguments
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Command failed (exit code $LASTEXITCODE): $FilePath $($Arguments -join ' ')" -ForegroundColor Red
        exit $LASTEXITCODE
    }
}

Write-Host "=== ZTransfer Windows Verification ===" -ForegroundColor Cyan
$Commit = & git -C $RepoRoot rev-parse --short HEAD 2>$null
if ($Commit) { Write-Host "Commit: $Commit" }
Invoke-Native "rustc" @("--version")
Invoke-Native "cargo" @("--version")

Write-Host "`n[1/4] Checking Rust core formatting and clippy..." -ForegroundColor Yellow
Invoke-Native "cargo" @("fmt", "--check", "--manifest-path", "$RepoRoot\core\Cargo.toml")
Invoke-Native "cargo" @("clippy", "--all-targets", "--manifest-path", "$RepoRoot\core\Cargo.toml", "--", "-D", "warnings")

Write-Host "`n[2/4] Running Rust core & multi-process recovery tests on Windows..." -ForegroundColor Yellow
Invoke-Native "cargo" @("test", "--manifest-path", "$RepoRoot\core\Cargo.toml")

Write-Host "`n[3/4] Checking Windows Tauri backend compilation (WinRT BLE/Wi-Fi Direct + Tauri)..." -ForegroundColor Yellow
Invoke-Native "cargo" @("check", "--manifest-path", "$RepoRoot\apps\windows\src-tauri\Cargo.toml")

Write-Host "`n[4/4] Building Windows desktop client (debug)..." -ForegroundColor Yellow
Invoke-Native "cargo" @("build", "--manifest-path", "$RepoRoot\apps\windows\src-tauri\Cargo.toml")

Write-Host "`nWindows verification PASSED." -ForegroundColor Green
