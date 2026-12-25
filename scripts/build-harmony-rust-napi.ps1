# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Cross-compile libztransfer_napi.so (arm64-v8a + x86_64) on Windows using DevEco Studio's NDK.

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

$Candidates = @(
    $env:DEVECO_SDK_HOME,
    "C:\Program Files\Huawei\DevEco Studio\sdk",
    "$env:LOCALAPPDATA\Huawei\Sdk"
) | Where-Object { $_ -and (Test-Path $_) }

if (-not $Candidates) {
    throw "DevEco Studio SDK not found. Set DEVECO_SDK_HOME to your DevEco Studio sdk directory."
}

$SdkRoot = $Candidates[0]
$NdkLlvm = Join-Path $SdkRoot "default\openharmony\native\llvm\bin"
if (-not (Test-Path (Join-Path $NdkLlvm "clang.exe"))) {
    throw "OHOS NDK clang.exe not found under $NdkLlvm"
}

Invoke-Native "rustup" @("target", "add", "aarch64-unknown-linux-ohos", "x86_64-unknown-linux-ohos")

$LibsOut = Join-Path $RepoRoot "apps\harmony\entry\libs"

function Build-Abi($Target, $Abi, $ClangWrapper) {
    Write-Host "=== Building libztransfer_napi.so for $Abi ($Target) ===" -ForegroundColor Cyan
    $TargetUnder = $Target.Replace("-", "_")
    $TargetUpper = $TargetUnder.ToUpper()
    $CcPath = Join-Path $NdkLlvm $ClangWrapper
    $ArPath = Join-Path $NdkLlvm "llvm-ar.exe"

    [Environment]::SetEnvironmentVariable("CC_$TargetUnder", $CcPath, "Process")
    [Environment]::SetEnvironmentVariable("AR_$TargetUnder", $ArPath, "Process")
    [Environment]::SetEnvironmentVariable("CARGO_TARGET_${TargetUpper}_LINKER", $CcPath, "Process")

    Invoke-Native "cargo" @("build", "--release", "--manifest-path", "$RepoRoot\core\Cargo.toml", "-p", "ztransfer-ohos-napi", "--target", $Target)
    $OutDir = Join-Path $LibsOut $Abi
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    Copy-Item "$RepoRoot\core\target\$Target\release\libztransfer_napi.so" (Join-Path $OutDir "libztransfer_napi.so") -Force
}

Build-Abi "aarch64-unknown-linux-ohos" "arm64-v8a" "aarch64-unknown-linux-ohos-clang.cmd"
Build-Abi "x86_64-unknown-linux-ohos" "x86_64" "x86_64-unknown-linux-ohos-clang.cmd"

Write-Host "`nHarmonyOS Rust N-API libraries built cleanly into apps\harmony\entry\libs." -ForegroundColor Green
