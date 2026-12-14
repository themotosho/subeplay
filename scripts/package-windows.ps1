#Requires -Version 5.1
<#
.SYNOPSIS
    Builds a 100% portable Windows x64 folder & .zip for AeonFlux Player
    containing aeonflux-player.exe, libmpv-2.dll, and portable_data/.
#>
param(
    [string]$MpvLibDir = ""
)

$ErrorActionPreference = "Stop"
$RootDir = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$OutDir = Join-Path $RootDir "dist\AeonFluxPlayer-windows-x64"
$ZipPath = Join-Path $RootDir "dist\AeonFluxPlayer-windows-x64.zip"

if ([string]::IsNullOrWhiteSpace($MpvLibDir)) {
    if ($env:MPV_LIB_DIR) {
        $MpvLibDir = $env:MPV_LIB_DIR
    } else {
        $MpvLibDir = Join-Path $RootDir "libs\windows"
    }
}

$DllPath = Join-Path $MpvLibDir "libmpv-2.dll"
if (-not (Test-Path $DllPath)) {
    throw "Missing $DllPath. Download mpv-dev-x86_64 from shinchiro/mpv-winbuild-cmake and extract libmpv-2.dll + mpv.lib into $MpvLibDir (or set -MpvLibDir)."
}

$env:MPV_LIB_DIR = $MpvLibDir

Write-Host "==> Building release binary (Windows x64)..."
cargo build --release --manifest-path (Join-Path $RootDir "Cargo.toml")
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE"
}

if (Test-Path $OutDir) { Remove-Item -Recurse -Force $OutDir }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $OutDir "portable_data") | Out-Null

Copy-Item (Join-Path $RootDir "target\release\aeonflux-player.exe") -Destination $OutDir
Copy-Item $DllPath -Destination $OutDir

if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
Compress-Archive -Path "$OutDir\*" -DestinationPath $ZipPath

Write-Host "==> Done!"
Write-Host "    Portable folder: $OutDir"
Write-Host "    Portable zip:    $ZipPath"
