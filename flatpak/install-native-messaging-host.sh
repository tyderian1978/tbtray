#!/usr/bin/env bash
# One-time, host-side setup for native messaging (unread count, new-mail
# notifications, pause, close-to-tray) when tbtray-daemon is installed as a
# Flatpak. Flatpak can't do this part itself: Thunderbird (a host-native
# process) needs to exec a bare, argument-less executable path for native
# messaging, and a Flatpak app has no way to place files on the host
# filesystem outside its own sandbox/exports -- so this one piece has to be a
# small manual step. Delegates the actual per-user manifest registration to
# native-messaging/register-per-user-host.sh, the same script install.sh and
# the RPM/DEB packages' post-install step use.
#
# Run this AFTER `flatpak install eu.tbtray.TBTray`. It does not install or
# start the Flatpak app itself, and does not touch the "TbTray Bridge"
# Thunderbird extension -- see docs/PACKAGING.md and README.md.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"

WRAPPER_DIR="$HOME/.local/libexec/tbtray"
WRAPPER_PATH="$WRAPPER_DIR/tbtray-shim-host-wrapper"

echo "==> Installing the host-side native-messaging wrapper to $WRAPPER_PATH"
mkdir -p "$WRAPPER_DIR"
install -m 755 tbtray-shim-host-wrapper.sh "$WRAPPER_PATH"

echo "==> Installing native messaging host manifest"
../native-messaging/register-per-user-host.sh "$WRAPPER_PATH"

cat <<'EOF'

Done. This only wires up native messaging between a host-native Thunderbird
and the Flatpak tbtray-daemon. Remaining steps (see docs/PACKAGING.md):

  1. Make sure eu.tbtray.TBTray is installed and running
     (flatpak install / flatpak run eu.tbtray.TBTray).
  2. Install the "TbTray Bridge" extension into Thunderbird (Add-ons and
     Themes -> gear icon -> Install Add-on From File).
EOF
