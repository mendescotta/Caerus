#!/bin/sh
# Runs the local equivalent of CI's lint and test gates for every feature
# combination CI checks (XBPS, XBPS+adwaita, APK+flatpak+appimage+adwaita):
# rustfmt, clippy -D warnings and the unit tests.
#
# Usage: scripts/check-all.sh [--quick] [--gtk]
#   --quick  only the default (XBPS) feature set
#   --gtk    also run the ignored GTK/fixture tests (needs a display) under a
#            throwaway HOME/XDG dirs so they cannot touch the real config
# Exits non-zero at the first failing gate. Extra cargo flags can be passed in
# CARGO_FLAGS (default: --offline).
set -eu
cd "$(dirname "$0")/.."
flags=${CARGO_FLAGS:---offline}

quick=''
gtk=''
for opt in "$@"; do
    case $opt in
        --quick) quick=1 ;;
        --gtk) gtk=1 ;;
        *) echo "unknown option: $opt" >&2; exit 2 ;;
    esac
done
if [ -n "$quick" ]; then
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
    log=$(mktemp)
    # shellcheck disable=SC2086
    if ! cargo test $flags $args >"$log" 2>&1; then
        cat "$log" >&2
        rm -f "$log"
        echo "tests failed for: $args" >&2
        exit 1
    fi
    grep -E '^test result|FAILED|panicked' "$log" || true
    rm -f "$log"
done
if [ -n "$gtk" ]; then
    echo "== ignored GTK/fixture tests (throwaway HOME)"
    fake=$(mktemp -d)
    trap 'rm -rf "$fake"' EXIT
    # Keep the real toolchain while HOME points at the throwaway directory.
    rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
    cargo_home=${CARGO_HOME:-$HOME/.cargo}
    # shellcheck disable=SC2086
    RUSTUP_HOME=$rustup_home CARGO_HOME=$cargo_home \
        HOME=$fake XDG_CONFIG_HOME=$fake/config XDG_DATA_HOME=$fake/data \
        XDG_CACHE_HOME=$fake/cache GSK_RENDERER=cairo \
        cargo test $flags -p caerus -- --ignored --test-threads=1 >"$fake/log" 2>&1 \
        || { cat "$fake/log" >&2; echo "ignored tests failed" >&2; exit 1; }
    grep -E '^test result|FAILED|panicked' "$fake/log" || true
fi
echo "== all gates passed"
