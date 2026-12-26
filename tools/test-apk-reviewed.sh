#!/bin/sh
# Exercise the real reviewed helper protocol in a disposable Alpine or Chimera container.
# Use CONTAINER_NETWORK=host for rootless Podman hosts unable to mount sysfs.
# Repositories are cleared before running APK so no package downloads occur.
# Usage: tools/test-apk-reviewed.sh [docker|podman] [APK image]
set -eu
engine=${1:-docker}
image=${2:-alpine:3.24}
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
repo=$(CDPATH='' cd -- "$(dirname "$0")/.." && pwd)
# Static, to run in any image.
RUSTFLAGS='-C target-feature=+crt-static' cargo build --locked --manifest-path "$repo/Cargo.toml" \
    -p caerus-helper --target-dir "$scratch/target"
"$engine" run --rm --network="${CONTAINER_NETWORK:-none}" -i -v "$scratch/target/debug/caerus-helper:/fixture/helper:ro" "$image" sh -eu <<'INNER'
: > /etc/apk/repositories
# Build the same dependency graph on both distros using installed packages.
apk add --no-network --interactive=no --virtual .caerus-held apk-tools
apk add --no-network --interactive=no --virtual .caerus-parent .caerus-held
apk add --no-network --interactive=no --virtual .caerus-leaf apk-tools
apk add --no-network --interactive=no --virtual .caerus-remove .caerus-leaf
apk del --no-network --interactive=no .caerus-leaf
cp /etc/apk/world /tmp/world.before
run_review() {
    printf '%s\nQUIT\n' "$1" | /fixture/helper > /tmp/response
    cat /tmp/response
}
# .caerus-parent depends on .caerus-held. APK would otherwise drop its
# world entry without removing a package or asking for confirmation.
run_review 'REMOVE .caerus-held @EXPECT .caerus-held-wrong:remove'
grep -q '^ERROR' /tmp/response
cmp /tmp/world.before /etc/apk/world

# Derive versions from this image's actual offline solver output.
removal_rows() {
    apk del --no-network --simulate --no-progress -- "$@" > /tmp/plan
    awk '/^\([0-9]+\/[0-9]+\) Purging / {gsub(/[()]/, "", $4); printf "%s%s-%s:remove", sep, $3, $4; sep=","}' /tmp/plan
}
plan=$(removal_rows .caerus-remove)
case "$plan" in *,*) ;; *) echo "Expected two removal rows, got: $plan" >&2; exit 1 ;; esac
run_review 'REMOVE .caerus-remove @EXPECT .caerus-remove-wrong:remove'
grep -q '^ERROR' /tmp/response
cmp /tmp/world.before /etc/apk/world
apk info -e .caerus-remove >/dev/null
# A mixed removal that also drops a world constraint is refused.
run_review "REMOVE .caerus-held .caerus-remove @EXPECT $plan"
grep -q '^ERROR' /tmp/response
cmp /tmp/world.before /etc/apk/world
apk info -e .caerus-remove >/dev/null
# Negated world dependencies do not produce APK's blocked-removal diagnostic.
# Seed a conflicting entry to exercise the invisible world delta. Removing it
# with .caerus-remove gives the same package rows as the original world state.
test "$(removal_rows .caerus-held .caerus-remove)" = "$plan"
awk -F= '$1 != ".caerus-held"' /tmp/world.before > /tmp/world.conflict
printf '%s\n' '!.caerus-held' >> /tmp/world.conflict
cat /tmp/world.conflict > /etc/apk/world
test "$(removal_rows .caerus-held .caerus-remove)" = "$plan"
if grep -q 'not removed due to' /tmp/plan; then exit 1; fi
cp /lib/apk/db/installed /tmp/installed.before
run_review "REMOVE .caerus-held .caerus-remove @EXPECT $plan"
grep -q '^ERROR APK would also change world constraints' /tmp/response
cmp /tmp/world.conflict /etc/apk/world
cmp /tmp/installed.before /lib/apk/db/installed
cat /tmp/world.before > /etc/apk/world
printf '%s\n' '!local/feature' >> /etc/apk/world
run_review "REMOVE .caerus-remove @EXPECT $plan"
if grep -q '^ERROR' /tmp/response; then exit 1; fi
test "$(grep -cx OK /tmp/response)" -eq 2
if apk info -e .caerus-remove >/dev/null; then exit 1; fi
if apk info -e .caerus-leaf >/dev/null; then exit 1; fi
grep -Fxq '!local/feature' /etc/apk/world
test -z "$(find /etc/apk/commit_hooks.d -name '*caerus-*' -print)"
INNER
