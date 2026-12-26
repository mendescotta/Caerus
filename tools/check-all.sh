#!/bin/sh
# Runs the local equivalent of CI's lint and test gates for every feature
# combination CI checks (XBPS, XBPS+adwaita, APK+flatpak+appimage+adwaita):
# rustfmt, clippy -D warnings and the unit tests.
#
# Usage: tools/check-all.sh [--quick] [--apk] [--gtk]
#   --quick  only the base feature set (XBPS, or APK with --apk)
#   --apk    only the APK feature sets, for Chimera and Alpine where libxbps
#            (needed by the XBPS builds) is not available; the adwaita set
#            runs when pkg-config finds libadwaita-1
#   --gtk    also run the ignored GTK/fixture tests (needs a display) under a
#            throwaway HOME/XDG dirs so they cannot touch the real config
# Exits non-zero at the first failing gate. Extra cargo flags can be passed in
# CARGO_FLAGS (default: --offline, so run `cargo fetch --locked` once first or
# pass CARGO_FLAGS=--locked).
set -eu
cd "$(dirname "$0")/.."
flags=${CARGO_FLAGS:---offline}

quick=''
apk=''
gtk=''
for opt in "$@"; do
    case $opt in
        --quick) quick=1 ;;
        --apk) apk=1 ;;
        --gtk) gtk=1 ;;
        *) echo "unknown option: $opt" >&2; exit 2 ;;
    esac
done
apk_features=caerus/apk,caerus/flatpak,caerus/appimage
gtk_args='-p caerus'
if [ -n "$apk" ]; then
    # caerus-helper has no features; the APK sets leave out caerus-xbps.
    set -- "-p caerus -p caerus-helper --no-default-features --features $apk_features"
    if [ -z "$quick" ] && pkg-config --exists libadwaita-1 2>/dev/null; then
        set -- "$@" "-p caerus --no-default-features --features $apk_features,caerus/adwaita"
    fi
    gtk_args="-p caerus --no-default-features --features $apk_features"
elif [ -n "$quick" ]; then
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
        cargo test $flags $gtk_args -- --ignored --test-threads=1 >"$fake/log" 2>&1 \
        || { cat "$fake/log" >&2; echo "ignored tests failed" >&2; exit 1; }
    grep -E '^test result|FAILED|panicked' "$fake/log" || true
fi
echo "== all gates passed"
