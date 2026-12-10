<img src="caerus/data/icons/hicolor/scalable/apps/org.voidlinux.caerus.svg" width="96" height="96" align="center">

# Caerus

A GTK4 package manager for [Void Linux](https://voidlinux.org/) (XBPS), [Chimera Linux](https://chimera-linux.org/) (APK) and
[Alpine Linux](https://alpinelinux.org/) 3.23+ (APK).

<img src="screenshots/main-window.png" width="100%" alt="Caerus main window">

Discover groups applications available from your enabled repositories:

<img src="screenshots/discover.png" width="100%" alt="Discover catalog with its sections">

## Features

- Packages, Updates and Discover views, with searchable transaction history
- Search by relevance, sort and bulk-mark packages
- The package table remembers its column visibility, order, widths and sort between runs
- Filter by state, repository or custom exclude patterns
- Install, upgrade, remove, purge, force remove, hold and repo-lock
- Full system upgrade, orphan removal, cache cleanup, kernel purge
- Configuration files: review the `.new-<version>` (XBPS) or `.apk-new` (APK) files
  left next to configuration you modified, see a diff, then use the new version
  (yours is kept as `.caerus-old`) or keep yours
- Repository and alternatives management; package details show where an installed
  package came from (XBPS) and every repository copy with its version. On APK you can
  add repositories (kept in `/etc/apk/repositories.d/caerus.list`, removable from
  Caerus) with an optional signing key: pick a `.rsa.pub`/`.pem` public key, compare
  its SHA-256 fingerprint and Caerus installs it into `/etc/apk/keys`
- Dependency-aware previews before anything is applied; mixed changes are
  reviewed and applied one step at a time
- The package list and Updates page reload by themselves when the package database
  is changed outside Caerus (for example `xbps-install` in a terminal); a pending-changes
  review is never interrupted
- Per-package progress, copyable logs and detailed history
- After a successful install, upgrade or removal, a report-only note lists the
  runit services, programs and session processes still using replaced libraries
  and whether a reboot is advisable after a kernel update (nothing is restarted
  automatically)
- Discover combines a curated catalog with conservative classification of repository
  packages; ambiguous applications appear in Uncategorized (can be hidden)
- Adaptive layout: sidebar, package table and inspector on desktop; bottom
  navigation and a separate details page in narrow windows
- Updates page with per-package selection, download sizes and a total;
  upgrading everything keeps the full system upgrade, a subset goes through
  the pending-changes review
- Color scheme setting (System, Light, Dark) that also works without a desktop
  portal, plus an optional built-in green theme with light and dark variants
  (off by default; plain-GTK build only) that follows the desktop accent
  colour (your GTK 4 `accent_bg_color`, else the portal accent) unless
  "Use desktop accent colour" is turned off
- Progress card with phases and collapsible output when applying changes, and
  toasts for results that do not need a dialog
- Flatpak browsing, install, update and remove, plus a remote manager (add,
  remove, "Add Flathub" onboarding), with a user/system scope toggle; appears
  only when a `flatpak` binary is on the system and is otherwise invisible;
  app details link to the website, issue tracker, donation, help, source and
  more from AppStream, and only http(s) links are ever clickable
- AppImage management (integrate, update and remove local `.AppImage`
  files), entirely user-scope: desktop entry and icon extraction into
  `~/Applications`/`~/.local/share`, with GitHub-release update checking
  and per-app launch options (extra arguments and environment variables,
  written into the launcher's `Exec=` lines). AppImages set up by another
  tool (such as Gear Lever) or by hand are listed as "Not managed by Caerus"
  and can be taken over: Caerus moves the file into `~/Applications`,
  repoints links and hidden URL-handler launchers, and trashes the old
  launcher, after showing every file it will change
- Firmware updates through fwupd: a device list with an "update available"
  badge, details with the available releases and an LVFS "read more" link
  (http(s) only), live updates from the daemon's signals, a stale-metadata
  banner (Caerus never contacts LVFS on its own: refreshing is a click) and a
  battery banner. Installing asks for confirmation (with a recovery-key
  acknowledgment for updates that affect disk encryption), installs exactly
  the release you reviewed, is disabled while fwupd reports a problem such as
  AC power required or low battery, and runs `fwupdmgr` as your user (fwupd does its own polkit authorization). The
  page appears only when the system bus offers `org.freedesktop.fwupd`
  (install `fwupd`); build without it by keeping the other defaults, e.g.
  `--no-default-features --features xbps,flatpak,appimage` (`apk,flatpak,appimage` on Alpine);
  one of `xbps`/`apk` must stay enabled

The GUI runs unprivileged. Only the small `caerus-helper` is elevated, through
polkit (`pkexec`), so a polkit authentication agent must be running.

## Install

The installer builds the latest published stable release and offers to install it:

```sh
curl -fsSL https://raw.githubusercontent.com/mendescotta/Caerus/main/get-caerus.sh | sh
```

It detects Void, Chimera or Alpine and installs missing build dependencies with
`xbps-install` or `apk` (through `doas` or `sudo`). Set `CAERUS_REF=main` to
build the development branch, or set `CAERUS_SRC_DIR` to a new checkout path.
By default the bootstrap creates a fresh `Caerus.XXXXXX` directory in the
current directory. It uses a fresh build directory and Cargo's locked
dependency graph.

### Void Linux x86_64 glibc binary archive

Download `caerus-void-linux-x86_64-glibc.tar.gz` and `SHA256SUMS` from the
same release into one directory. The archive uses the XBPS backend and plain
GTK4 with optional Flatpak and AppImage support. Use an up-to-date x86_64
Void glibc installation with `libxbps`, `gtk4`, `polkit` and a running
authentication agent. Install `flatpak` to expose the Flatpak page and
`squashfs-tools` for static AppImage extraction. AppImage updates use `curl`.

```sh
sha256sum -c SHA256SUMS
tar -xzf caerus-void-linux-x86_64-glibc.tar.gz
cd caerus
```

As root, run `./install.sh`. Launch `caerus` from your desktop session.
Run `./install.sh --uninstall` as root from the extracted directory to
remove the installed files. Build from source on Void musl, Alpine and Chimera.

### Building by hand

Void Linux:

```sh
xbps-install -S git rust cargo gtk4-devel libxbps-devel glib-devel clang pkg-config polkit curl
cargo build --release --locked
```

Chimera Linux:

```sh
apk add git rust cargo gtk4-devel glib-devel pkgconf polkit curl
cargo build --release --locked -p caerus -p caerus-helper --no-default-features --features caerus/apk,caerus/flatpak,caerus/appimage
```

Alpine Linux (3.23 or newer, which ship apk-tools 3):

```sh
apk add git rust cargo build-base gtk4.0-dev glib-dev pkgconf polkit curl
cargo build --release --locked -p caerus -p caerus-helper --no-default-features --features caerus/apk,caerus/flatpak,caerus/appimage
```

`gtk4.0-dev` is in Alpine's `community` repository; enable it with
`setup-apkrepos -c` if `apk add` cannot find it. Alpine edge works too, and so
do derivatives that set `ID_LIKE=alpine` (such as postmarketOS). For a desktop
to run Caerus in, `setup-desktop gnome` installs GNOME with GDM and a polkit
agent.

Add `--features caerus/adwaita` for the libadwaita look. It needs `libadwaita-devel`
on Void and Chimera, or `libadwaita-dev` on Alpine. Then install system-wide with `./install.sh` as root, or register the
build for your user only with `./install.sh --user`. Both accept `--uninstall`.
System-wide installation requires the `/usr` layout; custom `PREFIX` values
are rejected because helper discovery and polkit authorization use fixed paths.
To remove an older install from another prefix, run
`PREFIX=/usr/local ./install.sh --uninstall` as root.

A release build only uses the root-owned `/usr/libexec/caerus-helper` and
`/usr/bin/pkexec`. To run a build tree that has no system install, set
`CAERUS_DEV=1`: the helper is then also looked up beside the binary, through
`CAERUS_HELPER_PATH` and in `PATH`. `./install.sh --user` launchers and the
bootstrap script's "run" choices set it for you; debug builds always behave
this way.

Caerus embeds its symbolic icons with `glib-compile-resources`, supplied by the
GLib development package. Upgrades and uninstall leave legacy shared icons in
place because earlier versions could not identify which package owns them.

## APK backend (Chimera, Alpine)

The helper detects Chimera, Alpine and their derivatives (`ID_LIKE`)
through `/etc/os-release` and runs `apk`. The bootstrap script (`get-caerus.sh`) requires
`apk query --fields name --format json apk-tools` to succeed. Search, details, repositories,
previews, install, remove, updates and system upgrades work. Removal previews
follow the whole reverse-dependency chain, and a removal that apk would not
carry out (because something else still needs the package) is refused with the
reason. Void-only tools (purge, hold, repo-lock, kernel purge, alternatives,
orphan removal, cache cleanup, reconfigure, force remove) are disabled.

APK treats `/etc/apk/world` as a set of constraints: removing a package drops
its constraint, so its files stay if something else still requires it. New
installs use `apk add`; marked upgrades use `apk upgrade` and do not add the
package to the world file.

## Development

A ready-made Void Linux development environment, including one that shows the GTK
interface in the browser, is available through [Codespaces](.devcontainer/README.md).
Repository review settings and their schema validator are described in
[CodeRabbit configuration](.github/coderabbit.md).

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo clippy -p caerus --all-targets --no-default-features --features apk,flatpak,appimage,adwaita --locked -- -D warnings
cargo test -p caerus --no-default-features --features apk,flatpak,appimage,adwaita --locked
```

For a minimal backend-only check, run
`cargo test -p caerus --locked --no-default-features --features xbps` or
substitute `apk` for `xbps`.

The GTK smoke test needs a display (CI runs it under `xvfb-run`):
`cargo test -p caerus -- --ignored --test-threads=1`. It uses an unprivileged
helper fixture and never changes host packages. `scripts/debug-run.sh` runs a
debug build with full logging and core dumps; `CAERUS_TRACE_STARTUP=1` logs
startup milestones.

`scripts/test-apk-distros.sh` builds and exercises the APK backend in fresh
Chimera, Alpine and Alpine edge containers (podman): unit tests, the `apk query`
calls, the helper protocol, `install.sh` and a GUI launch under a virtual
display. Pass images (`alpine:3.24`) to pick others, or `ssh:HOST` to run the
same checks over SSH. Use a root login on a disposable machine because the
checks change its packages.
Logs and screenshots go to `temp/apk-distros/`.

To rehearse a Void binary release, run `scripts/package-release.sh dist` after
the release build, then `scripts/test-release-archive.sh dist docker`. The
second command verifies the downloaded checksum, installs the archive in a
disposable Void container, checks the polkit helper path, opens the GUI as a
regular user under Xvfb, and uninstalls it.

To verify Discover candidates against Void's official binary repository, run
`python3 scripts/check-discover-void.py --desktop-files PACKAGE...`.
The checker ignores configured third-party repositories, fetches metadata in
memory, and reports package versions and desktop filenames as JSON. Use
`--output PATH` to save the report. Results apply to the host XBPS architecture;
other architectures may provide a different set of packages. No packages are
installed or repository configuration changed.

Find more candidates with `python3 scripts/check-discover-void.py --discover --nonfree
--output /tmp/discover-candidates.json`, then review the suggestions and verify selected
names with `--desktop-files`. Use `--catalog --nonfree` to audit existing aliases.
The search rules, verification evidence and coverage counts
are documented in [Discover coverage](scripts/discover/README.md). Offline checker tests:
`python3 scripts/test-check-discover-void.py`.

### Scripts

| Script | What it does |
| --- | --- |
| `get-caerus.sh` | Installer: detects Void, Chimera or Alpine, installs build dependencies, builds, then offers to install |
| `install.sh` | Installs a build system-wide (`/usr`) or for one user (`--user`); `--uninstall` removes it |
| `scripts/debug-run.sh` | Runs the `daily` profile (XBPS or APK, chosen from `/etc/os-release`) with full logging and core dumps. `--no-build` uses the existing `daily` binary. `--fatal-criticals` aborts on the first GLib critical. |
| `scripts/test-apk-distros.sh` | APK backend checks in Chimera/Alpine containers or over SSH |
| `scripts/check-discover-void.py` | Verifies and finds Discover packages in Void's official repository |
| `scripts/check-coderabbit.py` | Validates `.coderabbit.yaml` against CodeRabbit's schema (`uv run`) |
| `scripts/audit.sh` | Flags `unwrap`, `expect`, `downcast`, `panic!`, `unsafe` and `TODO` in Rust sources into `audit-report.json` (needs `rg`) |
| `scripts/test-*.py` | Offline tests for the installer, prefix checks, user install and checkers; CI runs them |

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).
