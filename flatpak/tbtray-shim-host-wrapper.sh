#!/bin/sh
# Installed OUTSIDE the Flatpak sandbox by install-native-messaging-host.sh --
# Flatpak apps can't place files on the host filesystem themselves, and
# native-messaging's "path" must be a single, bare, argument-less executable,
# which a `flatpak run --command=...` invocation can't be by itself. This
# script bridges that gap: Thunderbird execs this directly, and it execs into
# the sandboxed tbtray-shim binary in turn.
exec flatpak run --command=tbtray-shim eu.tbtray.TBTray "$@"
