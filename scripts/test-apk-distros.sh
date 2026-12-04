#!/bin/sh
# Build and exercise Caerus's APK backend inside Chimera and Alpine containers.
#
# Usage: scripts/test-apk-distros.sh [IMAGE | ssh:HOST ...]
#   default images: chimeralinux/chimera:latest alpine:latest alpine:edge
#   ssh:HOST  run on a disposable machine over SSH as root instead (e.g. a VM);
#             the source goes to a private scratch directory there and packages ARE changed on it
#   SRC=dir   tree to test (default: this checkout)
#   OUT=dir   where logs/screenshots go (default: ./temp/apk-distros)
#   GUI=0     skip the Xvfb GUI run
#
# Each image gets a fresh root container (podman, host network because rootless
# sysfs mounts fail here). The checkout is mounted read-only and copied into the
# container, so nothing on the host changes. Steps: install build deps, build
# the apk variant, run unit tests, probe every `apk query` the backend issues,
# drive caerus-helper over its line protocol (installs/removes `tree` inside
# the container only) and optionally screenshot the GUI under Xvfb.
#
# Exit status: 0 only if every image ran and reported zero failures; any
# FAIL line, container error or missing SUMMARY makes the script fail.
set -eu

here=${SRC:-$(cd "$(dirname "$0")/.." && pwd)}
out=${OUT:-$here/temp/apk-distros}
gui=${GUI:-1}
[ $# -gt 0 ] || set -- chimeralinux/chimera:latest alpine:latest alpine:edge
case "$gui" in 0|1) ;; *) echo "GUI must be 0 or 1" >&2; exit 1 ;; esac
mkdir -p "$out"

status=0
for img in "$@"; do
    tag=$(echo "$img" | tr '/:' '__')
    echo "##### $img -> $out/$tag.log"
    rc=0
    case $img in
        ssh:*)
            host=${img#ssh:}
            # A unique scratch directory per run: never delete a fixed path.
            remote=$(ssh "$host" 'mktemp -d /tmp/caerus-apk-test.XXXXXX') || { status=1; continue; }
            tar -C "$here" --exclude=./target --exclude=./.git --exclude=./temp --exclude=./.claude --exclude=./reports -cf - . |
                ssh "$host" "mkdir -p '$remote/src' '$remote/out' && tar -xf - -C '$remote/src'" || rc=1
            if [ $rc -eq 0 ]; then
                ssh "$host" "GUI=$gui sh '$remote/src/scripts/test-apk-distro-worker.sh' '$remote/src' '$remote/work' '$remote/out'" >"$out/$tag.log" 2>&1 || rc=$?
                scp -q "$host:$remote/out/*.png" "$out/" 2>/dev/null || true
            fi
            ssh "$host" "rm -rf '$remote'" || true
            ;;
        *)
            podman run --rm --net=host -e GUI="$gui" \
                -v "$here:/src:ro" -v "$out:/out" \
                -v "caerus-cargo-$tag:/root/.cargo" \
                "$img" sh /src/scripts/test-apk-distro-worker.sh /src /work /out >"$out/$tag.log" 2>&1 || rc=$?
            ;;
    esac
    grep -E '^(PASS|FAIL|SUMMARY)' "$out/$tag.log" || true
    # A run without its SUMMARY line died before finishing: that is a failure.
    grep -q '^SUMMARY .*: 0 failure(s)' "$out/$tag.log" || rc=1
    if [ $rc -ne 0 ]; then echo "FAILED: $img" >&2; status=1; fi
done
exit $status
