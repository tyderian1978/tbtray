# Packaging

| Format | Built and installed on | Used on a real desktop |
|---|---|---|
| RPM | Fedora 45, openSUSE Tumbleweed | Yes, Fedora KDE |
| DEB | Debian 13, Ubuntu 24.04 and 26.04 | Not yet |
| Arch | Arch Linux | Not yet |
| Flatpak | Fedora 45 | Not yet |

Apart from Fedora KDE, these were tested in containers. That shows that the package
builds, installs, and starts, but not that the tray icon works.

Use one install method per machine. `install.sh` puts a systemd unit in
`~/.config/systemd/user/`, which always overrides a package's unit in
`/usr/lib/systemd/user/`. The old copy would keep running through package updates, so
`install.sh` refuses to run if it finds the RPM, DEB, or Arch package installed.

## Making a release

Publishing a release on GitHub starts the
[release workflow](../.github/workflows/release.yml). It builds and install-tests each
package, then attaches these files to the release:

- the RPM, built on Fedora 45
- the DEB, built on Ubuntu 24.04, which also installs on Ubuntu 26.04 and Debian 13
- the Arch package, and an `aur.tar.gz` with the files to submit to the AUR
- `linux-x86_64.tar.gz`, with prebuilt programs and an `install.sh`, for other
  distributions
- `tbtray.xpi`, the Thunderbird extension
- `SHA256SUMS`

If any build fails, nothing is attached. The packages are for x86-64 and aren't signed.

1. Set the new version in `Cargo.toml`, `extension/manifest.json`,
   `packaging/rpm/tbtray-daemon.spec`, `debian/changelog`, and `packaging/arch/PKGBUILD`.
   In the spec, also set `Release` to 1 and add a `%changelog` entry; in
   `debian/changelog`, add an entry at the top.
2. Update `CHANGELOG.md` and the version in this file's commands.
3. Run `cargo check --workspace` to update `Cargo.lock`, then
   `scripts/check-version.sh` to confirm that every file agrees.
4. Commit and push. For a trial run that doesn't touch any release, open **Actions >
   Release packages > Run workflow** on GitHub.
5. Publish a release with a tag such as `v0.2.0`. Use only numbers: package formats don't
   accept suffixes such as `-beta`. Mark it as a pre-release instead.

The workflow doesn't submit to the AUR; copy the files from `aur.tar.gz` yourself.

## RPM

Requires `cargo` and `rust` (1.88 or later), `rpm-build`, `systemd-rpm-macros`,
`desktop-file-utils`, and `libxkbcommon-devel`. The same recipe works on Fedora and
openSUSE. The build downloads crates, so it needs network access and won't
work in an isolated mock or COPR build. From the repository root:

```sh
mkdir -p ~/rpmbuild/SOURCES
git archive --prefix=tbtray-0.1.0/ -o ~/rpmbuild/SOURCES/tbtray-0.1.0.tar.gz HEAD
rpmbuild --define "_topdir $HOME/rpmbuild" -bb packaging/rpm/tbtray-daemon.spec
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

On Ubuntu 26.04, or any release with Rust 1.88 or later:

```sh
sudo apt install build-essential debhelper cargo rustc desktop-file-utils libxkbcommon-dev pkgconf
```

Debian 13 and Ubuntu 24.04 have an older default Rust, so use `rustup` there:

```sh
sudo apt install build-essential debhelper rustup desktop-file-utils libxkbcommon-dev pkgconf
rustup default stable
```

Then build and install from the repository root. The package is written to the parent
directory:

```sh
dpkg-buildpackage -us -uc -b
sudo apt install ../tbtray-daemon_0.1.0_*.deb
```

A package needs a glibc at least as new as the one it was built with. To share one
package between releases, build it on the oldest.

## Arch

Requires `base-devel`; `makepkg -s` installs the rest. The recipe isn't on the AUR yet.
From the repository root:

```sh
git archive --prefix=tbtray-0.1.0/ -o packaging/arch/tbtray-0.1.0.tar.gz HEAD
cd packaging/arch
makepkg -si
```

`makepkg` uses the archive you just made. Without one, it downloads the matching GitHub
release.

To publish a tagged release on the AUR: delete the local archive, run
`updpkgsums` to fill in the checksum, run `makepkg --printsrcinfo > .SRCINFO`, and push
`PKGBUILD`, `.SRCINFO`, and `tbtray-daemon.install` to the AUR repository.

## After installing the RPM, DEB, or Arch package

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

   On Arch, use `/usr/lib/tbtray/` in both paths.

3. Build the extension with `./package-extension.sh` and install `dist/tbtray.xpi` in
   Thunderbird.
4. On GNOME, enable the [Shell extensions](../README.md#gnome-setup). The packages
   already include TbTray Window Bridge.

## Flatpak

This packages the *daemon*, for use with a natively installed Thunderbird. Flatpak
Thunderbird has [its own limitations](../README.md#known-limitations).

Not yet tested: the tray icon, and the connection to Thunderbird, from inside the
sandbox.

First install the SDK:

```sh
flatpak install flathub org.freedesktop.Platform//25.08 org.freedesktop.Sdk//25.08 \
    org.freedesktop.Sdk.Extension.rust-stable//25.08
```

Then get `flatpak-cargo-generator.py` from
[flatpak-builder-tools](https://github.com/flatpak/flatpak-builder-tools/tree/master/cargo)
and follow its instructions for installing its dependencies. Finally, from the
repository root:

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
cp ~/.local/share/flatpak/exports/share/applications/eu.tbtray.TBTray.desktop ~/.config/autostart/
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
