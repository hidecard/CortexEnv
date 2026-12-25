# Build a Windows zip package for CortexEnv (Phase 28, TODO 408).
#
# Usage (PowerShell, from the repo root, after a release build):
#   cargo build --release
#   packaging\windows\build-zip.ps1 [-BinDir target\release]
#                                   [-Version 0.1.0] [-Out target\packages]
#
# The zip contains the .exe binaries, README.md, and LICENSE.
# For an installer, see cortexenv.nsi (NSIS) in this directory.
param(
    [string]$BinDir = "target\release",
    [string]$Version = "",
    [string]$Out = "target\packages"
)
$ErrorActionPreference = "Stop"

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $Version) {
    $Version = (Select-String -Path (Join-Path $Root "Cargo.toml") `
        -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
}
$Binaries = @("cortexenv", "cortexenv-server", "cortexenv-supervisor",
              "cortexenv-js-helper", "cortexenv-wasm-helper", "cortexenv-mcp")
foreach ($bin in $Binaries) {
    $path = Join-Path $BinDir "$bin.exe"
    if (-not (Test-Path $path)) {
        throw "missing binary: $path (build first: cargo build --release)"
    }
}

$Name = "cortexenv-$Version-windows-x86_64"
$Stage = Join-Path ([System.IO.Path]::GetTempPath()) $Name
if (Test-Path $Stage) { Remove-Item -Recurse -Force $Stage }
New-Item -ItemType Directory -Force -Path $Stage | Out-Null
foreach ($bin in $Binaries) {
    Copy-Item (Join-Path $BinDir "$bin.exe") $Stage
}
Copy-Item (Join-Path $Root "README.md") $Stage
Copy-Item (Join-Path $Root "LICENSE") $Stage

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Zip = Join-Path $Out "$Name.zip"
if (Test-Path $Zip) { Remove-Item -Force $Zip }
Compress-Archive -Path $Stage -DestinationPath $Zip
Remove-Item -Recurse -Force $Stage
Write-Output $Zip
