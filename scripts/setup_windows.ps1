# Reproducible Windows setup script for AutoRename-RS build & verification
# Usage: powershell -ExecutionPolicy Bypass -File scripts/setup_windows.ps1

$ErrorActionPreference = "Stop"

Write-Host "[1/4] Checking Rust toolchain..."
if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
    Write-Host "Installing Rustup via winget..."
    winget install --id Rustlang.Rustup -e --accept-package-agreements --accept-source-agreements
    $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
}

rustup default stable
rustup component add rustfmt clippy

Write-Host "[2/4] Checking MSVC linker & native tools..."
if (-not (Get-Command link.exe -ErrorAction SilentlyContinue)) {
    Write-Warning "MSVC linker (link.exe) not found on PATH. Install Visual Studio 2022 Build Tools (Desktop development with C++)."
}
if (-not (Get-Command ffmpeg -ErrorAction SilentlyContinue)) {
    Write-Warning "ffmpeg not found. Install via: winget install Gyan.FFmpeg"
}
Write-Host "Ensure pdfium.dll is placed on PATH or PDFIUM_DYNAMIC_LIB_PATH is set before PDF integration tests."

Write-Host "[3/4] Verifying toolchain versions..."
rustc --version
cargo --version

Write-Host "[4/4] Running Cargo verification gates..."
Set-Location (Join-Path $PSScriptRoot "..")
if ((Test-Path "src/main.rs") -or (Test-Path "src/lib.rs")) {
    cargo check
    cargo fmt --check
    cargo clippy --all-targets --all-features -- -D warnings
    cargo test
} else {
    Write-Host "Toolchain is ready; no Rust targets under src/ yet (scaffold phase). Ask the assistant to resume Stage 1/4 implementation."
}
