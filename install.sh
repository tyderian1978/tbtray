#!/usr/bin/env bash
# Personal-use install: builds the two binaries (or uses the ones in bin/, in the
# prebuilt release archive), installs them to ~/.local/bin,
# registers the native-messaging host for Thunderbird, and installs (but does
# not by itself enable) the systemd --user unit for the tray daemon.
#
# Installing the extension itself is a manual step -- see README.md -- since
# there's no scriptable "install this XPI into Thunderbird" command.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"

# Refuse to run alongside a package install: a per-user systemd unit always
# overrides the package's one in /usr/lib/systemd/user/, so this copy would keep
# running, unnoticed, through later package updates.
if { command -v rpm >/dev/null 2>&1 && rpm -q tbtray-daemon >/dev/null 2>&1; } \
    || { command -v dpkg-query >/dev/null 2>&1 \
        && [[ "$(dpkg-query -W -f='${Status}' tbtray-daemon 2>/dev/null)" == "install ok installed" ]]; } \
    || { command -v pacman >/dev/null 2>&1 && pacman -Q tbtray-daemon >/dev/null 2>&1; }; then
    cat <<'EOF' >&2
ERROR: tbtray-daemon is already installed as a system package. Installing a second
copy under ~/.local would silently override it, including after package updates.

Pick one install method for this machine:
  - To keep the package: nothing more to do here.
  - To use install.sh instead: remove the package first (`sudo dnf remove`,
    `sudo apt remove`, `sudo zypper remove` or `sudo pacman -R`, followed by
    tbtray-daemon), then re-run this script.
EOF
    exit 1
fi

BIN_DIR="$HOME/.local/bin"
SYSTEMD_USER_DIR="$HOME/.config/systemd/user"

# scripts/package-binary.sh puts prebuilt binaries and the .xpi here.
if [[ -x bin/tbtray-daemon && -x bin/tbtray-shim ]]; then
    PREBUILT=1
    BUILD_DIR="bin"
    XPI="tbtray.xpi"
else
    BUILD_DIR="target/release"
    XPI="dist/tbtray.xpi"
    echo "==> Building release binaries"
    cargo build --workspace --release
fi

echo "==> Installing binaries to $BIN_DIR"
mkdir -p "$BIN_DIR"
install -m 755 "$BUILD_DIR/tbtray-daemon" "$BIN_DIR/tbtray-daemon"
install -m 755 "$BUILD_DIR/tbtray-shim" "$BIN_DIR/tbtray-shim"

echo "==> Installing native messaging host manifest"
./native-messaging/register-per-user-host.sh "$BIN_DIR/tbtray-shim"

echo "==> Installing systemd --user unit (not enabling it yet)"
mkdir -p "$SYSTEMD_USER_DIR"
install -m 644 systemd/tbtray-daemon.service "$SYSTEMD_USER_DIR/tbtray-daemon.service"
systemctl --user daemon-reload

# GNOME-only: gives the daemon the same authoritative window-state tracking
# KDE/COSMIC already get natively -- see daemon/src/gnome_window.rs. Skipped
# entirely elsewhere since a GNOME Shell extension is meaningless (and
# gnome-extensions may not even be installed) on other desktops.
if [[ ":${XDG_CURRENT_DESKTOP:-}:" == *:GNOME:* ]] || [[ ":${XDG_CURRENT_DESKTOP:-}:" == *:gnome:* ]]; then
    GNOME_EXT_UUID="window-bridge@tbtray.eu"
    GNOME_EXT_DEST="$HOME/.local/share/gnome-shell/extensions/$GNOME_EXT_UUID"
    echo "==> GNOME detected: installing the TbTray Window Bridge Shell extension"
    mkdir -p "$GNOME_EXT_DEST"
    install -m 644 "gnome-extension/$GNOME_EXT_UUID/metadata.json" "gnome-extension/$GNOME_EXT_UUID/extension.js" "$GNOME_EXT_DEST/"
    GNOME_EXT_INSTALLED=1
fi

if [[ -z "${PREBUILT:-}" ]]; then
    echo "==> Building the extension .xpi"
    ./package-extension.sh
fi

if command -v flatpak >/dev/null 2>&1 && flatpak info org.mozilla.Thunderbird >/dev/null 2>&1 \
    && ! command -v thunderbird >/dev/null 2>&1; then
    cat <<'EOF'

WARNING: only a Flatpak install of Thunderbird was found, no native package.
Native messaging (unread count, notifications, pause, close-to-tray) does NOT
work with Flatpak Thunderbird today -- this is an upstream Gecko/Flatpak
sandboxing limitation (Thunderbird/Firefox can't exec a host binary outside the
sandbox), not something this project can fix. See README.md's known limitations.
The tray icon will still appear and can start/quit Thunderbird, but the
mail-aware features will not function.
EOF
fi

cat <<EOF

Done. Remaining manual steps:

1. Start the tray daemon now, or enable it to start on every login:
     systemctl --user enable --now tbtray-daemon.service
   (Once it's running, this can also be toggled later from the tray icon's
   own Settings -> "Autostart on Login".)

2. In Thunderbird: Add-ons and Themes -> gear icon -> "Install Add-on From File"
   -> point it at $XPI (or use \`web-ext run --target
   thunderbird-desktop -s extension/\` for a temporary install while developing).

3. Right-click the tray icon to confirm the menu works, then send yourself a
   test email to confirm the unread badge and notifications.
EOF

if [[ -n "${GNOME_EXT_INSTALLED:-}" ]]; then
    cat <<'EOF'

4. Log out and back in so that GNOME Shell finds the TbTray Window Bridge
   extension, then enable it:
     gnome-extensions enable window-bridge@tbtray.eu
EOF
fi
