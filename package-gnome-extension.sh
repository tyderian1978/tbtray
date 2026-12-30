#!/usr/bin/env bash
# Packages gnome-extension/window-bridge@tbtray.eu/ into a standalone
# .shell-extension.zip for anyone who wants a distributable artifact (to
# share, or eventually submit to extensions.gnome.org) instead of the plain
# directory copy install.sh does for personal use.
#
# Uses `gnome-extensions pack`, the real, first-party CLI for this (ships
# with gnome-shell) -- not a hand-rolled zip, so the result matches exactly
# what extensions.gnome.org's own submission flow expects.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"

EXT_DIR="gnome-extension/window-bridge@tbtray.eu"
OUT_DIR="dist"
OUT_FILE="$OUT_DIR/window-bridge@tbtray.eu.shell-extension.zip"

if [ ! -f "$EXT_DIR/metadata.json" ]; then
    echo "error: $EXT_DIR/metadata.json not found (run this from the tbtray repo root)" >&2
    exit 1
fi

command -v gnome-extensions >/dev/null 2>&1 || {
    echo "error: 'gnome-extensions' is required but not installed (part of gnome-shell)" >&2
    exit 1
}

mkdir -p "$OUT_DIR"
# Only remove this script's own prior output, not the whole dist/ directory
# -- package-extension.sh's tbtray.xpi also lives there and shouldn't be
# clobbered by running this script.
rm -f "$OUT_FILE"

gnome-extensions pack --force --out-dir="$OUT_DIR" "$EXT_DIR"

echo
echo "Built $OUT_FILE"
echo
echo "Install locally with:"
echo "  gnome-extensions install --force $OUT_FILE"
echo "  gnome-extensions enable window-bridge@tbtray.eu"
echo "(then restart GNOME Shell -- Alt+F2, r on X11, or a full logout/login on Wayland)"
