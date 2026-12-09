## Caerus 0.9.0

- Review native package changes before applying them. Caerus compares the
  preview with the package manager's actual plan, including dependencies,
  and asks the package manager to proceed only when the plans match.
- After an install, upgrade or removal, a report-only note lists the runit
  services, programs and session processes still using replaced libraries,
  and says when a reboot is advisable after a kernel update.
- Review configuration files left as `.new-<version>` (XBPS) or `.apk-new`
  (APK) next to ones you changed: see a diff, then use the new version
  (yours is kept as `.caerus-old`) or keep yours.
- Package details show every repository copy and, on XBPS, the repository
  an installed package came from. On APK you can add repositories with an
  optional signing key, checked by its SHA-256 fingerprint.
- The package list and Updates page reload when the package database
  changes outside Caerus. The package table remembers its column layout.
- Discover Flatpak applications from configured remotes and choose the user
  or system installation scope for installs, updates, removals and remote
  management. Transactions show per-app progress, and app pages link to
  every AppStream URL (http and https only).
- Add and update AppImages with a review of the extraction method and
  download integrity. Static extraction uses squashfs-tools. Runtime
  extraction requires explicit consent, and updates disclose when GitHub
  does not supply an asset digest. Launch options set extra arguments and
  environment variables. AppImages set up by Gear Lever or by hand are
  listed and can be taken over, keeping links and URL handlers working.
- Find AppImages in the appimage.github.io catalogue: an Explore page with
  categories, search, and installs from the app's latest GitHub release.
- Update firmware through fwupd when it is available: devices, releases,
  confirmation before installing and a warning for updates that affect disk
  encryption. Caerus never contacts LVFS on its own.
- The optional built-in theme can follow the desktop accent colour.
- Caerus embeds its symbolic icons. The installer preserves shared icons
  from older installations and removes its app icon only when its receipt
  still matches the installed file.
- The release archive is built for x86_64 Void Linux with glibc. Void musl,
  Chimera and Alpine 3.23 or later build from source. The optional Adwaita
  feature builds the same workflows with a libadwaita interface.
