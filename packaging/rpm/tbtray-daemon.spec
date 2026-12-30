# This spec is written for building locally with `rpmbuild -bb` on a machine
# that has network access during %build (plain `cargo build`, no vendored
# dependencies) -- it is not set up for network-isolated mock/COPR builds.
# See docs/PACKAGING.md for the exact tar/rpmbuild invocation.

Name:           tbtray-daemon
Version:        0.1.0
Release:        6%{?dist}
Summary:        System tray icon and unread-mail badge for Thunderbird

# The daemon embeds DejaVu Sans Bold (Bitstream-Vera).
License:        GPL-3.0-or-later AND Bitstream-Vera
URL:            https://github.com/tyderian1978/tbtray
Source0:        tbtray-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  systemd-rpm-macros
BuildRequires:  desktop-file-utils
# Needed by smithay-client-toolkit (pulled in transitively by the COSMIC
# window-state bridge, daemon/src/cosmic_window.rs) -- its build.rs links
# libxkbcommon via pkg-config unconditionally, since we don't control that
# crate's own feature flags and Cargo unifies features workspace-wide.
BuildRequires:  pkgconfig(xkbcommon)
Requires:       hicolor-icon-theme

# rust2rpm-style vendored-dependency macros are deliberately not used here --
# this isn't built for the Fedora archive, and plain `cargo build` against
# Cargo.lock is simpler for a personal package built with network access.
# Rust binaries also routinely confuse rpmbuild's debuginfo extraction when
# built this way (no separate debug_package split point), so skip it entirely.
%global debug_package %{nil}

%description
TBTray is a StatusNotifierItem system tray icon for Thunderbird: unread-count
badge, new-mail notifications (with pause), start/show/hide Thunderbird from
the tray, and closing the Thunderbird window minimizes to tray instead of
quitting. This package installs the tray daemon, the native-messaging shim
Thunderbird spawns to talk to it, and a systemd --user unit (installed but
not enabled -- see the post-install message).

A companion Thunderbird extension ("TbTray Bridge") is required for the
mail-aware features (unread count, notifications, close-to-tray) and is
*not* installed by this package; it must be installed into Thunderbird
separately as an .xpi. See the project README.

%prep
%autosetup -n tbtray-%{version}

%build
cargo build --release --workspace

%install
install -Dm755 target/release/tbtray-daemon %{buildroot}%{_bindir}/tbtray-daemon
# Helper binary spawned by Thunderbird, not run directly by users -- belongs
# under libexecdir, in a project-named subdirectory rather than %{name},
# since it's shared infrastructure for the whole project, not this one binary.
install -Dm755 target/release/tbtray-shim %{buildroot}%{_libexecdir}/tbtray/tbtray-shim

install -Dm644 packaging/tbtray-daemon.service %{buildroot}%{_userunitdir}/tbtray-daemon.service

install -Dm644 packaging/tbtray-daemon.desktop %{buildroot}%{_datadir}/applications/%{name}.desktop
desktop-file-validate %{buildroot}%{_datadir}/applications/%{name}.desktop

install -Dm644 extension/icons/icon-48.png %{buildroot}%{_datadir}/icons/hicolor/48x48/apps/%{name}.png
install -Dm644 extension/icons/icon-256.png %{buildroot}%{_datadir}/icons/hicolor/256x256/apps/%{name}.png

# Reuses the same manifest template install.sh uses, substituting the fixed
# system install path instead of install.sh's dynamic $HOME-relative one.
sed "s#REPLACED_BY_INSTALL_SH#%{_libexecdir}/tbtray/tbtray-shim#" \
    native-messaging/com.tbtray.shim.json \
    > %{_builddir}/tbtray-%{version}/com.tbtray.shim.json.packaged
install -Dm644 %{_builddir}/tbtray-%{version}/com.tbtray.shim.json.packaged \
    %{buildroot}%{_libdir}/mozilla/native-messaging-hosts/com.tbtray.shim.json

# Mozilla's official tarball build of Thunderbird doesn't reliably read the
# system-wide manifest above, only a per-user one. Ship the script that writes
# it, since a package shouldn't write into users' home directories itself.
install -Dm755 native-messaging/register-per-user-host.sh \
    %{buildroot}%{_libexecdir}/tbtray/register-native-messaging-host.sh

# GNOME-only enhancement (daemon/src/gnome_window.rs): a system-wide install,
# same convention real system-wide GNOME Shell extension packages use (e.g.
# gnome-shell-extension-appindicator) -- no gnome-extensions install/pack
# round-trip needed for this, unlike the per-user copy install.sh does.
# Harmless dead weight on KDE/COSMIC systems (gnome-shell isn't reading this
# directory at all there); still requires a manual per-user
# `gnome-extensions enable` afterward, same root-%post-has-no-user-session
# limitation as the systemd --user unit above.
install -Dm644 gnome-extension/window-bridge@tbtray.eu/metadata.json \
    %{buildroot}%{_datadir}/gnome-shell/extensions/window-bridge@tbtray.eu/metadata.json
install -Dm644 gnome-extension/window-bridge@tbtray.eu/extension.js \
    %{buildroot}%{_datadir}/gnome-shell/extensions/window-bridge@tbtray.eu/extension.js

%files
%license LICENSE LICENSES/Bitstream-Vera.txt THIRD-PARTY-NOTICES.md
%doc README.md
%{_bindir}/tbtray-daemon
%{_libexecdir}/tbtray/tbtray-shim
%{_libexecdir}/tbtray/register-native-messaging-host.sh
%{_userunitdir}/tbtray-daemon.service
%{_datadir}/applications/%{name}.desktop
%{_datadir}/icons/hicolor/48x48/apps/%{name}.png
%{_datadir}/icons/hicolor/256x256/apps/%{name}.png
# Owned here rather than via a Requires on the package that usually owns
# these (e.g. mozilla-filesystem), to avoid pulling in an unrelated
# dependency just for directory ownership on a personal package.
%dir %{_libdir}/mozilla
%dir %{_libdir}/mozilla/native-messaging-hosts
%{_libdir}/mozilla/native-messaging-hosts/com.tbtray.shim.json
%{_datadir}/gnome-shell/extensions/window-bridge@tbtray.eu/

%post
# These enable systemd's own preset/wants-symlink bookkeeping for the *user*
# unit, but do NOT actually start or enable it for any logged-in user: %post
# runs as root with no access to a user session bus. Manual
# `systemctl --user enable --now tbtray-daemon.service` is still required --
# see the message below and README.md.
%systemd_user_post tbtray-daemon.service
cat <<'EOF'

tbtray-daemon installed. Remaining steps:

1. Start the tray icon now and on every login:
     systemctl --user enable --now tbtray-daemon.service

2. If Thunderbird is installed as Mozilla's own Linux tarball (e.g. under
   /opt/thunderbird) rather than a distro package, also run this once per
   user -- that build doesn't reliably read this package's
   system-wide native-messaging manifest, only a per-user one:
     /usr/libexec/tbtray/register-native-messaging-host.sh /usr/libexec/tbtray/tbtray-shim

3. Install the "TbTray Bridge" extension into Thunderbird (Add-ons and Themes
   -> gear icon -> Install Add-on From File) -- see README.md.

4. On GNOME only: for accurate Show/Hide tracking, log out and back in so that
   GNOME Shell finds the companion extension, then enable it:
     gnome-extensions enable window-bridge@tbtray.eu
EOF

%preun
%systemd_user_preun tbtray-daemon.service

%changelog
* Thu Dec 31 2026 Tyderian <28522712+tyderian1978@users.noreply.github.com> - 0.1.0-6
- The debug window is now opened with a menu item instead of a checkbox, and a
  notification says when it has opened. Reopening it no longer loads forever.
- The debug window's log no longer fills up with D-Bus library messages.
- New icon and extension ID.
- "Reset to defaults" in the extension's preferences restores the Inbox
  selection instead of watching no folders.

* Sun Aug 09 2026 Tyderian <28522712+tyderian1978@users.noreply.github.com> - 0.1.0-5
- Added GNOME desktop support: the tray now tracks and controls
  Thunderbird's window state (minimize/restore/focus) on GNOME, matching
  the existing KDE/COSMIC tracking, via a new companion "TbTray Window
  Bridge" GNOME Shell extension (daemon/src/gnome_window.rs polls it over
  D-Bus). Requires a manual `gnome-extensions enable window-bridge@tbtray.eu`
  plus a GNOME Shell restart -- see the post-install message.

* Sun Aug 09 2026 Tyderian <28522712+tyderian1978@users.noreply.github.com> - 0.1.0-4
- Added COSMIC desktop support: the tray now tracks and controls
  Thunderbird's window state (minimize/restore/focus) on COSMIC via
  cosmic-comp's native zcosmic-toplevel-info/-management protocols, the
  same authoritative tracking already present for KDE. Adds a new build-time dependency on
  libxkbcommon (pkg-config).
- install.sh's extension version now matches the workspace version
  (0.1.0).

* Thu Aug 06 2026 Tyderian <28522712+tyderian1978@users.noreply.github.com> - 0.1.0-3
- Tray now tracks whether Thunderbird's window is focused (not just
  minimized) on KDE, and raises+focuses it via KWin directly when clicked
  while visible-but-unfocused (e.g. after a screen lock/unlock or losing
  focus to another app) instead of incorrectly minimizing it.
- Added an "Autostart on Login" checkbox to the tray's Settings menu,
  reflecting/toggling the systemd --user unit's own enabled state.

* Thu Aug 06 2026 Tyderian <28522712+tyderian1978@users.noreply.github.com> - 0.1.0-2
- Ship register-native-messaging-host.sh: the system-wide native-messaging
  manifest alone isn't read by Mozilla's official Linux tarball build of
  Thunderbird, confirmed on real hardware -- only a per-user manifest is.

* Tue Aug 04 2026 Tyderian <28522712+tyderian1978@users.noreply.github.com> - 0.1.0-1
- Initial packaging.
