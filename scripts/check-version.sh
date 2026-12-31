#!/usr/bin/env bash
# Checks that every file agrees on the version, and prints it.
# With a tag such as v0.1.0, also checks that the tag matches.
#
# Usage: scripts/check-version.sh [tag]
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
status=0

check() {
    if [ "$2" != "$version" ]; then
        echo "error: $1 has version '$2', but Cargo.toml has '$version'" >&2
        status=1
    fi
}

for crate in tbtray-daemon tbtray-proto tbtray-shim; do
    check "Cargo.lock ($crate)" "$(sed -n "/^name = \"$crate\"/{n;s/^version = \"\(.*\)\"/\1/p}" Cargo.lock)"
done
check extension/manifest.json "$(sed -n 's/^  "version": "\(.*\)",/\1/p' extension/manifest.json)"
check packaging/rpm/tbtray-daemon.spec "$(sed -n 's/^Version: *//p' packaging/rpm/tbtray-daemon.spec)"
check debian/changelog "$(sed -n '1s/.*(\(.*\)).*/\1/p' debian/changelog)"
check packaging/arch/PKGBUILD "$(sed -n 's/^pkgver=//p' packaging/arch/PKGBUILD)"
if [ $# -gt 0 ]; then
    check "the release tag" "${1#v}"
    if [ "$1" = "${1#v}" ]; then
        echo "error: the release tag '$1' must start with 'v'" >&2
        status=1
    fi
fi

[ "$status" -eq 0 ] && echo "$version"
exit "$status"
