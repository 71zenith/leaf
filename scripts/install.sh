#!/usr/bin/env bash
# Install the release binary, desktop entry, and SVG icon into ~/.local.
set -euo pipefail
cd "$(dirname "$0")/.."

PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"
APP_DIR="$PREFIX/share/applications"
ICON_DIR="$PREFIX/share/icons/hicolor/scalable/apps"

if [[ ! -x target/release/leaf ]]; then
    echo "Release binary not found; running scripts/release.sh first..."
    if ! command -v cargo >/dev/null 2>&1 && command -v nix >/dev/null 2>&1; then
        nix develop --command bash scripts/release.sh
    else
        bash scripts/release.sh
    fi
fi

install -Dm755 target/release/leaf "$BIN_DIR/leaf"
install -Dm644 assets/leaf.desktop "$APP_DIR/leaf.desktop"
install -Dm644 assets/leaf.svg "$ICON_DIR/leaf.svg"
if [[ -f assets/leaf.png ]]; then
    install -Dm644 assets/leaf.png "$PREFIX/share/icons/hicolor/256x256/apps/leaf.png"
fi

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
fi

echo "Installed leaf to $BIN_DIR/leaf"
echo "Desktop entry: $APP_DIR/leaf.desktop"
echo "Icon: $ICON_DIR/leaf.svg"
