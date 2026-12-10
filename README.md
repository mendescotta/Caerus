<img src="caerus/data/icons/hicolor/scalable/apps/org.voidlinux.caerus.svg" width="96" height="96" align="center">

# Caerus

A GTK4 package manager for [Void Linux](https://voidlinux.org/) (XBPS),
[Chimera Linux](https://chimera-linux.org/) and
[Alpine Linux](https://alpinelinux.org/) 3.23+ (APK), with optional Flatpak,
AppImage and firmware (fwupd) pages.

<img src="screenshots/main-window.png" width="100%" alt="Caerus main window">

Native package changes (XBPS and APK) are previewed and checked against the
package manager's own plan before they run; XBPS force removal only warns
about dependents and runs without that check. The GUI runs unprivileged; only
the small `caerus-helper` is elevated, through polkit (`pkexec`), so a polkit
authentication agent must be running.

## Install

Build and install the latest stable release:

```sh
curl -fsSL https://raw.githubusercontent.com/mendescotta/Caerus/main/get-caerus.sh | sh
```

It detects Void, Chimera or Alpine, installs the build dependencies, builds
with Cargo's locked dependencies and offers to install. `CAERUS_REF=main`
builds the development branch.

Releases also ship a binary archive for x86_64 Void glibc, which needs `gtk4`,
`libxbps` and `polkit` installed. Download
`caerus-void-linux-x86_64-glibc.tar.gz` and `SHA256SUMS` from the same release
into one directory, then:

```sh
sha256sum -c SHA256SUMS
tar -xzf caerus-void-linux-x86_64-glibc.tar.gz
cd caerus
./install.sh    # as root
```

## Build

```sh
# Void
xbps-install -S git rust cargo gtk4-devel libxbps-devel glib-devel clang pkg-config polkit curl
cargo build --release --locked

# Chimera (Alpine: build-base gtk4.0-dev glib-dev instead of clang and the -devel packages)
apk add git rust cargo clang gtk4-devel glib-devel pkgconf polkit curl
cargo build --release --locked -p caerus -p caerus-helper \
    --no-default-features --features caerus/apk,caerus/flatpak,caerus/appimage
```

Add `--features caerus/adwaita` for the libadwaita interface; it also needs
`libadwaita-devel` (Void, Chimera) or `libadwaita-dev` (Alpine). Install with
`./install.sh` as root (the `/usr` layout is required), or `./install.sh --user`
for this user only, which registers the binary in this checkout, so keep the
build tree; both accept `--uninstall`. Optional at runtime: `flatpak`,
`squashfs-tools` (AppImage extraction) and `fwupd`. The firmware page needs
the `firmware` feature, which the Chimera and Alpine commands above (and
`get-caerus.sh` there) leave out; add `caerus/firmware` to their features to
build it.

## Development

`tools/check-all.sh` runs the formatting, Clippy and test gates CI runs for
every feature set; `--apk` checks only the APK sets (Chimera and Alpine have no
libxbps for the XBPS ones) and `--gtk` adds the display tests under a throwaway
home. It runs Cargo `--offline`: run `cargo fetch --locked` first, or set
`CARGO_FLAGS=--locked`. Each script in `tools/` starts with what it does and
how to run it.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
