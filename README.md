<img src="caerus/data/icons/hicolor/scalable/apps/org.voidlinux.caerus.svg" width="96" height="96" align="center">

# Caerus

A GTK4 package manager for [Void Linux](https://voidlinux.org/) (XBPS),
[Chimera Linux](https://chimera-linux.org/) and
[Alpine Linux](https://alpinelinux.org/) 3.23+ (APK), with optional Flatpak,
AppImage and firmware (fwupd) pages.

<img src="screenshots/main-window.png" width="100%" alt="Caerus main window">

Every change is previewed and checked against the package manager's own plan
before it runs. The GUI runs unprivileged; only the small `caerus-helper` is
elevated, through polkit (`pkexec`), so a polkit authentication agent must be
running.

## Install

Build and install the latest stable release:

```sh
curl -fsSL https://raw.githubusercontent.com/mendescotta/Caerus/main/get-caerus.sh | sh
```

It detects Void, Chimera or Alpine, installs the build dependencies, builds
with Cargo's locked dependencies and offers to install. `CAERUS_REF=main`
builds the development branch.

Releases also ship a binary archive for x86_64 Void glibc. Check it with
`sha256sum -c SHA256SUMS`, extract it, and run `./install.sh` as root.

## Build

```sh
# Void
xbps-install -S git rust cargo gtk4-devel libxbps-devel glib-devel clang pkg-config polkit curl
cargo build --release --locked

# Chimera (Alpine: build-base gtk4.0-dev glib-dev instead of the -devel packages)
apk add git rust cargo gtk4-devel glib-devel pkgconf polkit curl
cargo build --release --locked -p caerus -p caerus-helper \
    --no-default-features --features caerus/apk,caerus/flatpak,caerus/appimage
```

Add `--features caerus/adwaita` for the libadwaita interface. Install with
`./install.sh` as root (the `/usr` layout is required), or `./install.sh --user`
for this user only; both accept `--uninstall`. Optional at runtime: `flatpak`,
`squashfs-tools` (AppImage extraction) and `fwupd`.

## Development

`tools/check-all.sh` runs the formatting, Clippy and test gates CI runs for
every feature set; `--gtk` adds the display tests under a throwaway home. Each
script in `tools/` starts with what it does and how to run it.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
