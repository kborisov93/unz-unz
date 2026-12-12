#!/bin/sh
# Double-click to start unz-unz (macOS), or run ./"Start unz-unz.command" (Linux).
# The first start installs Rust if needed and builds the app (several minutes).
cd "$(dirname "$0")" || exit 1
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v cargo >/dev/null 2>&1; then
  echo "Installing Rust, which builds unz-unz..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal \
    || { echo "Could not install Rust: see https://rustup.rs"; exit 1; }
fi
echo "Building unz-unz (only slow the first time)..."
cargo build --release -p unz-app || { echo "The build failed; see the messages above."; exit 1; }
exec ./target/release/unz-unz
