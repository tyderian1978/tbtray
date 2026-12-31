# tbtray

A system tray icon for Thunderbird on Linux, made for Wayland desktops.

> **Early development.** tbtray is a 0.1 pre-release, used daily on one desktop (KDE
> Plasma on Fedora). Expect rough edges, and settings that may change between versions.

- Shows your unread count as a badge on the tray icon.
- Closing the Thunderbird window minimizes it instead of quitting.
- Click the icon to show or hide Thunderbird, or to start it if it isn't running.
- Shows new-mail notifications, which you can pause for an hour or until you resume
  them.
- Counts only your inboxes by default; you can choose other folders.

tbtray has two parts that work together: a small background program (the *daemon*)
that draws the tray icon, and a Thunderbird extension called **TbTray Bridge**.

## Requirements

- Thunderbird 153 or later, installed from your distribution or from Mozilla's Linux
  download. [Flatpak Thunderbird only works partly](#known-limitations).
- A desktop that shows StatusNotifierItem tray icons (see below).
- To build: a current stable Rust toolchain, `zip`, `pkg-config`, and the libxkbcommon
  development files (`libxkbcommon-devel` on Fedora, `libxkbcommon-dev` on Debian and
  Ubuntu).

| Desktop | Status | Extra setup |
|---|---|---|
| KDE Plasma 6 | Main development desktop, used on Fedora | None |
| GNOME 45–50 | Window control tested in a nested GNOME 50 session only | [Two Shell extensions](#gnome-setup) |
| COSMIC | Tested in a nested session only | None |

Reports from GNOME and COSMIC users are welcome.

## Install

```sh
git clone https://github.com/tyderian1978/tbtray.git
cd tbtray
./install.sh
```

This builds tbtray, installs it under your home directory, and creates the extension
at `dist/tbtray.xpi`. Then:

1. Start the tray icon, now and at every login:

   ```sh
   systemctl --user enable --now tbtray-daemon.service
   ```

2. In Thunderbird, open **Add-ons and Themes**, click the gear icon, choose
   **Install Add-on From File**, and select `dist/tbtray.xpi`.

Some [releases](https://github.com/tyderian1978/tbtray/releases) include ready-made
packages: an RPM for Fedora, a DEB for Debian and Ubuntu, an Arch package, and a prebuilt
`linux-x86_64.tar.gz` with its own `install.sh` for other distributions. After installing
a package, follow
[these steps](docs/PACKAGING.md#after-installing-the-rpm-deb-or-arch-package). To build
one yourself, including a Flatpak, see [docs/PACKAGING.md](docs/PACKAGING.md). Use only one method per machine: a copy
installed by `install.sh` overrides a packaged one.

### GNOME setup

GNOME needs two Shell extensions:

1. [AppIndicator and KStatusNotifierItem Support](https://extensions.gnome.org/extension/615/appindicator-support/),
   a separate project. Without it, GNOME doesn't show the tray icon at all.
2. **TbTray Window Bridge**, which `install.sh` installs when it detects GNOME. It
   keeps Show/Hide accurate when you minimize or switch windows yourself. Log out and
   back in, then enable it:

   ```sh
   gnome-extensions enable window-bridge@tbtray.eu
   ```

## Settings

**Tray icon > Settings**

| Setting | Default | What it does |
|---|---|---|
| Start Thunderbird on Launch | Off | Starts Thunderbird when the tray icon starts |
| Quit Thunderbird on Exit | On | Quits Thunderbird whenever the tray icon exits, including at logout |
| Autostart on Login | Off | Starts the tray icon when you log in |

**Add-ons and Themes > TbTray Bridge > Preferences** lets you turn off close-to-tray
and choose which folders count towards the badge and notifications.

Closing the window only minimizes Thunderbird while the daemon is running. Otherwise it
quits as usual, so you can't be left with a window you can't get back.

## Troubleshooting

Choose **Settings > Open Debug Window** in the tray menu to open a page showing the
current state and recent log messages. It opens in your browser, which may stay in the
background. The page is reachable only from your own computer, and stays available until
tbtray exits. It can show folder names, so check it before sharing it.

**There is no unread count, or closing the window quits Thunderbird.** Check
**Extension connected** on the debug page. If it says `false`:

- Make sure TbTray Bridge is installed and enabled in Thunderbird.
- If you installed a package and use Mozilla's own Thunderbird download, run this once,
  then restart Thunderbird:

  ```sh
  /usr/libexec/tbtray/register-native-messaging-host.sh /usr/libexec/tbtray/tbtray-shim
  ```

  On Arch, use `/usr/lib/tbtray/` in both paths.

**The tray icon doesn't appear.** Check the daemon with
`systemctl --user status tbtray-daemon`. On GNOME, check the AppIndicator extension.

**Something else.** Read the log with `journalctl --user -u tbtray-daemon`. It contains
only errors by default; set `RUST_LOG=info` in the service's environment for more.

## Known limitations

- **Flatpak Thunderbird**: only starting and quitting work. The unread count,
  notifications, close-to-tray, and show/hide need native messaging, which Thunderbird
  doesn't support inside Flatpak
  ([Mozilla bug 1955255](https://bugzilla.mozilla.org/show_bug.cgi?id=1955255)).
  Changing Flatpak permissions doesn't help.
- **Several Thunderbird instances**: if you run more than one profile at once, tbtray
  uses the first process it finds. It may control the wrong one, and quit the wrong one
  on exit.
- **Several windows**: tbtray can't tell Thunderbird's windows apart, so an open compose
  window may be affected instead of the main window.
- **Hidden windows** stay in the taskbar and alt-tab as minimized windows.

## Development

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
./package-extension.sh            # builds dist/tbtray.xpi
```

After changing the extension, reinstall the `.xpi` in Thunderbird; it doesn't pick up
the new file by itself.

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the parts fit together, and
the Wayland, Gecko, and KWin behaviour to know about before changing window handling.

## Licence

tbtray is free software under the [GNU GPL, version 3 or later](LICENSE). It includes
some third-party material; see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

tbtray is an independent project, not affiliated with or endorsed by Mozilla or MZLA
Technologies. Thunderbird is a trademark of the Mozilla Foundation.
