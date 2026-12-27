# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Cross-compile libztransfer_napi.so (arm64-v8a + x86_64) on Windows using DevEco Studio's NDK.

param(
    [string]$SdkRoot = "",
    [ValidateSet("all", "x86_64", "arm64-v8a")]
    [string]$Abi = "all",
    [switch]$Offline,
    [string]$LibsOutput = ""
)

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

function Resolve-OhosNativeRoot {
    param([string]$BaseDir)
    if (-not $BaseDir -or -not (Test-Path $BaseDir)) {
        return $null
    }
    $DirectChecks = @(
        (Join-Path $BaseDir "default\openharmony\native"),
        (Join-Path $BaseDir "openharmony\native"),
        (Join-Path $BaseDir "native"),
        $BaseDir
    )
    foreach ($dir in $DirectChecks) {
        if ((Test-Path (Join-Path $dir "llvm\bin\clang.exe")) -and (Test-Path (Join-Path $dir "sysroot"))) {
            return (Resolve-Path $dir).Path
        }
    }
    $SubDirs = @(Get-ChildItem -Path $BaseDir -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending)
    foreach ($sub in $SubDirs) {
        foreach ($rel in @("openharmony\native", "native")) {
            $dir = Join-Path $sub.FullName $rel
            if ((Test-Path (Join-Path $dir "llvm\bin\clang.exe")) -and (Test-Path (Join-Path $dir "sysroot"))) {
                return (Resolve-Path $dir).Path
            }
        }
    }
    return $null
}

function Get-LocalPropertiesSdkPaths {
    param([string]$PropsPath)
    $Found = @()
    if (-not (Test-Path $PropsPath)) {
        return $Found
    }
    foreach ($line in (Get-Content -Path $PropsPath -ErrorAction SilentlyContinue)) {
        if ($line -match '^\s*(hwsdk\.dir|sdk\.dir)\s*=\s*(.+)$') {
            $val = $Matches[2].Trim() -replace '\\\\', '\' -replace '\\:', ':'
            if ($val) { $Found += $val }
        }
    }
    return $Found
}

function Get-RegistryDevEcoSdkPaths {
    $Found = @()
    $RegRoots = @(
        "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*",
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*",
        "HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*"
    )
    foreach ($reg in $RegRoots) {
        $items = @(Get-ItemProperty -Path $reg -ErrorAction SilentlyContinue | Where-Object {
            $_.DisplayName -like "*DevEco*" -and $_.InstallLocation
        })
        foreach ($item in $items) {
            $Found += (Join-Path $item.InstallLocation "sdk")
            $Found += $item.InstallLocation
        }
    }
    return $Found
}

$RawCandidates = @()
if ($SdkRoot) { $RawCandidates += $SdkRoot }
if ($env:DEVECO_SDK_HOME) { $RawCandidates += $env:DEVECO_SDK_HOME }
if ($env:HOS_SDK_HOME) { $RawCandidates += $env:HOS_SDK_HOME }
if ($env:OHOS_SDK_HOME) { $RawCandidates += $env:OHOS_SDK_HOME }
$RawCandidates += @(Get-LocalPropertiesSdkPaths (Join-Path $RepoRoot "apps\harmony\local.properties"))
$RawCandidates += @(Get-RegistryDevEcoSdkPaths)
$RawCandidates += @(
    "C:\Program Files\Huawei\DevEco Studio\sdk",
    "$env:LOCALAPPDATA\Huawei\Sdk"
)

$NativeRoot = $null
foreach ($cand in $RawCandidates) {
    $resolved = Resolve-OhosNativeRoot -BaseDir $cand
    if ($resolved) {
        $NativeRoot = $resolved
        break
    }
}

if (-not $NativeRoot) {
    throw "HarmonyOS/OpenHarmony NDK (llvm\bin\clang.exe + sysroot) not found. Pass -SdkRoot <path> or set `$env:DEVECO_SDK_HOME to your HarmonyOS SDK directory."
}

$NdkLlvm = Join-Path $NativeRoot "llvm\bin"
$Sysroot = Join-Path $NativeRoot "sysroot"
$ClangExe = Join-Path $NdkLlvm "clang.exe"
$ArExe = Join-Path $NdkLlvm "llvm-ar.exe"

Write-Host "Using OHOS Native NDK: $NativeRoot" -ForegroundColor Cyan

$Targets = @(
    @{ Triple = "aarch64-unknown-linux-ohos"; Clang = "aarch64-linux-ohos"; Name = "arm64-v8a" },
    @{ Triple = "x86_64-unknown-linux-ohos"; Clang = "x86_64-linux-ohos"; Name = "x86_64" }
) | Where-Object { $Abi -eq "all" -or $_.Name -eq $Abi }
$Installed = @(& rustup target list --installed)
if ($LASTEXITCODE -ne 0) { throw "Cannot list Rust targets" }
foreach ($Item in $Targets) {
    if ($Item.Triple -notin $Installed) {
        if ($Offline) { throw "Missing target. Run rustup target add $($Item.Triple) with network access first." }
        Invoke-Native "rustup" @("target", "add", $Item.Triple)
    }
}

# Write space-safe ASCII .cmd wrappers under core\target\ohos-wrappers so cc-rs and cargo
# handle SDK paths containing spaces cleanly.
$WrapperDir = Join-Path $RepoRoot "core\target\ohos-wrappers"
New-Item -ItemType Directory -Force -Path $WrapperDir | Out-Null

$ArWrapper = Join-Path $WrapperDir "ohos-llvm-ar.cmd"
Set-Content -Path $ArWrapper -Encoding Ascii -Value "@echo off`r`n`"$ArExe`" %*"

$LibsOut = if ($LibsOutput) {
    [System.IO.Path]::GetFullPath($LibsOutput)
} else {
    Join-Path $RepoRoot "apps\harmony\entry\libs"
}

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

    $Build = @("build", "--locked", "--release", "--manifest-path", "$RepoRoot\core\Cargo.toml",
        "--target-dir", "$RepoRoot\core\target", "-p", "ztransfer-ohos-napi", "--target", $Target)
    if ($Offline) { $Build += "--offline" }
    Invoke-Native "cargo" $Build
    $OutDir = Join-Path $LibsOut $Abi
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    Copy-Item "$RepoRoot\core\target\$Target\release\libztransfer_napi.so" (Join-Path $OutDir "libztransfer_napi.so") -Force
}

foreach ($Item in $Targets) {
    Build-Abi $Item.Triple $Item.Clang $Item.Name
}
Write-Host "HarmonyOS Rust N-API libraries built into $LibsOut" -ForegroundColor Green
