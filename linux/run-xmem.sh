#!/bin/bash
# Runs the title on this base: the driver of linux/driver (setup-driver.sh), which maps the title's
# memory straight into the card, and Proton as run-victory.sh finds it (proton-patched first).
#   GAME_DIR=/path/to/files ./run-xmem.sh     play               (log: xmem.log, the one before kept)
#   ./run-xmem.sh shaders | warm              make the shaders, then the pipelines, before the first start
#   RT=1                                      the title's ray tracing (off by default)
#   OUT=3840x2160                             the size of the picture (2560x1440)
#   CONSOLE=series-s                          run as that console (series-x)
#   SECS=120                                  stop after that long (tests)
#   MEM_MB=24000                              the most RAM the game may take (what is free but 4 GB)
# Any VICTORY_ setting already in the environment wins over the ones here.
# No rights are asked for, nothing of the system is changed. Saves, caches and Proton's folder lie in
# ~/.local/share/valhalla-xmem (VALHALLA_HOME names another), apart from the other build's.
cd "$(dirname "$0")" || exit 1
HERE="$PWD"
ulimit -c 0
export VALHALLA_HOME="${VALHALLA_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/valhalla-xmem}"
mkdir -p "$VALHALLA_HOME"
LOG="${LOG:-$VALHALLA_HOME/xmem.log}"
mode="${1:-play}"
mkdir -p "$(dirname "$LOG")"
mkdir -p "$(dirname "$LOG")"
[ "$mode" = play ] && [ -f "$LOG" ] && mv -f -- "$LOG" "${LOG%.log}-previous.log"
fail() { printf 'VALHALLA: %s\n' "$*" | tee -a "$LOG" >&2; exit 1; }
case "$mode" in play|shaders|warm) ;; *) fail "play, shaders or warm, not $mode" ;; esac

driver="${DRIVER_DIR:-$HERE/driver}"
icd="$driver/share/vulkan/icd.d/radeon_icd.x86_64.json"
[ -f "$icd" ] && [ -f "$driver/lib/libvulkan_radeon.so" ] || fail "the driver is not built yet: start $HERE/setup-driver.sh once"
grep -qa RADV_VUM_AUDIT "$driver/lib/libvulkan_radeon.so" || fail "that driver is not this project's: start $HERE/setup-driver.sh ($driver)"
# (Of another patch: the program counts on what this one's driver counts.)
if [ -f "$HERE/../patches/mesa.patch" ] && [ -f "$driver/valhalla-driver" ] && [ "${ANY_DRIVER:-0}" != 1 ]; then
    [ "$(cut -d' ' -f2 "$driver/valhalla-driver")" = "$(sha256sum < "$HERE/../patches/mesa.patch" | cut -c1-16)" ] ||
        fail "the driver is of another patch than this program: start $HERE/setup-driver.sh again"
fi
export VK_DRIVER_FILES="$icd"
# (Steam's and the user's own layers cannot be on this driver's side of the fence; lsfg has its own switch.)
export DISABLE_LSFGVK="${DISABLE_LSFGVK:-1}"
export MESA_SHADER_CACHE_DIR="${MESA_SHADER_CACHE_DIR:-$VALHALLA_HOME/mesa-cache}"
# Allow more room for Mesa's shader cache; the limit can be overridden.
export MESA_SHADER_CACHE_MAX_SIZE="${MESA_SHADER_CACHE_MAX_SIZE:-10G}"
export GLIBC_TUNABLES="${GLIBC_TUNABLES:-glibc.pthread.rseq=0}"
mkdir -p "$MESA_SHADER_CACHE_DIR"

gamedir="${GAME_DIR:-$HERE/game}"
[ -d "$gamedir" ] || fail "the game's folder is not there: $gamedir (GAME_DIR=)"
gamedir="$(cd "$gamedir" && pwd)"
if [ -n "${GAME_EXE:-}" ]; then
    game="$gamedir/$GAME_EXE"
    [ -f "$game" ] || fail "no $GAME_EXE in the game's folder (GAME_EXE names it)"
else
    game="$(find "$gamedir" -maxdepth 1 -type f -iname '*.exe' -size +4096k -printf '%s\t%p\n' 2>/dev/null | sort -rn | head -1 | cut -f2-)"
    [ -n "$game" ] || fail "no executable in the game's folder (or set GAME_EXE to its name): $gamedir"
fi
exe="${EXE:-}"
for built in release diag; do
    [ -n "$exe" ] || { [ -f "$HERE/../target/x86_64-pc-windows-msvc/$built/victory.exe" ] && exe="$HERE/../target/x86_64-pc-windows-msvc/$built/victory.exe"; }
done
[ -n "$exe" ] && [ -f "$exe" ] || fail "the program is not built yet (${exe:-no victory.exe in target})"
# (Without it the shaders step finds nothing, and the launcher could only say "not prepared".)
if [ "$mode" = shaders ] && [ -z "$(find "$gamedir" -maxdepth 1 -iname shaders.rpf -print -quit)" ]; then
    fail "no shaders.rpf in the game's folder: $gamedir (choose the folder that holds the game's .exe and its .rpf files)"
fi
export VICTORY_EXE="$exe" VICTORY_GAME_DIR="Z:${gamedir//\//\\}"

# Settings, unless already said.
put() { [ -n "${!1+x}" ] || export "$1=$2"; }
put VICTORY_OUTPUT "${OUT:-2560x1440}"
put VICTORY_FULLSCREEN 0
# SKIP_INTRO=1: Enter through the opening screens, and no logos or intro (movies in the first
# 90 s only: the TVs in the world still play theirs).
if [ "${SKIP_INTRO:-0}" = 1 ] && [ "$mode" = play ]; then
    keys=$(for t in $(seq 8 2 40); do printf '%s:Enter,' "$t"; done)
    put VICTORY_KEYS "${keys%,}"
    put VICTORY_SKIP_BINK intro
fi
# The card's own ray node test needs the vkd3d of patches/, which Proton's is not.
put VICTORY_BVH_HARDWARE 0
if [ "${RT:-0}" = 1 ]; then put VICTORY_BVH_BUILDER 1; put VICTORY_BVH_IN_PLACE 1
else put VICTORY_BVH_BUILDER 0; put VICTORY_BVH_IN_PLACE 0; fi

case "$mode" in
    shaders) args=(shaders "$gamedir/shaders.rpf") ;;
    warm) args=(warm --used) ;;
    play) args=(run "$game" --execute --console "${CONSOLE:-series-x}") ;;
esac
# Never more RAM than is free (4 GB left for the rest): the game is stopped, not the PC.
free_mb="$(awk '/^MemAvailable/{print int($2/1024)}' /proc/meminfo)"
cap="${MEM_MB:-$((free_mb - 4096))}"
(( cap >= 8000 )) || fail "not enough free memory: $free_mb MB (12 GB or more are needed)"
run=(bash "$HERE/run-victory.sh" "${args[@]}")
[ -n "${SECS:-}" ] && run=(timeout "$SECS" "${run[@]}")
if command -v systemd-run >/dev/null && systemctl --user is-active -q default.target 2>/dev/null; then
    run=(systemd-run --user --scope --collect -q -p "MemoryMax=${cap}M" -p MemorySwapMax=2G -- "${run[@]}")
fi
[ "${NO_HW_LOG:-0}" = 1 ] || [ "$mode" != play ] || python3 -I "$HERE/hw-log.py" "${LOG%.log}-hw.tsv" 180 >/dev/null 2>&1 &
if [ "$mode" = play ]; then
    "${run[@]}" 2>&1 | sed -u 's/\x1b\[[0-9;]*m//g' >> "$LOG"
    rc=${PIPESTATUS[0]}
else
    # (Shown as well: the launcher has it in its Tools page.)
    "${run[@]}" 2>&1 | sed -u 's/\x1b\[[0-9;]*m//g' | tee -a "$LOG"
    rc=${PIPESTATUS[0]}
fi
grep -a '^VALHALLA: ' "$LOG" >&2
echo "exit $rc" >> "$LOG"
exit "$rc"
