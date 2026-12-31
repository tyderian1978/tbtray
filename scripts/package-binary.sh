#!/usr/bin/env bash
# Packs already built programs and the extension into a tar.gz whose install.sh
# needs no compiler. For distributions without a package.
#
# Usage: scripts/package-binary.sh <version> <tbtray-daemon> <tbtray-shim> <tbtray.xpi> <output-dir>
set -euo pipefail

if [ $# -ne 5 ]; then
    sed -n 's/^# Usage: /usage: /p' "$0" >&2
    exit 1
fi
version=$1 daemon=$2 shim=$3 xpi=$4 out=$5
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
name="tbtray-$version-linux-$(uname -m)"

staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
dest="$staging/$name"

install -Dm755 "$daemon" "$dest/bin/tbtray-daemon"
install -Dm755 "$shim" "$dest/bin/tbtray-shim"
install -Dm644 "$xpi" "$dest/tbtray.xpi"
cd "$repo"
cp -R install.sh README.md CHANGELOG.md LICENSE LICENSES THIRD-PARTY-NOTICES.md \
    docs native-messaging systemd gnome-extension "$dest/"
cd - >/dev/null
mkdir -p "$out"
tar czf "$out/$name.tar.gz" --owner=0 --group=0 -C "$staging" "$name"
echo "Built $out/$name.tar.gz"
