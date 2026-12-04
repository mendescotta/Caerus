## Caerus 0.9.0

- Review native package changes before applying them. Caerus compares the
  preview with the package manager's actual plan, including dependencies,
  and asks the package manager to proceed only when the plans match.
- Discover Flatpak applications from configured remotes and choose the user
  or system installation scope for installs, updates, removals and remote
  management.
- Add and update AppImages with a review of the extraction method and
  download integrity. Static extraction uses squashfs-tools. Runtime
  extraction requires explicit consent, and updates disclose when GitHub
  does not supply an asset digest.
- Caerus embeds its symbolic icons. The installer preserves shared icons
  from older installations and removes its app icon only when its receipt
  still matches the installed file.
- The release archive is built for x86_64 Void Linux with glibc. Void musl,
  Chimera and Alpine 3.23 or later build from source. The optional Adwaita
  feature builds the same workflows with a libadwaita interface.
