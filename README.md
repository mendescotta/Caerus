<img src="caerus/data/icons/hicolor/scalable/apps/org.voidlinux.caerus.svg" width="96" height="96" align="center">

# Caerus

A GTK4 package manager for [Void Linux](https://voidlinux.org/) (XBPS),
[Chimera Linux](https://chimera-linux.org/) and
[Alpine Linux](https://alpinelinux.org/) 3.23+ (APK), with optional Flatpak,
AppImage and firmware (fwupd) pages.

<img src="screenshots/main-window.png" width="100%" alt="Caerus main window">

Native package changes (XBPS and APK) are previewed and checked against the
package manager's own plan before they run. The GUI runs unprivileged; only the small
`caerus-helper` is elevated through polkit, so a polkit agent must be running.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/mendescotta/Caerus/main/get-caerus.sh | sh
```

This installs the build dependencies, builds the latest release and offers to
install it (`CAERUS_REF=main` builds the development branch). Releases also
ship a binary archive for x86_64 Void glibc (needs `gtk4`, `libxbps` and
`polkit`): download `caerus-void-linux-x86_64-glibc.tar.gz` and `SHA256SUMS`
from the same release into one folder, run `sha256sum -c SHA256SUMS`, unpack
the archive and run `./install.sh` as root in its `caerus` folder. The Flatpak, AppImage
and firmware pages use `flatpak`, `squashfs-tools` and `fwupd` when installed.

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

Then `./install.sh` as root, or `./install.sh --user`, which runs the binary
from this checkout (keep the build tree); `--uninstall` removes either.
Optional features: `caerus/adwaita` (needs libadwaita's dev package) and, on
Chimera and Alpine, `caerus/firmware` (Void builds it by default).

## Development

`tools/check-all.sh` runs CI's format, Clippy and test gates (`--apk` on
Chimera and Alpine). Its adwaita sets need libadwaita's dev package
(`--quick` skips them), and it runs Cargo offline, so run
`cargo fetch --locked` first.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
