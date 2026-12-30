# Packaging

| Format | Status |
|---|---|
| RPM | Built, installed, and in use on Fedora KDE |
| DEB | Experimental: never built or installed |
| Flatpak | Experimental: never built |

Use one install method per machine. `install.sh` puts a systemd unit in
`~/.config/systemd/user/`, which always overrides a package's unit in
`/usr/lib/systemd/user/`. The old copy would keep running through package updates, so
`install.sh` refuses to run if it finds the RPM or DEB installed.

## RPM

Requires `cargo`, `rust`, `systemd-rpm-macros`, `desktop-file-utils`, and
`libxkbcommon-devel`. The build downloads crates, so it needs network access and won't
work in an isolated mock or COPR build. From the repository root:

```sh
mkdir -p ~/rpmbuild/SOURCES
git archive --prefix=tbtray-0.1.0/ -o ~/rpmbuild/SOURCES/tbtray-0.1.0.tar.gz HEAD
rpmbuild -bb packaging/rpm/tbtray-daemon.spec
```

`git archive` packages the last commit, so commit your changes first.

Then install the package, or upgrade an older one:

```sh
sudo rpm -Uvh --nosignature ~/rpmbuild/RPMS/x86_64/tbtray-daemon-0.1.0-*.rpm
```

A package you build yourself is unsigned, and recent Fedora releases refuse unsigned
packages by default. `--nosignature` skips that check for this command only, so use it
only for packages you built yourself. If you have built several releases, give the exact
file name. On other architectures, replace `x86_64`.

When upgrading, restart the tray icon afterwards. With the default settings this also
quits Thunderbird:

```sh
systemctl --user daemon-reload
systemctl --user restart tbtray-daemon.service
```

## DEB

Requires `debhelper` (compat level 13), `cargo`, `rustc`, `desktop-file-utils`, and
`libxkbcommon-dev`. From the repository root:

```sh
dpkg-buildpackage -us -uc -b
```

## After installing the RPM or DEB

The packages don't start the daemon or install the Thunderbird extension.

1. Start the daemon:

   ```sh
   systemctl --user enable --now tbtray-daemon.service
   ```

2. If you use Mozilla's own Thunderbird download, register the native-messaging host
   for your user. That build doesn't reliably read the system-wide manifest:

   ```sh
   /usr/libexec/tbtray/register-native-messaging-host.sh /usr/libexec/tbtray/tbtray-shim
   ```

3. Build the extension with `./package-extension.sh` and install `dist/tbtray.xpi` in
   Thunderbird.
4. On GNOME, enable the [Shell extensions](../README.md#gnome-setup). The packages
   already include TbTray Window Bridge.

## Flatpak

This packages the *daemon*, for use with a natively installed Thunderbird. Flatpak
Thunderbird has [its own limitations](../README.md#known-limitations).

Not yet verified:

- the vendored-crate setup in the manifest
- whether the SDK provides libxkbcommon's `pkg-config` file
- the tray icon from inside the sandbox

To try it, get `flatpak-cargo-generator.py` from
[flatpak-builder-tools](https://github.com/flatpak/flatpak-builder-tools/tree/master/cargo)
and follow its instructions for installing its dependencies. Then, from the repository
root:

```sh
python3 flatpak-cargo-generator.py Cargo.lock -o flatpak/cargo-sources.json
flatpak-builder --user --install --force-clean build-dir flatpak/eu.tbtray.TBTray.yml
```

Regenerate `cargo-sources.json` whenever `Cargo.lock` changes.

A Flatpak can't install files on the host, so two steps are manual:

```sh
# Connect Thunderbird to the sandboxed daemon
./flatpak/install-native-messaging-host.sh

# Start at login
mkdir -p ~/.config/autostart
cp flatpak/eu.tbtray.TBTray.desktop ~/.config/autostart/
```

### Permissions

- `org.freedesktop.Flatpak` lets the daemon find, start, and stop Thunderbird on the
  host. It also allows running *any* host command, so the sandbox offers little real
  isolation. Flathub reviews this permission closely.
- `--share=network` makes the debug page reachable from a browser on the host.

## GNOME Shell extension

`./package-gnome-extension.sh` builds a standalone zip of TbTray Window Bridge in
`dist/`. It requires the `gnome-extensions` command.

## Regenerating the icons

`assets/icon.svg` is the source for every PNG:

```sh
for size in 48 96 256; do
    magick -background none -density 384 assets/icon.svg -resize ${size}x${size} \
        -strip PNG32:extension/icons/icon-$size.png
done
cp extension/icons/icon-256.png daemon/assets/icon-base.png
```
