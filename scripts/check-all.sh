#!/bin/sh
# Runs the local equivalent of CI's lint and test gates for every feature
# combination CI checks (XBPS, XBPS+adwaita, APK+flatpak+appimage+adwaita):
# rustfmt, clippy -D warnings and the unit tests.
#
# Usage: scripts/check-all.sh [--quick]
#   --quick  only the default (XBPS) feature set
# Exits non-zero at the first failing gate. Extra cargo flags can be passed in
# CARGO_FLAGS (default: --offline).
set -eu
cd "$(dirname "$0")/.."
flags=${CARGO_FLAGS:---offline}

if [ "${1:-}" = "--quick" ]; then
    set -- "--workspace"
else
    set -- "--workspace" \
        "--workspace --features caerus/adwaita" \
        "-p caerus --no-default-features --features apk,flatpak,appimage,adwaita"
fi

echo "== cargo fmt --check"
cargo fmt --all -- --check

for args in "$@"; do
    echo "== clippy $args"
    # shellcheck disable=SC2086
    cargo clippy $flags $args --all-targets -- -D warnings
    echo "== test $args"
    # shellcheck disable=SC2086
    cargo test $flags $args 2>&1 | grep -E '^test result|FAILED|panicked|^error' || true
    # shellcheck disable=SC2086
    cargo test $flags $args >/dev/null 2>&1 || { echo "tests failed for: $args" >&2; exit 1; }
done
echo "== all gates passed"
