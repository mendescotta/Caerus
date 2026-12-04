#!/bin/sh
# Install and remove the packaged release on a disposable Void glibc system.
# Usage: scripts/test-release-archive.sh DIST_DIRECTORY [docker|podman]
# CONTAINER_NETWORK=host is supported for rootless Podman.
set -eu
dist=$(cd "${1:?Specify the directory containing the archive and SHA256SUMS}" && pwd)
engine=${2:-docker}
# Keep the worker shell below PID 1 so pkexec can identify its caller.
"$engine" run --rm -i --network="${CONTAINER_NETWORK:-bridge}" \
    -v "$dist:/download:ro" ghcr.io/void-linux/void-glibc-full:latest \
    sh -c 'sh -eu; result=$?; exit "$result"' <<'VOID'
xbps-install -Sy xbps
xbps-install -Suy
xbps-install -y libxbps gtk4 polkit dbus xvfb-run xorg-server-xvfb xwininfo dejavu-fonts-ttf

cd /download
sha256sum -c SHA256SUMS
mkdir /tmp/archive
tar -C /tmp/archive -xzf caerus-void-linux-x86_64-glibc.tar.gz
cd /tmp/archive/caerus
./install.sh
mkdir -p /run/dbus
dbus-uuidgen --ensure
dbus-daemon --system --fork
pkaction --action-id org.voidlinux.caerus.helper --verbose | grep -F /usr/libexec/caerus-helper
printf 'QUIT\n' | pkexec /usr/libexec/caerus-helper > /tmp/response
grep -q '^READY backend=xbps ' /tmp/response
grep -qx OK /tmp/response

useradd -m tester
runuser -u tester -- xvfb-run -a dbus-run-session -- sh -eu -c '
    export GDK_BACKEND=x11 GSK_RENDERER=cairo
    caerus > /tmp/gui.log 2>&1 &
    pid=$!
    trap "kill $pid 2>/dev/null || true" EXIT
    for _ in $(seq 1 30); do
        if xwininfo -root -tree | grep -q "\"Caerus\""; then exit 0; fi
        kill -0 "$pid" || break
        sleep 1
    done
    cat /tmp/gui.log >&2
    exit 1
'
./install.sh --uninstall
for installed in /usr/bin/caerus /usr/libexec/caerus-helper /usr/share/polkit-1/actions/org.voidlinux.caerus.policy; do
    test ! -e "$installed"
done
VOID
