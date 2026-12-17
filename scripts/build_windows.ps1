<#
.SYNOPSIS
    Builds SaveVault for Windows and packs it into dist/SaveVault-<version>-windows-x86_64.zip.

.DESCRIPTION
    Runs `cargo build --release` for the save_game_manager binary and zips it together with the
    README, licence and third-party notices. The mouse-look bridge is Linux-only and is not
    included. Run on Windows with the Rust toolchain installed (https://rustup.rs).

    MinGit (Git for Windows' minimal git for applications) goes into a git folder next to the
    exe, so users need no git of their own. Its version and SHA-256 are pinned below; the zip
    is downloaded from Git for Windows' GitHub release once and kept in target\windows.

.PARAMETER SkipCargoBuild
    Reuse an existing target\release\save_game_manager.exe instead of building it.

.PARAMETER Output
    Path of the zip to write (default: dist\SaveVault-<version>-windows-x86_64.zip).

.PARAMETER MinGitZip
    Use this MinGit zip instead of downloading it (for offline builds). It must still match the
    pinned SHA-256.

.EXAMPLE
    pwsh scripts\build_windows.ps1
#>
param(
    [switch]$SkipCargoBuild,
    [string]$Output,
    [string]$MinGitZip
)

# Bump all three together for a new Git for Windows release (the SHA-256 is on the release page).
$MinGitVersion = '2.56.1'
$MinGitTag = 'v2.56.1.windows.1'
$MinGitSha256 = '4a92850b6e917da4fd010669b614b55dccf5b0ec333a534cc4be4700dfefdafd'

$ErrorActionPreference = 'Stop'
$ProjectDir = Split-Path -Parent $PSScriptRoot
$CargoToml = Join-Path $ProjectDir 'Cargo.toml'
$Version = (Select-String -Path $CargoToml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $Output) {
    $Output = Join-Path $ProjectDir "dist\SaveVault-$Version-windows-x86_64.zip"
}

if (-not $SkipCargoBuild) {
    Write-Host "==> Building release binary (cargo build --release)..."
    cargo build --release --locked --bin save_game_manager --manifest-path $CargoToml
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

if (-not $MinGitZip) {
    $MinGitZip = Join-Path $ProjectDir "target\windows\MinGit-$MinGitVersion-64-bit.zip"
    if (-not (Test-Path $MinGitZip)) {
        $url = "https://github.com/git-for-windows/git/releases/download/$MinGitTag/MinGit-$MinGitVersion-64-bit.zip"
        Write-Host "==> Downloading $url..."
        Invoke-WebRequest -Uri $url -OutFile $MinGitZip
    }
}
$hash = (Get-FileHash -Algorithm SHA256 $MinGitZip).Hash.ToLower()
if ($hash -ne $MinGitSha256) { throw "$MinGitZip has SHA-256 $hash, expected $MinGitSha256 (MinGit $MinGitVersion)." }
Write-Host "==> Adding MinGit $MinGitVersion as git\..."
Expand-Archive -Path $MinGitZip -DestinationPath (Join-Path $Stage 'git')
if (-not (Test-Path (Join-Path $Stage 'git\cmd\git.exe'))) { throw "MinGit has no cmd\git.exe; its layout changed." }

New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Output) | Out-Null
Write-Host "==> Packing $Output..."
Compress-Archive -Path (Join-Path $Stage '*') -DestinationPath $Output -Force
Get-Item $Output | Format-Table Name, Length
