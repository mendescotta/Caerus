#!/bin/sh
# Worker for test-apk-distros.sh. Run only on a disposable APK system.
# Arguments: source directory, new work directory, output directory.
set -u
src=$1
work=$2
out=$3
mkdir -p "$work/build" "$work/log" || exit 1
export TMPDIR="$work/log"

step() { printf "\n=== %s\n" "$*"; }
ok() { printf "PASS %s\n" "$*"; }
bad() { printf "FAIL %s\n" "$*"; fails=$((fails + 1)); }
fails=0
# The test runner's own report of each failure, with its panic message.
failures() { sed -n '/^failures:$/,/^test result/p' "$1" | head -80; }
. /etc/os-release; VERSION_ID=${VERSION_ID:-rolling}
step "system: $ID $VERSION_ID / $(apk --version)"

if [ "$ID" = chimera ]; then
    deps="rust cargo clang gtk4-devel glib-devel pkgconf polkit jq curl"
    gui_deps="weston xwd imagemagick fonts-dejavu dbus"
else
    deps="rust cargo gtk4.0-dev glib-dev pkgconf polkit jq build-base curl"
    gui_deps="xvfb xwd imagemagick font-dejavu dbus"
fi
if [ "$GUI" = 1 ]; then deps="$deps $gui_deps"; fi
step "deps: $deps"
for d in $deps; do apk add -q --interactive=no "$d" >/dev/null 2>&1 || bad "could not install $d"; done
echo "rustc: $(rustc --version 2>&1)"

for f in "$src"/* "$src"/.[!.]*; do
    [ -e "$f" ] || continue
    case ${f##*/} in target|temp|.git|.claude|reports) continue ;; esac
    cp -a "$f" "$work/build/" || exit 1
done
cd "$work/build" || exit 1
step build
# A binary left over from an earlier build must not make a failed build pass.
rm -f target/release/caerus target/release/caerus-helper
if cargo build --release --locked -q -p caerus -p caerus-helper --no-default-features --features caerus/apk,caerus/flatpak,caerus/appimage >"$TMPDIR/build.log" 2>&1 \
    && [ -x target/release/caerus ] && [ -x target/release/caerus-helper ]; then ok build; else tail -30 "$TMPDIR/build.log"; bad build; fi
step "unit tests (caerus apk)"
if cargo test -q --locked -p caerus --no-default-features --features apk,flatpak,appimage >"$TMPDIR/t.log" 2>&1; then ok "caerus tests"; else bad "caerus tests"; failures "$TMPDIR/t.log"; fi
grep -E "^test result|FAILED|panicked" "$TMPDIR/t.log"
step "unit tests (helper)"
if cargo test -q --locked -p caerus-helper >"$TMPDIR/t.log" 2>&1; then ok "helper tests"; else bad "helper tests"; failures "$TMPDIR/t.log"; fi
grep -E "^test result|FAILED|panicked" "$TMPDIR/t.log"

step "apk queries used by the backend"
apk update -q || bad "repository index update"
F=name,version,description,arch,license,maintainer,url,file-size,installed-size,repositories
for q in "--from repositories" "--installed" "--upgradable"; do
    if ! apk query $q --fields $F --format json "*" >"$TMPDIR/q.json" 2>"$TMPDIR/q.err"; then
        bad "query $q failed: $(cat "$TMPDIR/q.err")"
    elif jq -e "type==\"array\" and length>0" "$TMPDIR/q.json" >/dev/null; then
        ok "query $q: $(jq length "$TMPDIR/q.json") records, sample: $(jq -c ".[0]|{name,version,repositories}" "$TMPDIR/q.json")"
    elif [ "$q" = --upgradable ] && jq -e "type==\"array\"" "$TMPDIR/q.json" >/dev/null 2>&1; then
        ok "query $q: 0 records"
    else
        bad "query $q: $(head -c 300 "$TMPDIR/q.err")"
    fi
done
apk query --fields depends --format json jq >"$TMPDIR/depends.json" &&
    jq -e '.[0].depends | length > 0' "$TMPDIR/depends.json" >/dev/null || bad "jq dependencies"
for field in --rdepends --contents --provides --replaces; do
    apk info "$field" musl >/dev/null || bad "info $field musl"
done

step "helper protocol"
# One helper session per step, with the package state checked in between, so
# a failed install followed by a failed remove cannot pass as "tree is absent".
helper() { printf "%s\n" "$@" "QUIT" | target/release/caerus-helper >"$TMPDIR/helper.log" 2>&1; }
# One command answers OK, and so does QUIT: two OKs and no ERROR in total.
helper_succeeded() { [ "$(grep -c "^OK" "$TMPDIR/helper.log")" -eq 2 ] && ! grep -q "^ERROR" "$TMPDIR/helper.log"; }
apk del --interactive=no -q tree >/dev/null 2>&1 || true
helper "SYNC" && helper_succeeded && ok "SYNC answered OK" || bad "SYNC not acknowledged: $(grep -v "^LOG" "$TMPDIR/helper.log" | head -3)"
helper "INSTALL tree" && helper_succeeded && apk info -e tree >/dev/null 2>&1 && ok "INSTALL tree installed it" || bad "INSTALL tree: $(grep -v "^LOG" "$TMPDIR/helper.log" | head -3)"
helper "REMOVE tree" && helper_succeeded && ! apk info -e tree >/dev/null 2>&1 && ok "REMOVE tree removed it" || bad "REMOVE tree: $(grep -v "^LOG" "$TMPDIR/helper.log" | head -3)"
helper "INSTALL --help" && [ "$(grep -c "^ERROR" "$TMPDIR/helper.log")" -eq 1 ] && ok "option-like package name refused" || bad "INSTALL --help not refused exactly once"
for verb in PURGE HOLD; do
    if helper "$verb tree" && [ "$(grep -c "^ERROR" "$TMPDIR/helper.log")" -eq 1 ] &&
        grep -q "^ERROR.*not supported by the APK backend" "$TMPDIR/helper.log" &&
        [ "$(grep -cx OK "$TMPDIR/helper.log")" -eq 1 ]; then
        ok "$verb refused"
    else
        bad "$verb response: $(cat "$TMPDIR/helper.log")"
    fi
done

step "install.sh round trip"
if ./install.sh >"$TMPDIR/inst.log" 2>&1 && [ -x /usr/bin/caerus ] && [ -x /usr/libexec/caerus-helper ] \
    && [ -f /usr/share/polkit-1/actions/org.voidlinux.caerus.policy ]; then ok "install.sh"; else bad "install.sh: $(tail -3 "$TMPDIR/inst.log")"; fi
./install.sh --uninstall >/dev/null 2>&1 && [ ! -e /usr/bin/caerus ] && ok "install.sh --uninstall" || bad "install.sh --uninstall"

step "get-caerus.sh distro detection"
sed -n "/^os_id=/,/^as_root=/p" get-caerus.sh | sed "s/^as_root=.*/echo DETECTED=\$DISTRO/" >"$TMPDIR/detect.sh"
detected=$(sh "$TMPDIR/detect.sh") && [ "$detected" = "DETECTED=$ID" ] || bad "bootstrap detection: $detected"

if [ "$GUI" = 1 ]; then
    step "GUI smoke test"
    export GSK_RENDERER=cairo NO_AT_BRIDGE=1
    shot="$out/$ID-$VERSION_ID.png"
    cleanup_gui() {
        for pid in "${gui_pid:-}" "${display_pid:-}"; do
            [ -n "$pid" ] || continue
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        done
    }
    trap cleanup_gui EXIT
    trap 'exit 1' HUP INT TERM
    if command -v Xvfb >/dev/null; then
        Xvfb -displayfd 3 -screen 0 1400x900x24 3>"$TMPDIR/display" >/dev/null 2>&1 &
        display_pid=$!
        attempts=0
        while [ ! -s "$TMPDIR/display" ] && [ "$attempts" -lt 10 ]; do sleep 1; attempts=$((attempts+1)); done
        DISPLAY=:$(cat "$TMPDIR/display")
        export DISPLAY GDK_BACKEND=x11
        snap() { xwd -root -silent | convert xwd:- "$shot"; }
    elif command -v weston >/dev/null; then
        export XDG_RUNTIME_DIR="$work/xdg" WAYLAND_DISPLAY=wl-caerus GDK_BACKEND=wayland
        mkdir -m 700 "$XDG_RUNTIME_DIR" || exit 1
        weston --backend=headless --renderer=pixman --width=1400 --height=900 \
            --socket=$WAYLAND_DISPLAY --debug >"$TMPDIR/weston.log" 2>&1 &
        display_pid=$!
        snap() { (cd "$work" && weston-screenshooter >/dev/null 2>&1 && convert wayland-screenshot-*.png "$shot"); }
    else
        snap() { false; }
    fi
    sleep 3
    if cargo test -q --locked -p caerus --no-default-features --features apk,flatpak,appimage -- --ignored --test-threads=1 >"$TMPDIR/t.log" 2>&1; then ok "GTK smoke test"; else bad "GTK smoke test"; failures "$TMPDIR/t.log"; fi
    grep -E "^test result|FAILED|panicked|confirmed by apk|needs .* by our graph" "$TMPDIR/t.log"
    dbus-run-session -- target/release/caerus >"$TMPDIR/gui.log" 2>&1 &
    gui_pid=$!
    sleep 25
    if kill -0 $gui_pid 2>/dev/null; then ok "GUI still running after 25s"; else bad "GUI exited early"; fi
    snap && ok "screenshot $shot" || bad screenshot
    cleanup_gui
    gui_pid='' display_pid=''
    echo "--- gui log (tail)"; tail -15 "$TMPDIR/gui.log"
fi
printf "\nSUMMARY %s %s: %d failure(s)\n" "$ID" "$VERSION_ID" "$fails"
[ "$fails" -eq 0 ]
