#!/bin/sh
# Assemble and verify the Void x86_64 glibc release from existing release builds.
# Run from the checkout root. Usage: scripts/package-release.sh DIST_DIRECTORY
set -eu
umask 022

dist=${1:?Specify the release output directory}
asset=caerus-void-linux-x86_64-glibc.tar.gz
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
stage="$work/caerus"
mkdir -p "$stage/target/release" "$stage/caerus/data"
install -m 0755 target/release/caerus target/release/caerus-helper "$stage/target/release/"
install -m 0755 install.sh "$stage/"
install -m 0644 LICENSE README.md "$stage/"
for name in desktop metainfo.xml policy; do
    install -m 0644 "caerus/data/org.voidlinux.caerus.$name" "$stage/caerus/data/"
done
icon=icons/hicolor/scalable/apps/org.voidlinux.caerus.svg
install -Dm0644 "caerus/data/$icon" "$stage/caerus/data/$icon"

mkdir -p "$dist"
tar -C "$work" -czf "$dist/$asset" caerus
(cd "$dist" && sha256sum "$asset" > SHA256SUMS)
mkdir "$work/download"
cp "$dist/$asset" "$dist/SHA256SUMS" "$work/download/"
cd "$work/download"
sha256sum -c SHA256SUMS
printf '%s\n' modified >> "$asset"
if sha256sum -c SHA256SUMS --status; then
    echo "Checksum accepted a modified archive" >&2
    exit 1
fi
