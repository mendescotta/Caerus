#!/bin/sh
set -e

MODE=install
SCOPE=system
for arg in "$@"; do
    case "$arg" in
        --uninstall) MODE=uninstall ;;
        --user) SCOPE=user ;;
        *)
            echo "Usage: $0 [--user] [--uninstall]" >&2
            exit 1
            ;;
    esac
done

SRC_DIR="$(cd "$(dirname "$0")" && pwd)"

if [ "$SCOPE" = system ]; then
    # Helper discovery and the polkit action use the fixed /usr layout, so
    # installs require it. Uninstall also accepts another absolute prefix to
    # clean up an older non-/usr install, but never a relative or `..` path.
    # Both checks run before any file is installed or removed.
    PREFIX="${PREFIX:-/usr}"
    case "$MODE:$PREFIX" in
        install:/usr | uninstall:/*) ;;
        *)
            echo "Unsupported system PREFIX: $PREFIX. Caerus requires PREFIX=/usr for helper discovery and polkit authorization." >&2
            exit 1
            ;;
    esac
    case "$PREFIX/" in
        */../* | */./*)
            echo "Unsupported system PREFIX: $PREFIX. Use a normalized absolute path." >&2
            exit 1
            ;;
    esac
    if [ "$(id -u)" -ne 0 ]; then
        flag=""
        [ "$MODE" = uninstall ] && flag=" --uninstall"
        echo "System-wide mode needs root, e.g.:" >&2
        echo "  sudo $0$flag   (or doas)" >&2
        echo "...or add --user for a no-root, this-user-only install." >&2
        exit 1
    fi
    BINDIR="$PREFIX/bin"
    LIBEXECDIR="$PREFIX/libexec"
    DATADIR="$PREFIX/share"
else
    if [ "$(id -u)" -eq 0 ]; then
        echo "--user mode shouldn't run as root — it writes into the" >&2
        echo "invoking user's own home directory. Drop --user to install" >&2
        echo "system-wide instead." >&2
        exit 1
    fi
    DATADIR="${XDG_DATA_HOME:-$HOME/.local/share}"
fi

DESKTOP_FILE="$DATADIR/applications/org.voidlinux.caerus.desktop"
APP_ICON="$DATADIR/icons/hicolor/scalable/apps/org.voidlinux.caerus.svg"

# Symbolic icons are embedded in Caerus. Older path-only manifests cannot
# establish ownership of a shared icon after another package replaces it.
APP_ICON_RECORD="$DATADIR/caerus/installed-app-icon"
APP_ICON_SOURCE="$SRC_DIR/caerus/data/icons/hicolor/scalable/apps/org.voidlinux.caerus.svg"

app_icon_identity() {
    # stat does not follow symlinks by default. Include ctime to detect an
    # in-place replacement or an inode reused by a different file.
    # GNU and BusyBox stat take -c; the BSD stat on Chimera only takes -f.
    if stat -c '' / >/dev/null 2>&1; then
        LC_ALL=C TZ=UTC0 stat -c '%d:%i:%z' -- "$APP_ICON"
    else
        LC_ALL=C stat -f '%d:%i:%Fc' -- "$APP_ICON"
    fi
}

owns_app_icon() {
    [ -f "$APP_ICON_RECORD" ] &&
        identity=$(app_icon_identity 2>/dev/null) &&
        [ "$identity" = "$(cat "$APP_ICON_RECORD")" ]
}

install_app_icon() {
    if [ -e "$APP_ICON" ] || [ -L "$APP_ICON" ]; then
        if ! owns_app_icon; then
            echo "Keeping existing $APP_ICON."
            return
        fi
    fi
    if [ "$SCOPE" = system ]; then
        install -Dm644 "$APP_ICON_SOURCE" "$APP_ICON"
    else
        ln -sfT "$APP_ICON_SOURCE" "$APP_ICON"
    fi
    mkdir -p "$(dirname "$APP_ICON_RECORD")"
    app_icon_identity > "$APP_ICON_RECORD"
}

refresh_desktop_caches() {
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -f -t "$DATADIR/icons/hicolor" >/dev/null 2>&1 || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$DATADIR/applications" >/dev/null 2>&1 || true
    fi
}

if [ "$MODE" = uninstall ]; then
    if [ "$SCOPE" = system ]; then
        rm -fv \
            "$BINDIR/caerus" \
            "$LIBEXECDIR/caerus-helper" \
            "$DATADIR/polkit-1/actions/org.voidlinux.caerus.policy" \
            "$DATADIR/metainfo/org.voidlinux.caerus.metainfo.xml" \
            "$DESKTOP_FILE"
    else
        rm -fv "$DESKTOP_FILE"
    fi
    if owns_app_icon; then
        rm -fv "$APP_ICON"
    fi
    rm -f "$APP_ICON_RECORD" "$DATADIR/caerus/installed-icons"
    rmdir "$(dirname "$APP_ICON_RECORD")" 2>/dev/null || true
    refresh_desktop_caches
    echo "Uninstalled ($SCOPE)."
    exit 0
fi

if [ "$SCOPE" = system ]; then
    TARGET_DIR="$SRC_DIR/target/release"
    if [ ! -x "$TARGET_DIR/caerus" ] || [ ! -x "$TARGET_DIR/caerus-helper" ]; then
        echo "Build first: cargo build --release" >&2
        exit 1
    fi

    install -Dm755 "$TARGET_DIR/caerus" "$BINDIR/caerus"
    install -Dm755 "$TARGET_DIR/caerus-helper" "$LIBEXECDIR/caerus-helper"
    install -Dm644 "$SRC_DIR/caerus/data/org.voidlinux.caerus.policy" \
        "$DATADIR/polkit-1/actions/org.voidlinux.caerus.policy"
    install -Dm644 "$SRC_DIR/caerus/data/org.voidlinux.caerus.desktop" "$DESKTOP_FILE"
    install -Dm644 "$SRC_DIR/caerus/data/org.voidlinux.caerus.metainfo.xml" \
        "$DATADIR/metainfo/org.voidlinux.caerus.metainfo.xml"
    install_app_icon

    refresh_desktop_caches
    echo "Installed. Launch with: caerus"
else
    if [ -x "$SRC_DIR/target/release/caerus" ]; then
        BIN="$SRC_DIR/target/release/caerus"
    elif [ -x "$SRC_DIR/target/debug/caerus" ]; then
        BIN="$SRC_DIR/target/debug/caerus"
    else
        echo "Build first: cargo build (or cargo build --release)" >&2
        exit 1
    fi

    mkdir -p "$(dirname "$DESKTOP_FILE")" "$(dirname "$APP_ICON")"
    # Desktop entries unescape string values before parsing Exec quoting.
    # Backslashes therefore need four copies, and quoted special characters
    # need two. Percent signs are escaped separately as Exec field codes.
    exec_bin=$(printf '%s' "$BIN" | sed \
        -e 's/\\/\\\\\\\\/g' \
        -e 's/"/\\\\"/g' \
        -e 's/`/\\\\`/g' \
        -e 's/\$/\\\\$/g' \
        -e 's/%/%%/g')
    # GIO checks the first executable before expanding %% field codes. Keep
    # env as that executable so percent signs in the checkout path also work.
    while IFS= read -r line; do
        case "$line" in
            # CAERUS_DEV lets a build-tree binary find its sibling helper.
            Exec=caerus) printf 'Exec=env -- CAERUS_DEV=1 "%s"\n' "$exec_bin" ;;
            *) printf '%s\n' "$line" ;;
        esac
    done < "$SRC_DIR/caerus/data/org.voidlinux.caerus.desktop" > "$DESKTOP_FILE"
    install_app_icon

    refresh_desktop_caches
    echo "Registered $BIN for this user."
    echo "(Re)launch caerus — the desktop shell will now show its real icon and name."
fi
