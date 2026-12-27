# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Creates an unsigned lab HAP and a matching local peer. No device is accessed.
[CmdletBinding()]
param(
    [string]$DevEcoHome = "",
    [string]$Python = "python",
    [switch]$Offline,
    [switch]$SimulateHotspot
)
$ErrorActionPreference = "Stop"
$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
if (-not $DevEcoHome -and $env:DEVECO_SDK_HOME) {
    $DevEcoHome = Split-Path -Parent $env:DEVECO_SDK_HOME
}
if (-not $DevEcoHome) { throw "Supply -DevEcoHome pointing to DevEco Studio" }
$DevEcoHome = (Resolve-Path -LiteralPath $DevEcoHome).Path
$Ohpm = Join-Path $DevEcoHome "tools\ohpm\bin\ohpm.bat"
$Hvigor = Join-Path $DevEcoHome "tools\hvigor\bin\hvigorw.bat"
foreach ($Tool in @($Ohpm, $Hvigor)) {
    if (-not (Test-Path -LiteralPath $Tool -PathType Leaf)) { throw "Not found: $Tool" }
}
$Original = @{}
foreach ($Name in "PATH", "DEVECO_SDK_HOME", "JAVA_HOME", "CC_x86_64_unknown_linux_ohos",
                   "AR_x86_64_unknown_linux_ohos", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_OHOS_LINKER") {
    $Original[$Name] = [Environment]::GetEnvironmentVariable($Name, "Process")
}

function Invoke-ZTransferTool {
    param([string]$Command, [string[]]$Options)
    & $Command @Options
    if ($LASTEXITCODE -ne 0) { throw "$Command failed with exit code $LASTEXITCODE" }
}

Push-Location -LiteralPath $Root
try {
    $Options = @()
    if ($SimulateHotspot) { $Options += "--simulate-hotspot" }
    $Name = & $Python -I -B -X utf8 (Join-Path $PSScriptRoot "emulator\prepare.py") @Options
    if ($LASTEXITCODE -ne 0 -or $Name -notmatch '^emulator-[a-z0-9_-]+$') {
        throw "Could not prepare the isolated HarmonyOS project"
    }
    $Project = (Resolve-Path -LiteralPath (Join-Path $Root "test-artifacts\$Name")).Path
    $env:DEVECO_SDK_HOME = Join-Path $DevEcoHome "sdk"
    $env:JAVA_HOME = Join-Path $DevEcoHome "jbr"
    $env:PATH = "$DevEcoHome\tools\node;$DevEcoHome\tools\ohpm\bin;$DevEcoHome\tools\hvigor\bin;$DevEcoHome\jbr\bin;" + $env:PATH
    Write-Host "Isolated project $Project"
    & (Join-Path $PSScriptRoot "build-harmony-rust-napi.ps1") -Abi x86_64 -Offline:$Offline -SdkRoot $env:DEVECO_SDK_HOME -LibsOutput (Join-Path $Project "entry\libs")
    if ($LASTEXITCODE -ne 0) { throw "Native library failed to build" }
    $PeerOptions = @("build", "--release", "--locked", "--manifest-path", "core\Cargo.toml",
        "--target-dir", "core\target", "-p", "ztransfer-ohos-napi", "--example", "stdio_peer")
    if ($Offline) { $PeerOptions += "--offline" }
    Invoke-ZTransferTool "cargo" $PeerOptions
    Set-Location -LiteralPath $Project
    Invoke-ZTransferTool $Ohpm @("install")
    Invoke-ZTransferTool $Hvigor @("assembleHap", "--mode", "module", "-p", "product=default",
        "-p", "buildMode=debug", "--no-daemon")
    $Hap = Join-Path $Project "entry\build\default\outputs\default\entry-default-unsigned.hap"
    $Peer = Join-Path $Root "core\target\release\examples\stdio_peer.exe"
    foreach ($Output in @($Hap, $Peer)) {
        Write-Host ("{0}  {1}" -f (Get-FileHash -LiteralPath $Output -Algorithm SHA256).Hash, $Output)
    }
    Write-Host "Built org.ztransfer.harmony.lab only. Pass --project test-artifacts\$Name to scripts\verify-emulator.py."
} finally {
    foreach ($Name in $Original.Keys) {
        [Environment]::SetEnvironmentVariable($Name, $Original[$Name], "Process")
    }
    Pop-Location
}
