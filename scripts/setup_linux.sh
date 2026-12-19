#!/usr/bin/env bash
set -euo pipefail

# Reproducible Linux setup script for AutoRename-RS build & verification
# Usage: bash scripts/setup_linux.sh

echo "[1/4] Installing system build & media runtime packages..."
if command -v apt-get >/dev/null 2>&1; then
  sudo apt-get update
  sudo apt-get install -y --no-install-recommends \
    build-essential \
    pkg-config \
    libssl-dev \
    ffmpeg \
    libarchive-tools \
    curl \
    ca-certificates
fi

echo "[2/4] Installing Rust toolchain (stable + rustfmt + clippy)..."
if ! command -v rustup >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi

rustup default stable
rustup component add rustfmt clippy

echo "[3/4] Checking native dependencies..."
command -v ffmpeg >/dev/null 2>&1 && ffmpeg -version | head -n 1
command -v ffprobe >/dev/null 2>&1 && ffprobe -version | head -n 1
command -v bsdtar >/dev/null 2>&1 && bsdtar --version | head -n 1
echo "Note: Ensure libpdfium.so is installed and PDFIUM_DYNAMIC_LIB_PATH is set before running PDF tests."

echo "[4/4] Running Cargo verification gates..."
cd "$(dirname "$0")/.."
if [ -f "src/main.rs" ] || [ -f "src/lib.rs" ]; then
  cargo check
  cargo fmt --check
  cargo clippy --all-targets --all-features -- -D warnings
  cargo test
else
  echo "Toolchain is ready; no Rust targets under src/ yet (scaffold phase)."
fi
