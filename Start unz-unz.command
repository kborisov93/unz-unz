#!/bin/sh
# Double-click to start unz-unz (macOS), or run ./"Start unz-unz.command" (Linux).
# The first start installs what it needs (a few minutes).
cd "$(dirname "$0")" || exit 1
export PATH="$HOME/.local/bin:$PATH"
if ! command -v uv >/dev/null 2>&1; then
  echo "Installing uv, which sets up Python for unz-unz..."
  curl -LsSf https://astral.sh/uv/install.sh | sh || { echo "Could not install uv: see https://docs.astral.sh/uv/"; exit 1; }
fi
uv run unz start
