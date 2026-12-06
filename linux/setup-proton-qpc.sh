#!/usr/bin/env bash
# Builds an opt-in Proton copy with GE's QPC timer patch. The ordinary patched
# Proton, Steam's Proton and their prefixes are not changed.
#
#   ./setup-proton-qpc.sh            build the experimental copy
#   ./setup-proton-qpc.sh --check    report whether it is current
#
# The upstream patch is downloaded from an immutable GE-Proton revision and
# checked before use. Wine's source is the tag for the existing patched Proton.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
BASE="$HERE/proton-patched"
TARGET="$HERE/proton-patched-qpc"
WORK="${SETUP_WORK:-${XDG_CACHE_HOME:-$HOME/.cache}/valhalla/proton-qpc-build}"
GE_REV=7c13facdcacbd29e3fc34e0af848f03165c244af
PATCH_SHA=5f9d7d99a30256c032161c73456fbf21467de93ae009cb82020fa4f2d89bbd3d
PATCH_URL="https://raw.githubusercontent.com/GloriousEggroll/proton-ge-custom/$GE_REV/patches/proton/0001-ntdll-Read-QueryPerformanceCounter-from-the-TSC-in-us.patch"
say() { printf '%s\n' "== $*"; }
fail() { printf 'VALHALLA: %s\n' "$*" >&2; exit 1; }

CHECK=0
case "${1:-}" in
    "") ;;
    --check) CHECK=1 ;;
    *) fail "unknown option $1 (use --check)" ;;
esac
(( $# <= 1 )) || fail "only --check is accepted"

files=(version valhalla-patched files/bin/wineserver files/lib/wine/x86_64-unix/ntdll.so files/lib/wine/x86_64-windows/ntdll.dll)
for file in "${files[@]}"; do
    if [[ ! -f "$BASE/$file" ]]; then
        if (( CHECK )); then say "first build the normal patched Proton with ./linux/setup-proton.sh"; exit 0; fi
        fail "the normal patched Proton is incomplete: run ./linux/setup-proton.sh first"
    fi
done
VERSION="$(cat "$BASE/version")"
[[ "$VERSION" =~ experimental-([0-9.]+)-([0-9]{8}[a-z]?) ]] ||
    fail "the normal patched Proton is not Proton Experimental: $VERSION"
TAG="experimental-wine-${BASH_REMATCH[1]}-${BASH_REMATCH[2]}"

identity() {
    local dir="$1" file
    {
        cat "$dir/version" "$dir/valhalla-patched"
        for file in files/bin/wineserver files/lib/wine/x86_64-unix/ntdll.so files/lib/wine/x86_64-windows/ntdll.dll; do
            sha256sum < "$dir/$file" | cut -d' ' -f1
        done
    } | sha256sum | cut -d' ' -f1
}
BASE_ID="$(identity "$BASE")"
current() {
    local dll="$TARGET/files/lib/wine/x86_64-windows/ntdll.dll"
    [[ -f "$TARGET/valhalla-qpc" && -f "$dll" && -f "$TARGET/valhalla-patched" ]] || return 1
    local lines=()
    mapfile -t lines < "$TARGET/valhalla-qpc"
    [[ ${#lines[@]} == 4 && "${lines[0]}" == "$VERSION" && "${lines[1]}" == "$BASE_ID" &&
       "${lines[2]}" == "$PATCH_SHA" && "${lines[3]}" == "$(sha256sum < "$dll" | cut -d' ' -f1)" ]] || return 1
    cmp -s "$BASE/valhalla-patched" "$TARGET/valhalla-patched" &&
        cmp -s "$BASE/files/bin/wineserver" "$TARGET/files/bin/wineserver" &&
        cmp -s "$BASE/files/lib/wine/x86_64-unix/ntdll.so" "$TARGET/files/lib/wine/x86_64-unix/ntdll.so"
}
if current; then
    say "the experimental QPC Proton is current: $TARGET"
    exit 0
fi
if (( CHECK )); then
    say "to do: build the experimental QPC Proton from $TAG"
    exit 0
fi

missing=()
for tool in git curl make flex bison autoconf python3 sha256sum x86_64-w64-mingw32-gcc; do
    command -v "$tool" >/dev/null || missing+=("$tool")
done
command -v gcc >/dev/null || command -v clang >/dev/null || missing+=(gcc)
(( ${#missing[@]} == 0 )) ||
    fail "missing: ${missing[*]}. Install the Wine build tools and the x86-64 MinGW compiler (Arch/CachyOS: mingw-w64-gcc; Fedora: mingw64-gcc; Debian/Ubuntu: gcc-mingw-w64-x86-64)."

mkdir -p "$WORK"
WORK="$(cd "$WORK" && pwd -P)"
free_kb="$(df -Pk "$HERE" | awk 'NR==2{print $4}')"
(( free_kb > 3500000 )) || fail "about 4 GB of free disk are needed beside $HERE"
RUN="$(mktemp -d "$WORK/qpc-build.XXXXXX")"
STAGE=""
TRY=""
cleanup() {
    local status=$?
    trap - EXIT
    if [[ -n "$TRY" && -d "$TRY/pfx" && -n "$STAGE" && -x "$STAGE/files/bin/wineserver" ]] &&
       ! WINEPREFIX="$TRY/pfx" timeout 30 "$STAGE/files/bin/wineserver" -w >/dev/null 2>&1; then
        printf 'VALHALLA: the test Wine server is still running; kept %s and %s\n' "$RUN" "$STAGE" >&2
        return "$status"
    fi
    if [[ -n "$STAGE" && "$STAGE" == "$HERE"/proton-patched-qpc.new.* ]]; then rm -rf -- "$STAGE"; fi
    if [[ "$RUN" == "$WORK"/qpc-build.* ]]; then rm -rf -- "$RUN"; fi
    return "$status"
}
trap cleanup EXIT

say "GE's QPC patch (pinned revision $GE_REV)"
curl --fail --location --silent --show-error --retry 2 -o "$RUN/qpc.patch" "$PATCH_URL" 2>"$WORK/download.log" ||
    fail "the GE patch could not be downloaded: $WORK/download.log"
[[ "$(sha256sum < "$RUN/qpc.patch" | cut -d' ' -f1)" == "$PATCH_SHA" ]] ||
    fail "the GE patch's SHA-256 does not match; nothing was installed"

SRC="$RUN/wine"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/valhalla/proton-build/$TAG"
if [[ -z "${WINE_SOURCE:-}" && -d "$CACHE/.git" ]] &&
   git -C "$CACHE" rev-parse --verify "refs/tags/$TAG^{commit}" >/dev/null 2>&1; then
    say "Wine's source, $TAG (from the existing source cache)"
    git clone --quiet --no-hardlinks --branch "$TAG" "$CACHE" "$SRC" 2>"$WORK/clone.log" ||
        fail "the cached Wine source could not be copied: $WORK/clone.log"
else
    say "Wine's source, $TAG (about 400 MB)"
    git clone --quiet --depth 1 --branch "$TAG" "${WINE_SOURCE:-https://github.com/ValveSoftware/wine.git}" "$SRC" 2>"$WORK/clone.log" ||
        fail "Wine's source could not be fetched: $WORK/clone.log"
fi
git -C "$SRC" apply --check "$RUN/qpc.patch" 2>"$WORK/apply.log" ||
    fail "the GE patch does not fit $TAG: $WORK/apply.log"
git -C "$SRC" apply "$RUN/qpc.patch"

say "building Wine's 64-bit ntdll.dll (the log: $WORK/build.log)"
mkdir "$RUN/build"
(
    cd "$SRC" && { [[ -x ./autogen.sh ]] && ./autogen.sh || autoreconf -f; }
    cd "$RUN/build" && "$SRC/configure" --enable-win64 --without-x --without-freetype --without-gstreamer \
        --without-wayland --without-vulkan --without-opengl --without-alsa --without-pulse --without-cups --without-sane \
        --without-gphoto --without-v4l2 --without-pcap --without-usb --without-unwind --without-krb5 --without-gssapi \
        --without-netapi --without-sdl --without-capi --without-dbus --without-ffmpeg
    nice -n 10 make -j"${JOBS:-$(nproc)}" dlls/ntdll/x86_64-windows/ntdll.dll
) >"$WORK/build.log" 2>&1 || fail "the Wine build stopped: $(tail -3 "$WORK/build.log" | tr '\n' ' ') (all of it: $WORK/build.log)"
DLL="$RUN/build/dlls/ntdll/x86_64-windows/ntdll.dll"
python3 -I "$HERE/check_ntdll_syscalls.py" "$BASE/files/lib/wine/x86_64-windows/ntdll.dll" "$DLL" ||
    fail "the rebuilt ntdll does not match this Proton; nothing was installed"
[[ "$(identity "$BASE")" == "$BASE_ID" ]] || fail "the normal Proton changed while building; start again"
if ! x86_64-w64-mingw32-gcc -O2 -o "$RUN/qpc-test.exe" -x c - >"$WORK/qpc-build.log" 2>&1 <<'C'
#include <windows.h>
#include <stdio.h>
int main(void)
{
    LARGE_INTEGER before, after;
    if (!QueryPerformanceCounter(&before)) return 1;
    for (int i = 0; i < 100; ++i)
    {
        Sleep(5);
        if (!QueryPerformanceCounter(&after) || after.QuadPart < before.QuadPart) return 1;
        before = after;
    }
    puts("qpc-ok");
    return 0;
}
C
then
    fail "the QPC test could not be built: $WORK/qpc-build.log"
fi

STAGE="$(mktemp -d "$HERE/proton-patched-qpc.new.XXXXXX")"
say "copying the normal patched Proton"
cp -a --reflink=auto "$BASE/." "$STAGE/"
[[ "$(identity "$STAGE")" == "$BASE_ID" && "$(identity "$BASE")" == "$BASE_ID" ]] ||
    fail "the normal Proton changed while copying; start again"
install -m 755 "$DLL" "$STAGE/files/lib/wine/x86_64-windows/ntdll.dll"

TRY="$RUN/try"
mkdir "$TRY"
say "checking the copy in a separate Wine prefix"
if ! STEAM_COMPAT_DATA_PATH="$TRY" STEAM_COMPAT_CLIENT_INSTALL_PATH="${STEAM_COMPAT_CLIENT_INSTALL_PATH:-$HOME/.local/share/Steam}" \
     SteamAppId=0 SteamGameId=0 WINEDEBUG=-all WINE_DISABLE_QPC_TSC=1 WINE_ENABLE_QPC_TSC=0 \
     timeout 300 python3 "$STAGE/proton" run cmd /c exit >"$WORK/try.log" 2>&1; then
    fail "the experimental Proton could not initialize its test prefix: $WORK/try.log"
fi
cmp -s "$STAGE/files/lib/wine/x86_64-windows/ntdll.dll" "$TRY/pfx/drive_c/windows/system32/ntdll.dll" ||
    fail "the test prefix did not receive the rebuilt ntdll.dll: $WORK/try.log"
if ! WINEPREFIX="$TRY/pfx" WINEDEBUG=-all,+qpc WINE_DISABLE_QPC_TSC=1 WINE_ENABLE_QPC_TSC=0 \
     timeout 120 "$STAGE/files/bin/wine" "$RUN/qpc-test.exe" >"$WORK/qpc-test.log" 2>&1 ||
   ! grep -q 'disabled by WINE_DISABLE_QPC_TSC' "$WORK/qpc-test.log" ||
   ! grep -q 'qpc-ok' "$WORK/qpc-test.log"; then
    fail "the experimental ntdll did not start or expose its safe fallback: $WORK/qpc-test.log"
fi
if ! WINEPREFIX="$TRY/pfx" WINEDEBUG=-all,+qpc WINE_DISABLE_QPC_TSC=0 WINE_ENABLE_QPC_TSC=0 \
     timeout 120 "$STAGE/files/bin/wine" "$RUN/qpc-test.exe" >"$WORK/qpc-fast-test.log" 2>&1 ||
   ! grep -q ':trace:qpc:' "$WORK/qpc-fast-test.log" ||
   ! grep -q 'qpc-ok' "$WORK/qpc-fast-test.log"; then
    fail "the experimental QPC timer did not pass its startup check: $WORK/qpc-fast-test.log"
fi
WINEPREFIX="$TRY/pfx" timeout 30 "$STAGE/files/bin/wineserver" -w >/dev/null 2>&1 ||
    fail "the test Wine server did not stop; the temporary files are kept"
TRY=""
[[ "$(identity "$BASE")" == "$BASE_ID" ]] || fail "the normal Proton changed during the test; start again"
printf '%s\n%s\n%s\n%s\n' "$VERSION" "$BASE_ID" "$PATCH_SHA" \
    "$(sha256sum < "$STAGE/files/lib/wine/x86_64-windows/ntdll.dll" | cut -d' ' -f1)" >"$STAGE/valhalla-qpc"

OLD=""
if [[ -e "$TARGET" ]]; then
    OLD="$TARGET.before-$(date +%Y%m%d-%H%M%S)"
    [[ ! -e "$OLD" ]] || fail "cannot keep the previous copy: $OLD already exists"
    mv -- "$TARGET" "$OLD"
    say "the previous experimental copy is kept: $OLD"
fi
if ! mv -T -- "$STAGE" "$TARGET"; then
    if [[ -n "$OLD" ]]; then
        if mv -T -- "$OLD" "$TARGET"; then
            fail "the experimental copy could not be installed; the previous copy was restored"
        fi
        fail "the experimental copy could not be installed; the previous copy remains at $OLD"
    fi
    fail "the experimental copy could not be installed"
fi
STAGE=""
say "done: $TARGET (start the launcher with PROTON_QPC=1)"
