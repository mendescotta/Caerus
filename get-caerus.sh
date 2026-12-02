#!/bin/sh
set -e

REPO_URL="https://github.com/mendescotta/Caerus.git"
SRC_DIR="${CAERUS_SRC_DIR:-$PWD/Caerus}"
# A release tag by default; CAERUS_REF=main builds the development branch.
REF="${CAERUS_REF:-}"

TTY=/dev/tty

ask() {
    prompt="$1"
    default="$2"
    reply=""
    answered=""
    if [ "$default" = "y" ]; then suffix="[Y/n]"; else suffix="[y/N]"; fi
    if { printf '%s %s ' "$prompt" "$suffix" > "$TTY"; } 2>/dev/null; then
        # EOF or a failed read is not an answer, and never consent to change
        # the system: only a real (even empty) line selects the default.
        if read -r reply < "$TTY" 2>/dev/null; then answered=1; fi
    fi
    [ -n "$answered" ] || return 1
    case "$reply" in
        "") [ "$default" = "y" ] ;;
        [Yy]*) return 0 ;;
        *) return 1 ;;
    esac
}

os_id=""
os_like=""
if [ -r /etc/os-release ]; then
    os_id="$(. /etc/os-release && echo "${ID:-}")"
    os_like="$(. /etc/os-release && echo "${ID_LIKE:-}")"
fi
case " $os_id $os_like " in
    *" alpine "*) apk_distro=alpine ;;
    *" chimera "*) apk_distro=chimera ;;
    *) apk_distro="" ;;
esac

if [ -n "$apk_distro" ] && command -v apk >/dev/null 2>&1; then
    DISTRO=$apk_distro
    # The APK backend reads packages through `apk query`, new in apk-tools 3
    # (Alpine 3.23+).
    if ! apk query --fields name --format json apk-tools >/dev/null 2>&1; then
        echo "Caerus needs apk-tools 3 or newer; found: $(apk --version 2>&1)" >&2
        exit 1
    fi
    if [ "$DISTRO" = alpine ]; then
        BUILD_PKGS="gtk4.0-dev glib-dev pkgconf polkit build-base"
    else
        BUILD_PKGS="gtk4-devel glib-devel pkgconf polkit"
    fi
    has_pkg() { apk info -e "$1" >/dev/null 2>&1; }
    pkg_install="apk add --interactive=no"
    # The xbps backend links libxbps; APK systems build the APK backend instead,
    # with the same feature set the README documents.
    build() {
        cargo build --release -p caerus -p caerus-helper \
            --no-default-features --features caerus/apk,caerus/flatpak,caerus/appimage
    }
elif command -v xbps-install >/dev/null 2>&1; then
    DISTRO=void
    BUILD_PKGS="gtk4-devel libxbps-devel glib-devel clang pkg-config polkit"
    has_pkg() { xbps-query "$1" >/dev/null 2>&1; }
    pkg_install="xbps-install -Sy"
    build() { cargo build --release; }
else
    echo "Caerus supports Void Linux (XBPS) and Chimera or Alpine Linux (APK);" >&2
    echo "neither 'xbps-install' nor a Chimera/Alpine 'apk' was found." >&2
    exit 1
fi

as_root=""
if [ "$(id -u)" -ne 0 ]; then
    for tool in doas sudo; do
        if command -v "$tool" >/dev/null 2>&1; then
            as_root="$tool"
            break
        fi
    done
fi

missing_bins=""
for bin in git cargo rustc; do
    command -v "$bin" >/dev/null 2>&1 || missing_bins="$missing_bins $bin"
done
to_install=""
for pkg in $BUILD_PKGS; do
    has_pkg "$pkg" || to_install="$to_install $pkg"
done
case "$missing_bins" in *git*) to_install="$to_install git" ;; esac
case "$missing_bins" in *cargo*|*rustc*) to_install="$to_install rust cargo" ;; esac

if [ -n "$to_install" ]; then
    echo "Missing build dependencies:$to_install"
    if [ "$(id -u)" -ne 0 ] && [ -z "$as_root" ]; then
        echo "Install them as root ($pkg_install$to_install) and re-run." >&2
        exit 1
    fi
    if ask "Install them now via '${as_root:+$as_root }$pkg_install$to_install'?" y; then
        if ! $as_root $pkg_install $to_install; then
            # gtk4.0-dev lives in Alpine's community repository.
            [ "$DISTRO" = alpine ] &&
                echo "If packages were not found, enable the community repository (setup-apkrepos -c) and re-run." >&2
            exit 1
        fi
    else
        echo "Can't build without them — install manually and re-run." >&2
        exit 1
    fi
fi

if [ -z "$REF" ]; then
    # Capture Git's status before parsing: POSIX sh reports only the final
    # pipeline command's status, which would hide a failed remote lookup.
    if ! release_tags="$(git ls-remote --tags --refs --sort=-v:refname "$REPO_URL" 'v*')"; then
        echo "Could not look up Caerus releases. Check your network connection and retry." >&2
        exit 1
    fi
    REF="$(printf '%s\n' "$release_tags" | sed -n '1s|.*refs/tags/||p')"
    if [ -z "$REF" ]; then
        echo "No Caerus release tags were found. Set CAERUS_REF=main explicitly to build development code." >&2
        exit 1
    fi
fi
echo "Building Caerus $REF for $DISTRO."

if [ -d "$SRC_DIR/.git" ]; then
    # Reuse only a pristine checkout of the official repository, so the tree
    # that gets built (and installed as root) is exactly the announced release.
    origin="$(git -C "$SRC_DIR" remote get-url origin 2>/dev/null || true)"
    case "${origin%.git}" in
        "${REPO_URL%.git}") ;;
        *)
            echo "$SRC_DIR is a checkout of '${origin:-an unknown origin}', not $REPO_URL." >&2
            echo "Remove it or set CAERUS_SRC_DIR to somewhere else, then re-run." >&2
            exit 1
            ;;
    esac
    if [ -n "$(git -C "$SRC_DIR" status --porcelain --ignored=no)" ]; then
        echo "$SRC_DIR has local changes — commit or remove them, or set" >&2
        echo "CAERUS_SRC_DIR to somewhere else, then re-run." >&2
        exit 1
    fi
    echo "Found an existing checkout at $SRC_DIR — updating it to $REF."
    git -C "$SRC_DIR" fetch --depth 1 "$REPO_URL" "$REF"
    git -C "$SRC_DIR" checkout -q --detach FETCH_HEAD
elif [ -e "$SRC_DIR" ]; then
    echo "$SRC_DIR exists and isn't a git checkout — remove it or set" >&2
    echo "CAERUS_SRC_DIR to somewhere else, then re-run." >&2
    exit 1
else
    git clone --depth 1 --branch "$REF" "$REPO_URL" "$SRC_DIR"
fi

cd "$SRC_DIR"
build

echo
echo "Built. What now?"
echo "  r) Run it without installing (straight out of this build tree)"
echo "  u) Register for this user only — real icon/name in Alt-Tab etc.,"
echo "     still runs from this build tree, no root (./install.sh --user)"
echo "  i) Install system-wide (./install.sh as root)"
echo "  q) Nothing — I'll do it myself"
choice=q
if { printf 'Choice [r/u/i/q]: ' > "$TTY"; } 2>/dev/null; then
    read -r choice < "$TTY" 2>/dev/null || choice=q
fi

case "$choice" in
    [Rr]*)
        CAERUS_DEV=1 exec ./target/release/caerus
        ;;
    [Uu]*)
        ./install.sh --user
        CAERUS_DEV=1 exec ./target/release/caerus
        ;;
    [Ii]*)
        $as_root ./install.sh
        ;;
    *)
        echo "Built at $SRC_DIR/target/release/caerus."
        echo "Run 'CAERUS_DEV=1 ./target/release/caerus', './install.sh --user' to register it for this"
        echo "user (no root), or run './install.sh' as root to install"
        echo "system-wide — all from $SRC_DIR when ready."
        ;;
esac
