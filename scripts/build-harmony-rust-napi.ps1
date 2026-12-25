# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Cross-compile libztransfer_napi.so (arm64-v8a + x86_64) on Windows using DevEco Studio's NDK.

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path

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

$RawCandidates = @(
    $env:DEVECO_SDK_HOME,
    "C:\Program Files\Huawei\DevEco Studio\sdk",
    "D:\Program Files\Huawei\DevEco Studio\sdk",
    "E:\Program Files\Huawei\DevEco Studio\sdk",
    "$env:LOCALAPPDATA\Huawei\Sdk"
)

# Force array wrapping so PowerShell 5.1 does not unwrap a single string match into char indexing.
$Candidates = @($RawCandidates | Where-Object {
    $_ -and (Test-Path (Join-Path $_ "default\openharmony\native\llvm\bin\clang.exe"))
})

if ($Candidates.Count -eq 0) {
    throw "DevEco Studio OHOS NDK clang.exe not found. Set `$env:DEVECO_SDK_HOME to your DevEco Studio 'sdk' directory (containing default\openharmony\native\llvm\bin\clang.exe)."
}

$SdkRoot = $Candidates[0]
$NativeRoot = Join-Path $SdkRoot "default\openharmony\native"
$NdkLlvm = Join-Path $NativeRoot "llvm\bin"
$Sysroot = Join-Path $NativeRoot "sysroot"
$ClangExe = Join-Path $NdkLlvm "clang.exe"
$ArExe = Join-Path $NdkLlvm "llvm-ar.exe"

Write-Host "Using DevEco Studio SDK: $SdkRoot" -ForegroundColor Cyan

Invoke-Native "rustup" @("target", "add", "aarch64-unknown-linux-ohos", "x86_64-unknown-linux-ohos")

# Write space-safe ASCII .cmd wrappers under core\target\ohos-wrappers so cc-rs and cargo
# handle DevEco Studio paths containing spaces (e.g. "C:\Program Files\Huawei\DevEco Studio\sdk").
$WrapperDir = Join-Path $RepoRoot "core\target\ohos-wrappers"
New-Item -ItemType Directory -Force -Path $WrapperDir | Out-Null

$ArWrapper = Join-Path $WrapperDir "ohos-llvm-ar.cmd"
Set-Content -Path $ArWrapper -Encoding Ascii -Value "@echo off`r`n`"$ArExe`" %*"

$LibsOut = Join-Path $RepoRoot "apps\harmony\entry\libs"

function Build-Abi($Target, $ClangTriple, $Abi) {
    Write-Host "=== Building libztransfer_napi.so for $Abi ($Target) ===" -ForegroundColor Cyan
    $TargetUnder = $Target.Replace("-", "_")
    $TargetUpper = $TargetUnder.ToUpper()

    $CcWrapper = Join-Path $WrapperDir "$Target-clang.cmd"
    $CcScript = "@echo off`r`n`"$ClangExe`" -target $ClangTriple `"--sysroot=$Sysroot`" -D__MUSL__ %*"
    Set-Content -Path $CcWrapper -Encoding Ascii -Value $CcScript

    [Environment]::SetEnvironmentVariable("CC_$TargetUnder", $CcWrapper, "Process")
    [Environment]::SetEnvironmentVariable("AR_$TargetUnder", $ArWrapper, "Process")
    [Environment]::SetEnvironmentVariable("CARGO_TARGET_${TargetUpper}_LINKER", $CcWrapper, "Process")

    Invoke-Native "cargo" @("build", "--release", "--manifest-path", "$RepoRoot\core\Cargo.toml", "-p", "ztransfer-ohos-napi", "--target", $Target)
    $OutDir = Join-Path $LibsOut $Abi
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    Copy-Item "$RepoRoot\core\target\$Target\release\libztransfer_napi.so" (Join-Path $OutDir "libztransfer_napi.so") -Force
}

Build-Abi "aarch64-unknown-linux-ohos" "aarch64-linux-ohos" "arm64-v8a"
Build-Abi "x86_64-unknown-linux-ohos" "x86_64-linux-ohos" "x86_64"

Write-Host "`nHarmonyOS Rust N-API libraries built cleanly into apps\harmony\entry\libs." -ForegroundColor Green
