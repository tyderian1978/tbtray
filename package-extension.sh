#!/usr/bin/env bash
# Packages extension/ into an installable .xpi (a zip archive with manifest.json
# at its root -- Thunderbird requires that, not a manifest.json nested inside an
# "extension/" folder) for "Install Add-on From File".
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"

EXT_DIR="extension"
OUT_DIR="dist"
OUT_FILE="$OUT_DIR/tbtray.xpi"

if [ ! -f "$EXT_DIR/manifest.json" ]; then
    echo "error: $EXT_DIR/manifest.json not found (run this from the tbtray repo root)" >&2
    exit 1
fi

command -v zip >/dev/null 2>&1 || {
    echo "error: 'zip' is required but not installed" >&2
    exit 1
}

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

# cd into extension/ first so paths inside the archive are relative to it
# (manifest.json at the root), not prefixed with "extension/".
( cd "$EXT_DIR" && zip -r -X -q "../$OUT_FILE" . -x '.*' )

echo "Built $OUT_FILE"
echo
echo "In Thunderbird: Add-ons and Themes -> gear icon -> Install Add-on From File -> $OUT_FILE"
echo
echo "If Thunderbird is a Flatpak install, its file picker may only see files"
echo "under ~/Downloads (see README.md) -- copy $OUT_FILE there"
echo "first if the file chooser can't find it."
