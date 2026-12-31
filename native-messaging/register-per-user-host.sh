#!/usr/bin/env bash
# Registers the tbtray native-messaging host in the per-user directories
# Thunderbird reads, regardless of how tbtray-daemon itself was installed
# (install.sh, RPM, DEB, Arch, or Flatpak) or how Thunderbird itself was installed.
#
# Needed in addition to the system-wide manifest the packages install: Mozilla's
# official Linux tarball build of Thunderbird doesn't reliably read the
# system-wide location, only the per-user one. Distro builds may read either, and
# having both does no harm.
#
# Doesn't help Flatpak Thunderbird, which can't use native messaging at all. See
# "Known limitations" in README.md.
#
# Usage: register-per-user-host.sh <path-to-tbtray-shim-or-host-wrapper>
set -euo pipefail

SHIM_PATH="${1:?usage: $0 <path-to-tbtray-shim-or-host-wrapper>}"

for dir in "$HOME/.mozilla/native-messaging-hosts" "$HOME/.thunderbird/native-messaging-hosts"; do
    mkdir -p "$dir"
    cat > "$dir/com.tbtray.shim.json" <<EOF
{
  "name": "com.tbtray.shim",
  "description": "tbtray native messaging bridge",
  "path": "$SHIM_PATH",
  "type": "stdio",
  "allowed_extensions": ["tbtray@tyderian1978"]
}
EOF
    echo "    wrote $dir/com.tbtray.shim.json"
done
