# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
# Refresh both native libraries, assemble the regular app and verify its contents.
# This script does not access connected devices or create signing credentials.
[CmdletBinding()]
param(
    [string]$DevEcoHome = "",
    [string]$Python = "python",
    [switch]$Offline,
    [switch]$Signed
)
$ErrorActionPreference = "Stop"
$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
if (-not $DevEcoHome -and $env:DEVECO_SDK_HOME) {
    $DevEcoHome = Split-Path -Parent $env:DEVECO_SDK_HOME
}
if (-not $DevEcoHome) { throw "Supply -DevEcoHome or set DEVECO_SDK_HOME" }
$DevEcoHome = (Resolve-Path -LiteralPath $DevEcoHome).Path
$Ohpm = Join-Path $DevEcoHome "tools\ohpm\bin\ohpm.bat"
$Hvigor = Join-Path $DevEcoHome "tools\hvigor\bin\hvigorw.bat"
foreach ($Tool in @($Ohpm, $Hvigor)) {
    if (-not (Test-Path -LiteralPath $Tool -PathType Leaf)) { throw "Not found: $Tool" }
}
$Original = @{}
$Variables = @("PATH", "DEVECO_SDK_HOME", "JAVA_HOME")
foreach ($Arch in @("x86_64", "aarch64")) {
    $Target = $Arch + "_unknown_linux_ohos"
    $Variables += "CC_$Target", "AR_$Target", ("CARGO_TARGET_" + $Target.ToUpperInvariant() + "_LINKER")
}
foreach ($Name in $Variables) {
    $Original[$Name] = [Environment]::GetEnvironmentVariable($Name, "Process")
}
function Invoke-ZTransferBuildTool {
    param([string]$Command, [string[]]$Options)
    & $Command @Options
    if ($LASTEXITCODE -ne 0) { throw "$Command failed with exit code $LASTEXITCODE" }
}
Push-Location -LiteralPath $Root
try {
    $env:DEVECO_SDK_HOME = Join-Path $DevEcoHome "sdk"
    $env:JAVA_HOME = Join-Path $DevEcoHome "jbr"
    $env:PATH = "$DevEcoHome\tools\node;$DevEcoHome\tools\ohpm\bin;$DevEcoHome\tools\hvigor\bin;$DevEcoHome\jbr\bin;" + $env:PATH
    & (Join-Path $PSScriptRoot "build-harmony-rust-napi.ps1") -Abi all -Offline:$Offline -SdkRoot $env:DEVECO_SDK_HOME
    if ($LASTEXITCODE -ne 0) { throw "Native build failed" }
    Set-Location -LiteralPath (Join-Path $Root "apps\harmony")
    Invoke-ZTransferBuildTool $Ohpm @("install")
    Invoke-ZTransferBuildTool $Hvigor @("assembleHap", "--mode", "module", "-p", "product=default",
        "-p", "buildMode=debug", "--no-daemon")
    $Checks = @("-I", "-B", "-X", "utf8", (Join-Path $PSScriptRoot "verify-hap.py"))
    if ($Signed) { $Checks += "--signed", "--sdk", $env:DEVECO_SDK_HOME }
    Invoke-ZTransferBuildTool $Python $Checks
} finally {
    foreach ($Name in $Original.Keys) {
        [Environment]::SetEnvironmentVariable($Name, $Original[$Name], "Process")
    }
    Pop-Location
}
