<#
.SYNOPSIS
    Builds SaveVault for Windows and packs it into dist/SaveVault-<version>-windows-x86_64.zip.

.DESCRIPTION
    Runs `cargo build --release` for the save_game_manager binary and zips it together with the
    README, licence and third-party notices. The mouse-look bridge is Linux-only and is not
    included. Run on Windows with the Rust toolchain installed (https://rustup.rs).

.PARAMETER SkipCargoBuild
    Reuse an existing target\release\save_game_manager.exe instead of building it.

.PARAMETER Output
    Path of the zip to write (default: dist\SaveVault-<version>-windows-x86_64.zip).

.EXAMPLE
    pwsh scripts\build_windows.ps1
#>
param(
    [switch]$SkipCargoBuild,
    [string]$Output
)

$ErrorActionPreference = 'Stop'
$ProjectDir = Split-Path -Parent $PSScriptRoot
$CargoToml = Join-Path $ProjectDir 'Cargo.toml'
$Version = (Select-String -Path $CargoToml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $Output) {
    $Output = Join-Path $ProjectDir "dist\SaveVault-$Version-windows-x86_64.zip"
}

if (-not $SkipCargoBuild) {
    Write-Host "==> Building release binary (cargo build --release)..."
    cargo build --release --bin save_game_manager --manifest-path $CargoToml
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
}

$Exe = Join-Path $ProjectDir 'target\release\save_game_manager.exe'
if (-not (Test-Path $Exe)) { throw "Release binary not found at $Exe; run without -SkipCargoBuild." }

$Stage = Join-Path $ProjectDir "target\windows\SaveVault-$Version"
if (Test-Path $Stage) { Remove-Item -Recurse -Force $Stage }
New-Item -ItemType Directory -Force -Path $Stage | Out-Null

Write-Host "==> Staging $Stage..."
Copy-Item $Exe (Join-Path $Stage 'save_game_manager.exe')
foreach ($doc in 'README.md', 'LICENSE', 'THIRD_PARTY_NOTICES.md') {
    Copy-Item (Join-Path $ProjectDir $doc) $Stage
}

New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Output) | Out-Null
Write-Host "==> Packing $Output..."
Compress-Archive -Path (Join-Path $Stage '*') -DestinationPath $Output -Force
Get-Item $Output | Format-Table Name, Length
