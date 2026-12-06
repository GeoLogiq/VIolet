#!/usr/bin/env python3
"""Valhalla launcher, by Slaktarn.

Settings before the game starts (graphics, AMD FSR upscaling and frame
generation, Series X or S profile, performance), a system check, shader
preparation, and Play / Stop. It starts the game through run-xmem.sh with
the settings as its environment, so every run is the same as the tested ones.

    python3 launcher/valhalla.py            the window
    python3 launcher/valhalla.py --dry-run  print what Play would run
    python3 launcher/valhalla.py --selftest check the settings and presets
"""
from __future__ import annotations

import hashlib
import json
import math
import os
import re
import shutil
import struct
import signal
import subprocess
import sys
import time
from dataclasses import asdict, dataclass, field, fields
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE.parent  # the folder with run-xmem.sh, game/, the driver and the Proton copy
# Caches, saves and settings: beside the scripts, or outside VIctory's source
# tree when they lie in one (the runtime refuses game-derived output inside
# it): ~/.local/share/valhalla-xmem, or VALHALLA_HOME.
STORE = (Path(os.environ.get("VALHALLA_HOME") or Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local" / "share") / "valhalla-xmem")
         if os.environ.get("VALHALLA_HOME") or (BASE.parent / ".victory-root").exists() else BASE)
SETTINGS_FILE = STORE / "victory-data" / "launcher.json"
KEYS_FILE = STORE / "keys.txt"  # the user's own keys, if there are any
LOG_DIR = STORE / "logs"
LOG_FILE = LOG_DIR / "valhalla.log"  # the game's (the run before: valhalla-previous.log)
LAUNCHER_LOG = LOG_DIR / "launcher.log"  # this program's, with what the start scripts say
# The program: this tree's build.
EXE = next((p for p in (BASE.parent / "target" / "x86_64-pc-windows-msvc" / d / "victory.exe" for d in ("release", "diag")) if p.exists()),
           BASE.parent / "target" / "x86_64-pc-windows-msvc" / "release" / "victory.exe")
if os.environ.get("EXE"):
    EXE = Path(os.environ["EXE"])
DRIVER = Path(os.environ.get("DRIVER_DIR") or BASE / "driver")
MESA_PATCH = BASE.parent / "patches" / "mesa.patch"
FIDELITYFX = BASE / "keep" / "fidelityfx"
SHADER_CACHE = STORE / "victory-data" / "cache" / "shaders"


def game_exe(folder: Path) -> Path | None:
    """The game's executable in `folder`, as run-xmem.sh picks it: GAME_EXE names it, else the
    biggest one there."""
    if named := os.environ.get("GAME_EXE"):
        return folder / named if (folder / named).is_file() else None
    try:
        found = [p for p in folder.iterdir() if p.suffix.lower() == ".exe" and p.stat().st_size > 4096 << 10]
    except OSError:
        return None
    return max(found, key=lambda p: p.stat().st_size, default=None)


def private(text: str) -> str:
    """`text` without the user's folder, which holds their name."""
    home = str(Path.home())
    for form in (home, home.replace("/", "\\")):
        text = text.replace(form, "~")
    return text


def log(text: str) -> None:
    """A line of the launcher's log (never an error of its own)."""
    try:
        LOG_DIR.mkdir(parents=True, exist_ok=True)
        with open(LAUNCHER_LOG, "a", encoding="utf-8") as f:
            for line in private(text).rstrip().splitlines() or [""]:
                f.write(f"{time.strftime('%Y-%m-%d %H:%M:%S')}  {line}\n")
    except OSError:
        pass


def begin_log() -> None:
    """At the launcher's start: the log before is kept once, what is here is said, and an
    error of ours is written down before it ends the program."""
    try:
        if LAUNCHER_LOG.exists() and LAUNCHER_LOG.stat().st_size > 1 << 20:
            LAUNCHER_LOG.replace(LAUNCHER_LOG.with_name("launcher-previous.log"))
    except OSError:
        pass
    log("launcher started")
    for what, found, ok in system_info():
        log(f"  {'ok     ' if ok else 'MISSING'} {what}: {found}")

    def failed(kind, value, trace) -> None:
        import traceback
        log("the launcher failed:\n" + "".join(traceback.format_exception(kind, value, trace)))
        sys.__excepthook__(kind, value, trace)
    sys.excepthook = failed


def read_tail(path: Path, size: int = 200_000) -> str:
    try:
        with open(path, "rb") as f:
            f.seek(0, os.SEEK_END)
            f.seek(max(0, f.tell() - size))
            return f.read().decode(errors="replace")
    except OSError:
        return ""


def why_it_ended(tail: str) -> str:
    """What to tell the user of a game that ended by itself, from its log's end."""
    said = re.findall(r"^VALHALLA: (.*)$", tail, re.M)
    if said:
        return said[-1]
    if m := re.findall(r"VIctory: (unhandled exception .*|host GPU failure.*|fatal.*)", tail):
        return "The game crashed: " + m[-1][:300]
    if m := re.findall(r"ends the program \(code 3\).*", tail):
        return "The Vulkan driver or Proton's Direct3D (vkd3d-proton) crashed, not the game: use Proton Experimental, update Mesa, and press Prepare in Tools."
    code = re.findall(r"^exit (\d+)$", tail, re.M)[-1:]
    said = {"3": "The Vulkan driver or Proton's Direct3D ended the game (code 3). Use Proton Experimental and update Mesa.",
            "53": "Wine could not load the program (code 53).",
            "137": "The system killed the game (code 137): no memory left, or a realtime limit (see README, Something is wrong).",
            "5": "The game crashed (code 5)."}.get(code[0] if code else "")
    lines = [line for line in tail.splitlines() if line.strip() and not re.match(r"(info|fixme|warn):", line)]
    if said:
        return said + " The last lines of its log:\n\n" + "\n".join(line[:200] for line in lines[-6:])
    return "The game ended by itself. The last lines of its log:\n\n" + "\n".join(line[:200] for line in lines[-6:])


def report(s: "Settings") -> str:
    """All a bug report needs, for the clipboard: the PC, the settings, and the logs' ends."""
    out = ["### PC"] + [f"{'ok     ' if ok else 'MISSING'} {what}: {found}" for what, found, ok in system_info()]
    out += ["", "### Settings"] + [f"{k}={v}" for k, v in sorted(asdict(s).items()) if k not in ("game_dir", "music_file")]
    out += ["", "### Launcher log (end)", read_tail(LAUNCHER_LOG, 6_000)]
    game = read_tail(LOG_FILE, 12_000)
    head = ""
    try:
        with open(LOG_FILE, "rb") as f:
            head = f.read(6_000).decode(errors="replace")
    except OSError:
        pass
    out += ["", "### Game log (start)", head, "", "### Game log (end)", game]
    return private("\n".join(out))


def fsr_there() -> bool:
    """AMD's upscaler is in keep/fidelityfx."""
    return (FIDELITYFX / "amd_fidelityfx_upscaler_dx12.dll").exists()


def folder_fault(path: Path) -> str:
    """Why a folder of this name is not found by a Windows program (Wine too): empty when it is fine.
    Windows drops a dot or a space at the end of a name (a folder beside it without the dot is
    opened instead), and has no names with these characters; the files then look missing, and the
    shaders of none of them were prepared (issue 34 of the public repository)."""
    for part in Path(path).parts:
        if part in ("/", ".", ".."):
            continue
        if part[-1] in ". ":
            end = "dot" if part[-1] == "." else "space"
            return f'the folder name "{part}" ends with a {end}, which Windows programs cannot open: rename it without'
        bad = [c for c in '?*\\<>|"' if c in part]
        if bad:
            return f'the folder name "{part}" has a {bad[0]} in it, which Windows programs cannot open: rename it without'
    return ""


def dll_fault(data: bytes) -> str:
    """What is wrong with a DLL ("": a whole 64-bit x86 one; run-victory.sh checks the same)."""
    try:
        pe = struct.unpack_from("<I", data, 0x3C)[0]
        if data[:2] != b"MZ" or data[pe:pe + 4] != b"PE\0\0":
            return "damaged or no DLL"
        machine, n = struct.unpack_from("<HH", data, pe + 4)
        table = pe + 24 + struct.unpack_from("<H", data, pe + 20)[0]
        end = max(sum(struct.unpack_from("<II", data, table + 40 * i + 16)) for i in range(n))
    except (ValueError, struct.error):
        return "damaged or no DLL"
    if machine != 0x8664:
        return "for another processor (the x64 folder's is needed)"
    return "not whole (a download or unpacking that stopped?)" if len(data) < end else ""


def shader_compiler() -> tuple[str, bool]:
    """Microsoft's shader compiler, without which the world is black: what is there, and whether it will do."""
    for folder in (BASE / "keep" / "ms-d3d", EXE.parent):
        try:
            data = (folder / "d3dcompiler_47.dll").read_bytes()
        except OSError:
            continue
        if fault := dll_fault(data):
            return f"d3dcompiler_47.dll is {fault}", False
        if "6.3.9600".encode("utf-16-le") in data:
            return "too old (6.3.9600): the world would be black; use a Windows 10 or 11 SDK's", False
        return "found", True
    return "missing: the world would be black (Tools, Get the DLLs; or put d3dcompiler_47.dll in keep/ms-d3d)", False


def driver_state() -> tuple[str, bool]:
    """The Vulkan driver of this project (setup-driver.sh): what is there, and whether it is this tree's."""
    try:
        stamp = (DRIVER / "valhalla-driver").read_text().split()
        there = (DRIVER / "lib" / "libvulkan_radeon.so").exists()
    except OSError:
        there = False
    if not there:
        return "not built yet (Tools, Set up the driver)", False
    try:
        patch = hashlib.sha256(MESA_PATCH.read_bytes()).hexdigest()[:16]
    except OSError:
        return "found", True
    if len(stamp) < 2 or stamp[1] != patch:
        return "of another version (Tools, Set up the driver)", False
    return "found", True


def resizable_bar(cards: str = "/sys/class/drm") -> tuple[str, bool]:
    """Whether the processor reaches all of the AMD card's memory: without it the game does not start."""
    card = (0, 0)
    for f in Path(cards).glob("card[0-9]*/device/mem_info_vram_total"):
        try:
            if int((f.parent / "vendor").read_text(), 16) != 0x1002:
                continue
            card = max(card, (int(f.read_text()), int((f.parent / "mem_info_vis_vram_total").read_text())))
        except (OSError, ValueError):
            pass
    total, seen = card
    if not total:
        return "no AMD Radeon was found: this build is for AMD cards only", False
    if seen < total:
        return f"off ({seen >> 20} of {total >> 20} MB): turn on Above 4G Decoding and Re-Size BAR in the BIOS", False
    return "on", True


def shaders_prepared() -> bool:
    """Whether this PC has translated the game's shaders (Tools > Prepare)."""
    try:
        return any(SHADER_CACHE.iterdir())
    except OSError:
        return False


ROOT = BASE.parent  # the clone: install.sh, crates/
# The shader translator's version the shaders were last prepared with.
PREPARED_STAMP = SHADER_CACHE.parent / "prepared-for-translator.txt"


def translator_version() -> int | None:
    """The shader translator's version of this tree: a new one translates the shaders anew, and
    shaders prepared by an older one are made again while playing (stutter) until Prepare runs."""
    try:
        text = (ROOT / "crates" / "victory-shader" / "src" / "lib.rs").read_text()
    except OSError:
        return None
    m = re.search(r"pub const TRANSLATOR_VERSION: u32 = (\d+);", text)
    return int(m.group(1)) if m else None


def mark_prepared() -> None:
    """The shaders are prepared with this tree's translator."""
    if (version := translator_version()) is not None:
        try:
            PREPARED_STAMP.parent.mkdir(parents=True, exist_ok=True)
            PREPARED_STAMP.write_text(f"{version}\n")
        except OSError:
            pass


def shaders_stale() -> bool:
    """Prepared, but by another translator than this tree's (after an update): to prepare again."""
    if not shaders_prepared() or (now := translator_version()) is None:
        return False
    try:
        was = int(PREPARED_STAMP.read_text().strip())
    except (OSError, ValueError):
        # Prepared before this was kept: taken as this tree's.
        mark_prepared()
        return False
    return was != now


def card_name() -> str:
    """The AMD card's name as lspci gives it, or ""."""
    if not shutil.which("lspci"):
        return ""
    try:
        out = subprocess.run(["lspci"], capture_output=True, text=True, timeout=5).stdout
    except (OSError, subprocess.SubprocessError):
        return ""
    for line in out.splitlines():
        if re.search(r"VGA|3D controller|Display controller", line) and re.search(r"AMD|ATI|Radeon", line):
            return line.split(": ", 1)[-1]
    return ""


def recommended_preset(memory_gb: float, name: str) -> tuple[str, str]:
    """The preset for a card of `memory_gb` GB named `name`, and why."""
    if memory_gb <= 0:
        return "S70", "the tested settings"
    if memory_gb < 9:
        return "Low", f"a card of {memory_gb:.0f} GB"
    if memory_gb < 12:
        return "Medium", f"a card of {memory_gb:.0f} GB"
    if memory_gb < 15:
        return "High", f"a card of {memory_gb:.0f} GB"
    if re.search(r"RX 9\d{3}|Navi 4\d", name):
        return "S70", f"an RX 9000 card of {memory_gb:.0f} GB, as tested"
    return "High", f"a card of {memory_gb:.0f} GB"


def find_game_dirs(roots: list[Path] | None = None, depth: int = 3, budget_s: float = 3.0) -> list[Path]:
    """Folders that look like a copy of the game (its shaders.rpf beside a large .exe), in the usual
    places (home, Games, Downloads, Steam's libraries, other drives), no more than `depth` deep."""
    if roots is None:
        home = Path.home()
        roots = [home / "Games", home / "games", home / "Downloads", home]
        for steam in (home / ".steam" / "steam", home / ".local" / "share" / "Steam"):
            roots.append(steam / "steamapps" / "common")
        user = os.environ.get("USER", "")
        for drives in (Path("/mnt"), Path("/media") / user, Path("/run/media") / user, Path("/media")):
            try:
                roots += sorted(p for p in drives.iterdir() if p.is_dir())
            except OSError:
                pass
    skip = {"node_modules", "proc", "sys", "dev", "snap", "target", "deps"}
    deadline = time.monotonic() + budget_s
    found: list[Path] = []
    seen: set[Path] = set()
    for root in roots:
        level = [root]
        for _ in range(depth + 1):
            nxt = []
            for d in level:
                if time.monotonic() > deadline or len(found) >= 5:
                    return found
                try:
                    real = d.resolve()
                except OSError:
                    continue
                if real in seen:
                    continue
                seen.add(real)
                if (d / "shaders.rpf").is_file() and game_exe(d) is not None:
                    found.append(d)
                    continue
                try:
                    nxt += [c for c in d.iterdir() if c.is_dir() and not c.name.startswith(".") and c.name not in skip]
                except OSError:
                    pass
            level = nxt
    return found


def caches() -> list[Path]:
    """What "Clear caches" deletes: translated shaders and pipelines, vkd3d's and the driver's caches.
    Never the saves (victory-data/data) or the settings."""
    return [SHADER_CACHE.parent, STORE / "victory-data" / "vkd3d-cache", STORE / "mesa-cache"]


def folder_bytes(path: Path) -> int:
    total = 0
    for root, _, files in os.walk(path):
        for f in files:
            try:
                total += (Path(root) / f).stat().st_size
            except OSError:
                pass
    return total


def last_session(log_path: Path) -> str | None:
    """The last game session in its log, in short: how long, and the median real frame rate."""
    first = last = None
    rates: list[float] = []
    stamp = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)")
    fps = re.compile(r"stats: frame fps=([\d.]+)")
    try:
        with open(log_path, errors="replace") as f:
            for line in f:
                if m := stamp.match(line):
                    last = m.group(1)
                    first = first or last
                if m := fps.search(line):
                    rates.append(float(m.group(1)))
    except OSError:
        return None
    if not rates or not first:
        return None
    from datetime import datetime
    secs = int((datetime.fromisoformat(last) - datetime.fromisoformat(first)).total_seconds())
    rates.sort()
    played = f"{secs // 3600}:{secs % 3600 // 60:02d}:{secs % 60:02d}" if secs >= 3600 else f"{secs // 60}:{secs % 60:02d}"
    return f"Last time: {played} played, median {rates[len(rates) // 2]:.0f} fps real"
# Launcher music: a file of the user's own, played while the launcher is open and the game is not. None
# comes with Valhalla and nothing is downloaded.
MUSIC_TYPES = (".mp3", ".ogg", ".opus", ".flac", ".wav", ".m4a", ".aac")


def music_source(s: "Settings") -> Path | None:
    """The file to play: on, chosen, there and a kind Qt plays; else None."""
    if not s.music or not s.music_file:
        return None
    p = Path(s.music_file).expanduser()
    return p if p.suffix.lower() in MUSIC_TYPES and p.is_file() else None


def music_start_ms(start_s: int, duration_ms: int) -> int:
    """Where to start, in ms: the chosen second, or the beginning when the file is shorter."""
    ms = max(0, int(start_s)) * 1000
    return 0 if duration_ms > 0 and ms >= duration_ms else ms


def music_gain(volume: int) -> float:
    """The volume slider (0 to 100) as the player's gain: squared, so each step sounds about as big."""
    v = min(100, max(0, int(volume))) / 100
    return v * v


def music_wanted(s: "Settings", game_running: bool) -> bool:
    """Whether the music plays now: there is a file, it is not muted, and the game is not running."""
    return music_source(s) is not None and not s.music_muted and not game_running


def clock(secs: int) -> str:
    return f"{secs // 60}:{secs % 60:02d}"


# The title's own key art and logo, read from its folder when the window opens.
def key_art(game_dir: Path) -> list[Path]:
    return [game_dir / "xbs_splash.png", game_dir / "xbs_logo_480.png"]

RESOLUTIONS = ["1280x720", "1664x936", "1920x1080", "2560x1440", "3840x2160"]
# Name, render scale (of the output) for AMD FSR.
FSR_QUALITY = [
    ("Native AA", 1.0),
    ("Quality", 0.6667),
    ("Balanced", 0.5882),
    ("Performance", 0.5),
    # (No Ultra Performance: the program takes 0.5 to 1.0, and 0.3333 was refused, so the game
    # rendered at its own full size: issue #48 of the public repository.)
]
# Name, frame interval the title is paced at (ms): whole vblanks of 60 Hz, as
# on the console. (16 ms ticks put 30 fps video on a 2-2-2-3 tick cadence:
# Bink's logo video juddered, 2026-11-26.)
FRAME_CAPS = [("30 fps", "33.333"), ("60 fps", "16.667"), ("No limit", "0")]


# Name, VICTORY_KEY_GUIDE: the box on the screen that names the keys.
# (The layout's name: the keys mean other things on foot and in a vehicle.)
KEY_GUIDE = [("Layout name at changes", "layout"), ("Only with F1", "0"), ("Always on", "always")]

# The keys in short (docs/keyboard-mouse.md has all of them).
KEY_LIST = [
    ("Mouse", "Click into the game's window to hold the mouse. Esc, Alt+Tab or F2 frees it."),
    ("On foot", "W A S D move · Shift run · Space jump · Ctrl crouch · Q cover · R reload · "
                "Tab weapon wheel (hold) · E pick up · F interact, enter · G throw · left mouse fire · "
                "right mouse aim"),
    ("Vehicle", "W accelerate · S brake, reverse · A D steer · Space handbrake · Shift boost · Ctrl or H horn · "
                "F leave"),
    ("Both", "C look behind · P phone, out and away · M map (wheel zooms, click marks) · Esc pause · Page Up and Down mouse sensitivity · Z radar · 1 2 3 4 or arrows D-pad · Enter accept · "
             "Backspace back"),
    ("Layout", "F changes between on foot and vehicle. Caps Lock changes it by hand when it guessed wrong."),
    ("F1", "The settings menu in the game: mouse sliders and every key. F1 or Esc closes it."),
]


@dataclass
class Settings:
    preset: str = "S70"
    base_preset: str = "S70"  # the preset a Custom set-up came from ("Back to" it)
    resolution: str = "2560x1440"
    fullscreen: bool = False
    upscaler: str = "game"  # "game": the title's own; "fsr": AMD FSR on the host
    fsr_quality: str = "Quality"
    fsr4: bool = True  # FSR 4 (machine learning, RDNA 4) in place of FSR 3.1
    frame_generation: bool = False
    frame_cap: str = "60 fps"
    reflections_hold: bool = True
    ui_4k: bool = True  # the HUD and menus at their 4K size when the output is smaller
    ambient: float = 0.8
    ray_tracing: bool = False  # experimental, about a third slower
    stats_overlay: bool = True
    stats_overlay_style: str = "full"
    hw_log: bool = True
    keyboard_mouse: bool = True  # keyboard and mouse as the game's pad
    mouse_sens: float = 1.0
    mouse_sens_y: float = 1.0  # up and down, on top of mouse_sens
    mouse_aim: float = 1.0  # while aiming, on top
    mouse_invert_y: bool = False
    key_guide: str = KEY_GUIDE[0][0]  # the keys on the screen (KEY_GUIDE)
    game_dir: str = ""  # the game's folder (its own files); empty: game/ beside Valhalla
    music: bool = False  # launcher music (music_source)
    music_file: str = ""  # the user's own file
    music_start: int = 20  # seconds into it
    music_volume: int = 40  # 0 to 100 (music_gain)
    music_muted: bool = False  # the top bar's Mute

    def game_path(self) -> Path:
        return Path(self.game_dir).expanduser() if self.game_dir else BASE / "game"

    @staticmethod
    def load() -> "Settings":
        try:
            data = json.loads(SETTINGS_FILE.read_text())
        except (OSError, ValueError):
            return apply_preset(Settings(), recommended_preset(card_memory_gb(), card_name())[0])
        known = {f.name for f in fields(Settings)}
        s = Settings(**{k: v for k, v in data.items() if k in known})
        # Choices that are no more (a frame cap that was taken out) are the usual ones again, and a
        # preset is what it is now, not what it was when it was chosen.
        for name, choices in (("frame_cap", FRAME_CAPS), ("fsr_quality", FSR_QUALITY)):
            if getattr(s, name) not in dict(choices):
                setattr(s, name, getattr(Settings(), name))
        if s.resolution not in RESOLUTIONS:
            s.resolution = Settings().resolution
        return apply_preset(s, s.preset)

    def save(self) -> None:
        SETTINGS_FILE.parent.mkdir(parents=True, exist_ok=True)
        SETTINGS_FILE.write_text(json.dumps(asdict(self), indent=2))


PRESETS: dict[str, dict] = {
    # Low, Medium, High and Ultra: the first release's four (2026-11-27), back on this base with AMD FSR
    # (the title's own upscaler where AMD's DLLs are not there), without frame generation (on this base
    # it lowers the real rate) and ray tracing, full screen. None takes back what was taken out because
    # it broke the game on some PCs (the Series S profile, low memory mode, the pipeline wait). Low:
    # 1080p, FSR Performance, 30 fps, for weaker cards. Ultra is 4K output rendered at 1440p.
    "Low": dict(resolution="1920x1080", upscaler="fsr", fsr_quality="Performance", fsr4=True,
                frame_generation=False, frame_cap="30 fps",
                ray_tracing=False, reflections_hold=True, ambient=0.8,
                stats_overlay=True, fullscreen=True),
    "Medium": dict(resolution="1920x1080", upscaler="fsr", fsr_quality="Quality", fsr4=True,
                   frame_generation=False, frame_cap="60 fps",
                   ray_tracing=False, reflections_hold=True, ambient=0.8,
                   stats_overlay=True, fullscreen=True),
    "High": dict(resolution="2560x1440", upscaler="fsr", fsr_quality="Quality", fsr4=True,
                 frame_generation=False, frame_cap="60 fps",
                 ray_tracing=False, reflections_hold=True, ambient=0.8,
                 stats_overlay=True, fullscreen=True),
    "Ultra": dict(resolution="3840x2160", upscaler="fsr", fsr_quality="Quality", fsr4=True,
                  frame_generation=False, frame_cap="60 fps",
                  ray_tracing=False, reflections_hold=True, ambient=0.8,
                  stats_overlay=True, fullscreen=True),
    # S70 and S700: the tested runs' settings (Slaktarn's RX 9070 XT, 9800X3D). S70: 1440p. S700: 4K
    # output rendered at 1440p; it uses up to 15.7 GB of the card's memory. Both with the title's own
    # upscaler and without frame generation, as Slaktarn chose on this base (2026-12-01): FSR 4 renders
    # as many pixels (44.8 fps against 46.8 standing, equal while driving), and frame generation left
    # the card waiting (20 to 23 real fps while driving, 37 without). Both are there by hand.
    # Ray tracing off: it costs about a third (it stays a switch of its own).
    "S70": dict(resolution="2560x1440", upscaler="game", fsr_quality="Quality", fsr4=True,
                frame_generation=False, frame_cap="60 fps",
                ray_tracing=False, reflections_hold=True, ambient=0.8,
                stats_overlay=True, fullscreen=True),
    "S700": dict(resolution="3840x2160", upscaler="game", fsr_quality="Quality", fsr4=True,
                 frame_generation=False, frame_cap="60 fps",
                 ray_tracing=False, reflections_hold=True, ambient=0.8,
                 stats_overlay=True, fullscreen=True),
}


def card_memory_gb(cards: str = "/sys/class/drm") -> float:
    """The memory of the biggest AMD card here; 0: not known."""
    most = 0
    for f in Path(cards).glob("card[0-9]*/device/mem_info_vram_total"):
        try:
            most = max(most, int(f.read_text()))
        except (OSError, ValueError):
            pass
    return most / 1024**3


def preset_values(name: str) -> dict:
    """A preset as it is on this PC: on cards of 8 GB and less the picture is 1080p (1440p's and
    4K's render targets leave the world's textures no room there), and 4K is for cards of 16 GB:
    others, and one whose memory is not known, get 1440p."""
    values = dict(PRESETS.get(name, {}))
    memory = card_memory_gb()
    if values and 0 < memory < 9:
        values["resolution"] = "1920x1080"
    elif values.get("resolution") == "3840x2160" and memory < 15:
        values["resolution"] = "2560x1440"
    return values


def apply_preset(s: Settings, name: str) -> Settings:
    values = preset_values(name)
    if not values:
        s.preset = "Custom"
        return s
    for k, v in values.items():
        setattr(s, k, v)
    s.preset = name
    s.base_preset = name
    return s


def mouse_range(v: float) -> float:
    """A mouse sensitivity within the sliders' range."""
    return min(5.0, max(0.2, v))


def windows_path(p: Path) -> str:
    """The Wine drive Z: path of a Linux path."""
    return "Z:" + str(p).replace("/", "\\")


def can_fsr4(cards: str = "/sys/class/drm") -> bool:
    """Whether a card here runs FSR 4: an AMD one of the RX 9000 series (as the runtime
    knows them, 0x7550 to 0x75ff). With no card to be read, the setting stands."""
    found = False
    for card in sorted(Path(cards).glob("card[0-9]*")):
        if "-" in card.name:
            continue  # a connector
        try:
            vendor, device = (int((card / "device" / n).read_text(), 16) for n in ("vendor", "device"))
        except (OSError, ValueError):
            continue
        found = True
        if vendor == 0x1002 and 0x7550 <= device <= 0x75FF:
            return True
    return not found


def launch_env(s: Settings) -> dict[str, str]:
    """The settings as run-xmem.sh's environment."""
    env: dict[str, str] = {
        "LOG": str(LOG_FILE),
        "EXE": str(EXE),
        "VICTORY_OUTPUT": s.resolution,
        "VICTORY_FULLSCREEN": "1" if s.fullscreen else "0",
        # (A screen of another shape than the picture, an ultrawide one: the
        # picture centred at its own proportions, black at the sides.)
        "VICTORY_PILLARBOX": "1" if s.fullscreen else "0",
        "VICTORY_FRAME_INTERVAL_MS": dict(FRAME_CAPS).get(s.frame_cap, "16.667"),
        "VICTORY_AMBIENT": f"{s.ambient:g}",
        "VICTORY_AMBIENT_REFLECT": "1" if s.reflections_hold else "0",
        "VICTORY_PANEL": ("compact" if s.stats_overlay_style == "compact" else "1") if s.stats_overlay else "0",
        # No skipping of the intro: it cut the game's video (green TVs) and pressed Enter by itself.
        "SKIP_INTRO": "0",
        "GAME_DIR": str(s.game_path()),
        "VALHALLA_HOME": str(STORE),
        "VICTORY_ONE_PAD": "1",
        # The light and texture fixes Slaktarn chose as the default (2026-12-02, run 1202-150412):
        # the indirect light's stand-in remembers the light by direction (by the title's camera),
        # and four fixes for black and grey flashes (from foxhound, jaxe and Leila).
        "VICTORY_AMBIENT_MEMORY": "1",
        "VICTORY_PARTLY_CLAMP": "1",
        "VICTORY_KEEP_SHOWN": "2",
        "VICTORY_GRAY_WAITING": "1",
        "VICTORY_NEUTRAL_ALPHA": "127",
    }
    # The interface on a plane of its own, laid out for 4K: below it the HUD and menus came out 1.5 to 2
    # times too large (issue 41 of SlaktarnVI). With frame generation also at 4K: what lies on the plane
    # is not interpolated with the world, so the HUD stands still.
    generated = s.frame_generation and s.upscaler == "fsr" and fsr_there()
    if s.ui_4k and (s.resolution != "3840x2160" or generated):
        env["VICTORY_UI_PLANE"] = "3840x2160"
    if s.keyboard_mouse:
        env["VICTORY_KBM"] = "1"
        env["VICTORY_KBM_FILE"] = windows_path(KEYS_FILE)
        env["VICTORY_MOUSE_SENS"] = f"{mouse_range(s.mouse_sens):g}"
        env["VICTORY_MOUSE_SENS_Y"] = f"{mouse_range(s.mouse_sens_y):g}"
        env["VICTORY_MOUSE_AIM"] = f"{mouse_range(s.mouse_aim):g}"
        env["VICTORY_MOUSE_INVERT_Y"] = "1" if s.mouse_invert_y else "0"
        env["VICTORY_KEY_GUIDE"] = dict(KEY_GUIDE).get(s.key_guide, KEY_GUIDE[0][1])
    else:
        # (Neither ours nor the base's own ways: the controller alone.)
        env["VICTORY_KBM"] = "0"
        env["VICTORY_NATIVE_INPUT"] = "0"
        env["VICTORY_KEYBOARD_EVENTS"] = "0"
    # (Without AMD's DLL the title's own upscaler: there is none to draw with.)
    if s.upscaler == "fsr" and fsr_there():
        env["VICTORY_FIDELITYFX_DIR"] = windows_path(FIDELITYFX)
        env["VICTORY_UPSCALER"] = "7"
        env["VICTORY_FFX_SCALE"] = f"{dict(FSR_QUALITY).get(s.fsr_quality, 0.6667):g}"
        # The upscaler version the runtime asks the DLL for: without it the DLL
        # makes its newest, FSR 4, which cards before the RX 9000 cannot run
        # (a black world under the interface: issue 7 of the public repository).
        fsr4 = s.fsr4 and can_fsr4()
        env["VICTORY_FSR_VERSION"] = "4" if fsr4 else "3"
        if fsr4:
            env["FSR4_UPGRADE"] = "1"
            env["PROTON_FSR4_UPGRADE"] = "1"
        if s.frame_generation:
            env["VICTORY_FIDELITYFX_FRAMEGEN"] = "1"
            # Without the proxy swap chain: on RADV its own queue made vkd3d-proton stagger ours,
            # about 6 ms idle a real frame (upstream f35459c); measured here 2026-12-05: FSR 4
            # Quality with frame generation at 40.7 real fps against 44.0 with neither.
            env["VICTORY_FIDELITYFX_FRAMEGEN_DIRECT"] = "1"
    if s.ray_tracing:
        env["RT"] = "1"
    return env


def game_pids() -> list[int]:
    """The game's process: comm `main`, args with `victory.exe run`."""
    out = []
    for proc in Path("/proc").iterdir():
        if not proc.name.isdigit():
            continue
        try:
            comm = (proc / "comm").read_text().strip()
            args = (proc / "cmdline").read_bytes().replace(b"\0", b" ")
        except OSError:
            continue
        if comm == "main" and b"victory.exe" in args and b" run" in args:
            out.append(int(proc.name))
    return out


def last_fps() -> str | None:
    """The newest frame-rate line of the game's log, in short."""
    return last_fps_of(read_tail(LOG_FILE))


def last_fps_of(tail: str) -> str | None:
    lines = re.findall(r"stats: frame fps=([\d.]+) frame_ms=([\d.]+).*? draws=([\d.]+)", tail)
    if not lines:
        return None
    fps, ms, draws = lines[-1]
    return f"{float(fps):.1f} fps real · {float(ms):.1f} ms a frame · {float(draws):.0f} draws"


def proton_dir() -> Path | None:
    """The Proton the scripts run, including the opt-in QPC copy."""
    if os.environ.get("PROTON"):
        own = Path(os.environ["PROTON"])
        return own if (own / "files" / "bin" / "wine").exists() else None
    if os.environ.get("PROTON_QPC", "0") == "1":
        qpc = BASE / "proton-patched-qpc"
        return qpc if (qpc / "valhalla-qpc").is_file() and (qpc / "files" / "bin" / "wine").exists() else None
    if os.environ.get("PATCHED", "1") == "1" and (BASE / "proton-patched" / "files" / "bin" / "wineserver").exists():
        return BASE / "proton-patched"
    home = Path.home()
    for steam in (home / ".steam/steam", home / ".steam/root", home / ".local/share/Steam",
                  home / ".var/app/com.valvesoftware.Steam/.local/share/Steam",
                  home / ".var/app/com.valvesoftware.Steam/data/Steam", home / "snap/steam/common/.local/share/Steam"):
        libraries = [steam]
        try:
            text = (steam / "steamapps" / "libraryfolders.vdf").read_text(errors="replace")
            libraries += [Path(p) for p in re.findall(r'"path"\s+"(.*?)"', text)]
        except OSError:
            pass
        for library in libraries:
            p = library / "steamapps" / "common" / "Proton - Experimental"
            if (p / "files" / "bin" / "wine").exists():
                return p
    return None


# The Proton Experimental the runs were tested with.
TESTED_PROTON = 20261112


def proton_note(proton: Path) -> str:
    """What is to be said of a Proton ("": nothing)."""
    try:
        version = (proton / "version").read_text(errors="replace").strip()
    except OSError:
        return "no version file: is this a Proton folder?"
    if "GE-Proton" in version or "cachyos" in version.lower():
        return "not the Proton that was tested: the driver's side of some builds crashes on the game's shaders; Proton Experimental is"
    if m := re.search(r"experimental.*-(20\d{6})", version):
        return "older than the one tested: update Proton Experimental in Steam" if int(m.group(1)) < TESTED_PROTON else ""
    return "not Proton Experimental, which is what was tested"


def proton_patched(proton: Path) -> bool:
    """Whether a Proton has this project's wineserver (setup-proton.sh, or made by hand)."""
    return (proton / "valhalla-patched").exists() or (proton / "files" / "bin" / "wineserver.orig").exists()


def system_info(game_dir: Path | None = None) -> list[tuple[str, str, bool]]:
    """(what, found, all right) for the system check."""
    rows = []
    cpu = "?"
    try:
        for line in open("/proc/cpuinfo"):
            if line.startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    rows.append(("Processor", cpu, cpu != "?"))
    ram_gb = 0.0
    try:
        for line in open("/proc/meminfo"):
            if line.startswith("MemTotal"):
                ram_gb = int(line.split()[1]) / 1024 / 1024
    except OSError:
        pass
    rows.append(("Memory", f"{ram_gb:.0f} GB" + ("" if ram_gb >= 30 else " (the game wants about 30: under it the PC swaps and stutters)"), ram_gb >= 15))
    gpu = "?"
    if shutil.which("lspci"):
        try:
            out = subprocess.run(["lspci"], capture_output=True, text=True, timeout=5).stdout
            for line in out.splitlines():
                if re.search(r"VGA|3D controller|Display controller", line):
                    gpu = line.split(": ", 1)[-1]
                    if "AMD" in gpu or "ATI" in gpu:
                        break
        except (OSError, subprocess.SubprocessError):
            pass
    memory = card_memory_gb()
    rows.append(("Graphics card", gpu + (f", {memory:.0f} GB" if memory else "")
                 + (" (8 GB is the least: the picture is black for the most part with less)" if 0 < memory < 7 else ""),
                 gpu != "?" and not 0 < memory < 7))
    proton = proton_dir()
    missing_proton = ("experimental QPC copy missing: run ./linux/setup-proton-qpc.sh"
                      if os.environ.get("PROTON_QPC") == "1" and not os.environ.get("PROTON")
                      else "missing (Proton Experimental from Steam, or PROTON=)")
    rows.append(("Proton", str(proton) if proton else missing_proton, proton is not None))
    if proton:
        note = proton_note(proton)
        rows.append(("Proton's version", note or "as tested", not note))
        patched = proton_patched(proton)
        rows.append(("Proton's patches", "in" if patched else "not in: about half the frame rate, and random crashes (Tools, Set up Proton)", patched))
    folder = game_dir or Settings.load().game_path()
    game = game_exe(folder)
    fault = folder_fault(folder)
    rows.append(("Game files", fault or (str(folder) if game else f"no executable in {folder}"), game is not None and not fault))
    bar, ok = resizable_bar()
    rows.append(("Resizable BAR", bar, ok))
    driver, ok = driver_state()
    rows.append(("Vulkan driver", driver, ok))
    rows.append(("Valhalla build", "found" if EXE.exists() else "missing (build it first)", EXE.exists()))
    compiler, ok = shader_compiler()
    rows.append(("Shader compiler", compiler, ok))
    fsr = fsr_there()
    rows.append(("AMD FidelityFX", "found" if fsr else "missing: the game's own upscaler is used", fsr))
    rows.append(("Launch script", "found" if (BASE / "run-xmem.sh").exists() else "missing", (BASE / "run-xmem.sh").exists()))
    return rows


# ---------------------------------------------------------------- the window

ACCENT = "#ff5c8a"
ACCENT2 = "#ffa14d"

STYLE = """
* { font-family: "Inter", "Noto Sans", sans-serif; font-size: 10pt; color: #eef0f3; }
QLabel#wordmark { font-size: 15pt; font-weight: 700; letter-spacing: 3px; color: #ffffff; }
QLabel#credit { font-size: 9pt; color: rgba(255,255,255,0.62); }
QPushButton#nav { background: transparent; border: none; border-bottom: 2px solid transparent; padding: 8px 2px;
    margin: 0 12px; color: rgba(255,255,255,0.66); font-size: 10pt; font-weight: 600; letter-spacing: 1px; }
QPushButton#nav:hover { color: #ffffff; }
QPushButton#nav:checked { color: #ffffff; border-bottom: 2px solid """ + ACCENT + """; }
QLabel#herotitle { font-size: 30pt; font-weight: 800; color: #ffffff; }
QLabel#herosub { font-size: 11pt; color: rgba(255,255,255,0.78); }
QLabel#pagetitle { font-size: 20pt; font-weight: 700; color: #ffffff; }
QLabel#pagesub { color: rgba(255,255,255,0.65); }
QLabel#group { font-size: 8.5pt; font-weight: 700; color: rgba(255,255,255,0.55); letter-spacing: 2px; }
QLabel#rowtitle { font-size: 10.5pt; color: #f1f2f4; font-weight: 500; }
QLabel#rowdesc { font-size: 9pt; color: rgba(255,255,255,0.55); }
QFrame#rows { background: rgba(14,15,20,0.80); border: 1px solid rgba(255,255,255,0.08); border-radius: 4px; }
QFrame#divider { background: rgba(255,255,255,0.07); max-height: 1px; min-height: 1px; border: none; }
QComboBox, QSpinBox { background: rgba(255,255,255,0.06); border: 1px solid rgba(255,255,255,0.14); border-radius: 3px;
    padding: 5px 10px; min-height: 22px; min-width: 180px; }
QComboBox:hover, QSpinBox:hover { border-color: rgba(255,255,255,0.32); }
QComboBox:focus, QSpinBox:focus { border-color: """ + ACCENT + """; }
QComboBox::drop-down { border: none; width: 22px; }
QComboBox QAbstractItemView { background: #17181e; border: 1px solid #2c2e37; selection-background-color: #3a2230;
    outline: none; padding: 4px; }
QRadioButton { spacing: 10px; }
QRadioButton::indicator { width: 14px; height: 14px; border-radius: 8px; border: 2px solid rgba(255,255,255,0.4); background: transparent; }
QRadioButton::indicator:checked { border: 5px solid """ + ACCENT + """; background: #ffffff; }
QPushButton#seg, QPushButton#segfirst, QPushButton#seglast { background: rgba(10,10,14,0.55); border: 1px solid rgba(255,255,255,0.16);
    padding: 7px 18px; color: rgba(255,255,255,0.8); font-weight: 600; border-radius: 0; }
QPushButton#segfirst { border-top-left-radius: 3px; border-bottom-left-radius: 3px; }
QPushButton#seglast { border-top-right-radius: 3px; border-bottom-right-radius: 3px; }
QPushButton#seg:checked, QPushButton#segfirst:checked, QPushButton#seglast:checked {
    background: rgba(255,92,138,0.22); border-color: """ + ACCENT + """; color: #ffffff; }
QPushButton#ghost { background: rgba(10,10,14,0.55); border: 1px solid rgba(255,255,255,0.22); border-radius: 3px;
    padding: 9px 20px; color: #eef0f3; font-weight: 600; }
QPushButton#ghost:hover { border-color: rgba(255,255,255,0.5); }
QPushButton#ghost:disabled { color: rgba(255,255,255,0.3); border-color: rgba(255,255,255,0.1); }
QPushButton#play { background: qlineargradient(x1:0,y1:0,x2:1,y2:0, stop:0 """ + ACCENT + """, stop:1 """ + ACCENT2 + """);
    color: #1a0a10; border: none; border-radius: 3px; font-size: 15pt; font-weight: 800; letter-spacing: 4px; padding: 14px 64px; }
QPushButton#play:hover { background: qlineargradient(x1:0,y1:0,x2:1,y2:0, stop:0 #ff7aa0, stop:1 #ffb56e); }
QPushButton#play:disabled { background: rgba(255,255,255,0.12); color: rgba(255,255,255,0.4); }
QLabel#status { color: rgba(255,255,255,0.72); }
QLabel#chip { background: rgba(10,10,14,0.6); border: 1px solid rgba(255,255,255,0.16); border-radius: 3px;
    padding: 4px 10px; color: #f1f2f4; font-size: 9pt; font-weight: 600; }
QLabel#ok { color: #6fdc9b; } QLabel#bad { color: #ff7d6e; }
QPlainTextEdit { background: rgba(8,8,11,0.85); border: 1px solid rgba(255,255,255,0.08); border-radius: 4px;
    font-family: "JetBrains Mono", "Noto Sans Mono", monospace; font-size: 9pt; color: #c8ccd2; padding: 6px; }
QSlider::groove:horizontal { height: 4px; background: rgba(255,255,255,0.18); border-radius: 2px; }
QSlider::sub-page:horizontal { background: """ + ACCENT + """; border-radius: 2px; }
QSlider::handle:horizontal { background: #ffffff; width: 14px; margin: -6px 0; border-radius: 7px; }
QScrollArea, QScrollArea > QWidget > QWidget { border: none; background: transparent; }
QScrollBar:vertical { background: transparent; width: 8px; }
QScrollBar::handle:vertical { background: rgba(255,255,255,0.2); border-radius: 4px; min-height: 30px; }
QScrollBar::add-line, QScrollBar::sub-line { height: 0; }
QStackedWidget, QWidget#page { background: transparent; }
"""


def run_window() -> int:
    from PySide6.QtCore import QProcess, QProcessEnvironment, QRectF, QSize, Qt, QTimer
    from PySide6.QtGui import QColor, QLinearGradient, QPainter, QPixmap
    from PySide6.QtWidgets import (
        QAbstractButton, QApplication, QButtonGroup, QComboBox, QFrame, QGridLayout, QHBoxLayout, QLabel,
        QMainWindow, QMessageBox, QPlainTextEdit, QPushButton, QScrollArea, QSlider,
        QStackedWidget, QVBoxLayout, QWidget,
    )

    app = QApplication(sys.argv)
    app.setApplicationName("Valhalla")
    app.setStyleSheet(STYLE)
    begin_log()

    class Backdrop(QWidget):
        """The title's key art over the whole window in two layers: a soft,
        blurred one deep behind and the sharp art in front. Both follow the
        mouse a little (the front one more: parallax) and drift slowly. The
        Play page shows the art; the settings pages the soft layer, darker."""

        DEPTH_FRONT = 22.0  # pixels the front layer moves, at the window's edge
        DEPTH_BACK = 9.0

        def __init__(self) -> None:
            super().__init__()
            self.art = next((QPixmap(str(p)) for p in key_art(Settings.load().game_path()) if p.exists()),
                            QPixmap())
            self.dim = 0.0
            self.front = QPixmap()
            self.back = QPixmap()
            self.size_cached = (0, 0)
            self.offset = [0.0, 0.0]
            self.started = time.time()
            self.timer = QTimer(self)
            self.timer.timeout.connect(self.step)
            self.timer.start(16)

        def layers(self) -> None:
            w, h = self.width(), self.height()
            if self.art.isNull() or self.size_cached == (w, h):
                return
            self.size_cached = (w, h)
            # Room for the layers to move: a little larger than the window.
            margin = 1.0 + 2.6 * self.DEPTH_FRONT / max(1, min(w, h))
            cw, ch = int(w * margin), int(h * margin)
            self.front = self.art.scaled(cw, ch, Qt.KeepAspectRatioByExpanding, Qt.SmoothTransformation)
            self.back = self.soft().scaled(int(cw * 1.04), int(ch * 1.04), Qt.KeepAspectRatioByExpanding,
                                           Qt.SmoothTransformation)

        def soft(self) -> "QPixmap":
            """The art blurred (Gaussian, once), for the deep layer."""
            if getattr(self, "_soft", None) is not None:
                return self._soft
            pix = self.art.scaled(640, 360, Qt.KeepAspectRatioByExpanding, Qt.SmoothTransformation)
            try:
                import io
                from PIL import Image, ImageFilter
                from PySide6.QtCore import QBuffer, QByteArray, QIODevice
                data = QByteArray()
                buf = QBuffer(data)
                buf.open(QIODevice.WriteOnly)
                pix.save(buf, "PNG")
                im = Image.open(io.BytesIO(bytes(data))).convert("RGB").filter(ImageFilter.GaussianBlur(14))
                out = io.BytesIO()
                im.save(out, "PNG")
                blurred = QPixmap()
                blurred.loadFromData(out.getvalue())
                self._soft = blurred
            except Exception:
                self._soft = pix.scaled(40, 22, Qt.IgnoreAspectRatio, Qt.SmoothTransformation)
            return self._soft

        def step(self) -> None:
            if not self.isVisible():
                return
            from PySide6.QtGui import QCursor
            pos = self.mapFromGlobal(QCursor.pos())
            w, h = max(1, self.width()), max(1, self.height())
            target = [max(-1.0, min(1.0, (pos.x() - w / 2) / (w / 2))),
                      max(-1.0, min(1.0, (pos.y() - h / 2) / (h / 2)))]
            t = time.time() - self.started
            target[0] += 0.18 * math.sin(t * 0.11)
            target[1] += 0.12 * math.cos(t * 0.08)
            moved = False
            for i in range(2):
                new = self.offset[i] + (target[i] - self.offset[i]) * 0.06
                moved |= abs(new - self.offset[i]) > 0.002
                self.offset[i] = new
            if moved:
                self.update()

        def draw(self, p: "QPainter", pix: "QPixmap", depth: float) -> None:
            w, h = self.width(), self.height()
            x = (w - pix.width()) / 2 - self.offset[0] * depth
            y = (h - pix.height()) / 2 - self.offset[1] * depth
            p.drawPixmap(int(x), int(y), pix)

        def paintEvent(self, _event: object) -> None:
            self.layers()
            p = QPainter(self)
            p.setRenderHint(QPainter.SmoothPixmapTransform)
            w, h = self.width(), self.height()
            p.fillRect(self.rect(), QColor("#0b0b10"))
            if not self.back.isNull():
                self.draw(p, self.back, self.DEPTH_BACK)
            if not self.front.isNull() and self.dim < 0.3:
                p.setOpacity(1.0 - self.dim / 0.3)
                self.draw(p, self.front, self.DEPTH_FRONT)
                p.setOpacity(1.0)
            top = QLinearGradient(0, 0, 0, 130)
            top.setColorAt(0, QColor(6, 6, 10, 220))
            top.setColorAt(1, QColor(6, 6, 10, 0))
            p.fillRect(0, 0, w, 130, top)
            bottom = QLinearGradient(0, h * 0.42, 0, h)
            bottom.setColorAt(0, QColor(6, 6, 10, 0))
            bottom.setColorAt(1, QColor(6, 6, 10, 240))
            p.fillRect(0, int(h * 0.42), w, h - int(h * 0.42), bottom)
            left = QLinearGradient(0, 0, w * 0.6, 0)
            left.setColorAt(0, QColor(6, 6, 10, 180))
            left.setColorAt(1, QColor(6, 6, 10, 0))
            p.fillRect(0, 0, int(w * 0.6), h, left)
            if self.dim:
                p.fillRect(self.rect(), QColor(8, 8, 12, int(255 * self.dim)))

    class Toggle(QAbstractButton):
        """A switch."""

        def __init__(self) -> None:
            super().__init__()
            self.setCheckable(True)
            self.setCursor(Qt.PointingHandCursor)

        def sizeHint(self) -> QSize:
            return QSize(40, 22)

        def paintEvent(self, _event: object) -> None:
            p = QPainter(self)
            p.setRenderHint(QPainter.Antialiasing)
            on = self.isChecked()
            track = QColor(ACCENT) if on else QColor("#3a3f47")
            if not self.isEnabled():
                track = QColor("#2a2e34")
            p.setPen(Qt.NoPen)
            p.setBrush(track)
            p.drawRoundedRect(QRectF(0, 2, 40, 18), 9, 9)
            p.setBrush(QColor("#ffffff" if self.isEnabled() else "#6b7079"))
            x = 22 if on else 2
            p.drawEllipse(QRectF(x, 4, 14, 14))

    def label(text: str, name: str, wrap: bool = False) -> QLabel:
        l = QLabel(text)
        l.setObjectName(name)
        l.setWordWrap(wrap)
        return l

    class Rows(QFrame):
        """A group of settings rows: title and description left, control right."""

        def __init__(self) -> None:
            super().__init__()
            self.setObjectName("rows")
            self.box = QVBoxLayout(self)
            self.box.setContentsMargins(0, 0, 0, 0)
            self.box.setSpacing(0)
            self.count = 0

        def add(self, title: str, desc: str, control: QWidget) -> QWidget:
            if self.count:
                d = QFrame()
                d.setObjectName("divider")
                self.box.addWidget(d)
            row = QWidget()
            h = QHBoxLayout(row)
            h.setContentsMargins(18, 12, 18, 12)
            text = QVBoxLayout()
            text.setSpacing(2)
            text.addWidget(label(title, "rowtitle"))
            if desc:
                text.addWidget(label(desc, "rowdesc", True))
            h.addLayout(text, 1)
            h.addSpacing(24)
            h.addWidget(control, 0, Qt.AlignRight | Qt.AlignVCenter)
            self.box.addWidget(row)
            self.count += 1
            return row

    def page(title: str, subtitle: str) -> tuple[QScrollArea, QVBoxLayout]:
        inner = QWidget()
        inner.setObjectName("page")
        inner.setMaximumWidth(900)
        v = QVBoxLayout(inner)
        v.setContentsMargins(48, 26, 48, 30)
        v.setSpacing(8)
        v.addWidget(label(title, "pagetitle"))
        v.addWidget(label(subtitle, "pagesub", True))
        v.addSpacing(14)
        area = QScrollArea()
        area.setWidgetResizable(True)
        area.setWidget(inner)
        return area, v

    def group(v: QVBoxLayout, name: str) -> Rows:
        v.addSpacing(8)
        v.addWidget(label(name.upper(), "group"))
        v.addSpacing(2)
        rows = Rows()
        v.addWidget(rows)
        return rows

    class Window(QMainWindow):
        def __init__(self) -> None:
            super().__init__()
            self.s = Settings.load()
            self.loading = True
            self.started_at = 0.0
            self.game: subprocess.Popen | None = None
            self.stopping = False
            self.tool: QProcess | None = None
            self.closing = False
            self.setWindowTitle("Valhalla")
            self.resize(1120, 740)
            self.setMinimumSize(980, 640)
            self.backdrop = Backdrop()
            self.setCentralWidget(self.backdrop)
            v = QVBoxLayout(self.backdrop)
            v.setContentsMargins(0, 0, 0, 0)
            v.setSpacing(0)

            # The top bar.
            bar = QHBoxLayout()
            bar.setContentsMargins(40, 18, 40, 0)
            bar.addWidget(label("VALHALLA", "wordmark"))
            bar.addSpacing(34)
            self.stack = QStackedWidget()
            self.nav = QButtonGroup(self)
            for i, name in enumerate(["PLAY", "GRAPHICS", "PERFORMANCE", "SYSTEM", "TOOLS", "CONTROLS"]):
                b = QPushButton(name)
                b.setObjectName("nav")
                b.setCheckable(True)
                b.setCursor(Qt.PointingHandCursor)
                b.clicked.connect(lambda _=False, i=i: self.go(i))
                self.nav.addButton(b, i)
                bar.addWidget(b)
            bar.addStretch(1)
            self.music_button = QPushButton("MUTE MUSIC")
            self.music_button.setObjectName("nav")
            self.music_button.setCursor(Qt.PointingHandCursor)
            self.music_button.clicked.connect(self.mute_music)
            bar.addWidget(self.music_button)
            bar.addSpacing(18)
            self.side_status = label("", "credit")
            bar.addWidget(self.side_status)
            bar.addSpacing(18)
            bar.addWidget(label("by Slaktarn", "credit"))
            v.addLayout(bar)
            v.addWidget(self.stack, 1)

            # Launcher music (QtMultimedia; without it the setting says so and stays off).
            self.music_loaded: Path | None = None
            self.music_seek = False
            self.game_running = False
            try:
                from PySide6.QtMultimedia import QAudioOutput, QMediaPlayer
                self.player = QMediaPlayer(self)
                self.audio = QAudioOutput(self)
                self.player.setAudioOutput(self.audio)
                self.player.mediaStatusChanged.connect(self.music_status)
            except ImportError:
                self.player = None

            self.build_play()
            self.build_graphics()
            self.build_performance()
            self.build_system()
            self.build_tools()
            self.build_controls()

            self.nav.button(0).setChecked(True)
            self.show_settings()
            self.connect_changes()
            self.loading = False
            self.timer = QTimer(self)
            self.timer.timeout.connect(self.tick)
            self.timer.start(2000)
            self.tick()

        # Pages.
        def go(self, i: int) -> None:
            self.stack.setCurrentIndex(i)
            self.backdrop.dim = 0.0 if i == 0 else 0.5
            self.backdrop.update()

        def build_play(self) -> None:
            hero = QWidget()
            hero.setObjectName("page")
            v = QVBoxLayout(hero)
            v.setContentsMargins(48, 20, 48, 40)
            v.setSpacing(10)
            v.addStretch(1)
            presets = QHBoxLayout()
            presets.setSpacing(0)
            self.preset_buttons = QButtonGroup(self)
            names = [*PRESETS, "Custom"]
            for i, name in enumerate(names):
                b = QPushButton(name.upper())
                b.setObjectName("segfirst" if i == 0 else "seglast" if i == len(names) - 1 else "seg")
                b.setCheckable(True)
                b.setCursor(Qt.PointingHandCursor)
                b.setProperty("preset", name)
                b.clicked.connect(lambda _=False, n=name: self.choose_preset(n))
                self.preset_buttons.addButton(b)
                presets.addWidget(b)
            presets.addSpacing(12)
            # A Custom set-up goes back to the preset it came from.
            self.back_button = QPushButton("BACK TO S70")
            self.back_button.setObjectName("ghost")
            self.back_button.setCursor(Qt.PointingHandCursor)
            self.back_button.clicked.connect(lambda: self.choose_preset(self.s.base_preset))
            presets.addWidget(self.back_button)
            presets.addStretch(1)
            v.addWidget(label("PRESET", "group"))
            v.addLayout(presets)
            self.suggest_line = label("", "rowdesc")
            v.addWidget(self.suggest_line)
            v.addSpacing(6)
            self.chips = QHBoxLayout()
            self.chips.setSpacing(8)
            self.chip_labels = [label("", "chip") for _ in range(5)]
            for c in self.chip_labels:
                self.chips.addWidget(c)
            self.chips.addStretch(1)
            v.addLayout(self.chips)
            v.addSpacing(14)
            row = QHBoxLayout()
            row.setSpacing(12)
            self.play_button = QPushButton("PLAY")
            self.play_button.setObjectName("play")
            self.play_button.setCursor(Qt.PointingHandCursor)
            self.play_button.clicked.connect(self.play)
            row.addWidget(self.play_button)
            self.stop_button = QPushButton("STOP")
            self.stop_button.setObjectName("ghost")
            self.stop_button.clicked.connect(self.stop)
            row.addWidget(self.stop_button)
            row.addSpacing(10)
            self.status = label("", "status")
            row.addWidget(self.status, 1)
            v.addLayout(row)
            self.checks_line = label("", "rowdesc", True)
            v.addWidget(self.checks_line)
            self.summary_labels = {}
            self.stack.addWidget(hero)

        def build_graphics(self) -> None:
            area, v = page("Graphics", "Picture and AMD FidelityFX. Changes apply the next time the game starts.")
            rows = group(v, "Display")
            self.resolution = QComboBox()
            self.resolution.addItems(RESOLUTIONS)
            rows.add("Output resolution", "The size the game renders its frame for.", self.resolution)
            self.ui_4k = Toggle()
            rows.add("HUD and menus at their 4K size", "Below 4K the HUD and menus come out too large (and run off the screen); "
                     "this lays them out as at 4K.", self.ui_4k)
            self.fullscreen = Toggle()
            rows.add("Fullscreen", "Borderless fullscreen on the primary display; applies on the next launch. "
                     "On a screen of another shape (ultrawide) the picture keeps its own, with black beside it.",
                     self.fullscreen)
            self.frame_cap = QComboBox()
            self.frame_cap.addItems([n for n, _ in FRAME_CAPS])
            rows.add("Frame rate cap", "The pace the game runs its frames at.", self.frame_cap)
            rows = group(v, "AMD FidelityFX")
            self.upscaler = QComboBox()
            self.upscaler.addItem("AMD FSR", "fsr")
            self.upscaler.addItem("The game's own", "game")
            rows.add("Upscaler", "AMD FSR on the PC, or the game's own upscaling.", self.upscaler)
            self.fsr_quality = QComboBox()
            for name, scale in FSR_QUALITY:
                self.fsr_quality.addItem(f"{name} ({scale * 100:.0f}%)", name)
            rows.add("FSR quality", "The share of the output the game renders before upscaling: Quality 67%, Balanced 59%, Performance 50%, Native AA 100%.", self.fsr_quality)
            self.fsr4 = Toggle()
            rows.add("FSR 4", "Machine-learning upscaling on Radeon RX 9000 cards; on others FSR 3.1 is used by itself.", self.fsr4)
            self.frame_generation = Toggle()
            rows.add("Frame generation", "More frames on screen, but the real rate falls a lot on this build (20 to 23 fps while driving, "
                     "37 without): not recommended yet.", self.frame_generation)
            rows = group(v, "Lighting")
            slider = QWidget()
            sh = QHBoxLayout(slider)
            sh.setContentsMargins(0, 0, 0, 0)
            self.ambient = QSlider(Qt.Horizontal)
            self.ambient.setRange(40, 140)
            self.ambient.setFixedWidth(150)
            self.ambient_label = label("", "rowdesc")
            self.ambient_label.setFixedWidth(34)
            sh.addWidget(self.ambient)
            sh.addWidget(self.ambient_label)
            rows.add("Indirect light", "The strength of the light that stands in for ray-traced bounce light.", slider)
            self.reflections_hold = Toggle()
            rows.add("Hold reflections", "Keeps reflections to the light around them: no open-sky glow indoors.",
                     self.reflections_hold)
            self.ray_tracing = Toggle()
            rows.add("Ray tracing", "The game's ray-traced indirect light and reflections, about a third slower.",
                     self.ray_tracing)
            v.addStretch(1)
            self.stack.addWidget(area)

        def build_performance(self) -> None:
            area, v = page("Performance", "What is shown and written while playing.")
            rows = group(v, "While playing")
            self.stats_overlay = Toggle()
            rows.add("Stats overlay", "Rendered FPS (not including generated frames) and the frame's parts. "
                     "F3 shows and hides it.",
                     self.stats_overlay)
            self.stats_overlay_style = QComboBox()
            self.stats_overlay_style.addItem("Full", "full")
            self.stats_overlay_style.addItem("Compact", "compact")
            rows.add("Overlay style", "Compact is one small line; Full has the frame, the CPU, the GPU and memory. "
                     "Shift+F3 changes it while playing.",
                     self.stats_overlay_style)
            self.hw_log = Toggle()
            rows.add("Hardware log", "GPU and CPU once a second, beside the game's log.", self.hw_log)
            v.addStretch(1)
            self.stack.addWidget(area)

        def build_system(self) -> None:
            area, v = page("System", "What Valhalla found on this PC.")
            rows = group(v, "The game")
            self.game_label = label(str(self.s.game_path()), "rowdesc")
            cell = QWidget()
            ch = QHBoxLayout(cell)
            ch.setContentsMargins(0, 0, 0, 0)
            ch.addWidget(self.game_label)
            change = QPushButton("Change…")
            change.setObjectName("ghost")
            change.clicked.connect(self.choose_game_dir)
            ch.addWidget(change)
            find = QPushButton("Find it")
            find.setObjectName("ghost")
            find.clicked.connect(lambda: self.find_game(ask_first=False))
            ch.addWidget(find)
            rows.add("Game folder", "Your own copy of the game (the folder with its executable). "
                     "Valhalla ships without any game files.", cell)
            rows = group(v, "Launcher music")
            self.music = Toggle()
            rows.add("Launcher music", "Plays a music file of your own while this window is open. It stops while the "
                     "game runs and goes on when it ends. None comes with Valhalla." if self.player is not None else
                     "Needs Qt Multimedia, which this PySide6 does not have.", self.music)
            self.music_file_label = label("", "rowdesc")
            cell = QWidget()
            ch = QHBoxLayout(cell)
            ch.setContentsMargins(0, 0, 0, 0)
            ch.addWidget(self.music_file_label)
            self.music_choose = QPushButton("Choose…")
            self.music_choose.setObjectName("ghost")
            self.music_choose.clicked.connect(self.choose_music)
            ch.addWidget(self.music_choose)
            rows.add("Music file", "MP3, OGG, Opus, FLAC, WAV or M4A, on this PC.", cell)

            def bar(low: int, high: int) -> tuple[QWidget, QSlider, QLabel]:
                cell = QWidget()
                h = QHBoxLayout(cell)
                h.setContentsMargins(0, 0, 0, 0)
                b = QSlider(Qt.Horizontal)
                b.setRange(low, high)
                b.setFixedWidth(150)
                value = label("", "rowdesc")
                value.setFixedWidth(40)
                h.addWidget(b)
                h.addWidget(value)
                return cell, b, value

            cell, self.music_start, self.music_start_label = bar(0, 600)
            self.music_start.sliderReleased.connect(self.seek_music)
            rows.add("Start at", "Where it begins, and begins again when it ends.", cell)
            cell, self.music_volume, self.music_volume_label = bar(0, 100)
            rows.add("Volume", "How loud. MUTE MUSIC in the top bar silences it at once.", cell)
            rows = group(v, "This PC")
            for what, found, ok in system_info():
                value = label(found, "rowdesc")
                value.setAlignment(Qt.AlignRight | Qt.AlignVCenter)
                cell = QWidget()
                ch = QHBoxLayout(cell)
                ch.setContentsMargins(0, 0, 0, 0)
                ch.addWidget(value)
                ch.addWidget(label("●", "ok" if ok else "bad"))
                rows.add(what, "", cell)
            v.addStretch(1)
            self.stack.addWidget(area)

        def build_tools(self) -> None:
            area, v = page("Tools", "Preparation and files.")
            rows = group(v, "Preparation")
            self.prepare_button = QPushButton("Prepare")
            self.prepare_button.setObjectName("ghost")
            self.prepare_button.clicked.connect(self.prepare)
            rows.add("Shaders and pipelines", "After an update: translates every shader and builds the pipelines "
                     "the game used ahead, so the first minutes stutter less.", self.prepare_button)
            self.setup_button = QPushButton("Set up Proton")
            self.setup_button.setObjectName("ghost")
            self.setup_button.clicked.connect(self.setup_proton)
            rows.add("Proton with this project's patches", "About twice the frame rate, and no random crashes: a copy of "
                     "Proton Experimental with two files built from Valve's source. Steam's own is not changed. "
                     "Downloads about 400 MB; some minutes.", self.setup_button)
            self.driver_button = QPushButton("Set up the driver")
            self.driver_button.setObjectName("ghost")
            self.driver_button.clicked.connect(self.setup_driver)
            rows.add("The Vulkan driver of this project", "Needed. A copy of Mesa's AMD driver, built from its source with this "
                     "project's patch, for this game only: the system's is not changed. Downloads about 60 MB; some minutes.",
                     self.driver_button)
            self.dlls_button = QPushButton("Get the DLLs")
            self.dlls_button.setObjectName("ghost")
            self.dlls_button.clicked.connect(self.setup_dlls)
            rows.add("Microsoft's shader compiler and AMD FSR", "Needed: d3dcompiler_47.dll and dxil.dll, without which the "
                     "world is black; and FSR's two DLLs. From Microsoft's and AMD's own releases, each checked by its "
                     "SHA-256; DLLs already there are kept. Downloads about 125 MB.", self.dlls_button)
            self.update_button = QPushButton("Update")
            self.update_button.setObjectName("ghost")
            self.update_button.clicked.connect(self.update_now)
            self.update_button.setEnabled((ROOT / ".git").is_dir() and (ROOT / "install.sh").is_file())
            rows.add("Update SlaktarnVI", "Brings it up to date (git pull) and builds again what changed: the program, the "
                     "DLLs, the driver and Proton. Restart the launcher afterwards. The same as running install.sh again.",
                     self.update_button)
            self.clear_button = QPushButton("Clear caches")
            self.clear_button.setObjectName("ghost")
            self.clear_button.clicked.connect(self.clear_caches)
            rows.add("Clear caches", "For when something looks wrong after an update: deletes the translated shaders, "
                     "the pipelines and the driver's caches (asks first). Your saves and settings are kept. Prepare "
                     "runs again before the next start.", self.clear_button)
            rows = group(v, "Files")
            b = QPushButton("Open")
            b.setObjectName("ghost")
            b.clicked.connect(lambda: self.open_path(LOG_FILE))
            rows.add("The game's log", str(LOG_FILE), b)
            b = QPushButton("Open")
            b.setObjectName("ghost")
            b.clicked.connect(lambda: self.open_path(LAUNCHER_LOG))
            rows.add("The launcher's log", str(LAUNCHER_LOG), b)
            b = QPushButton("Copy a report")
            b.setObjectName("ghost")
            b.clicked.connect(self.copy_report)
            rows.add("For a bug report", "This PC, the settings and the ends of both logs, on the clipboard. "
                     "Your folder's name is left out; read it before you post it.", b)
            v.addSpacing(10)
            v.addWidget(label("OUTPUT", "group"))
            self.console_out = QPlainTextEdit()
            self.console_out.setReadOnly(True)
            self.console_out.setMinimumHeight(220)
            v.addWidget(self.console_out, 1)
            self.stack.addWidget(area)

        def build_controls(self) -> None:
            area, v = page("Controls", "A connected controller works as before. "
                           "Changes apply the next time the game starts.")
            rows = group(v, "Keyboard and mouse")
            self.keyboard_mouse = Toggle()
            rows.add("Play with keyboard and mouse", "The game sees them as a controller.", self.keyboard_mouse)

            def slider() -> tuple[QWidget, QSlider, QLabel]:
                cell = QWidget()
                h = QHBoxLayout(cell)
                h.setContentsMargins(0, 0, 0, 0)
                bar = QSlider(Qt.Horizontal)
                bar.setRange(20, 500)
                bar.setFixedWidth(150)
                value = label("", "rowdesc")
                value.setFixedWidth(34)
                h.addWidget(bar)
                h.addWidget(value)
                return cell, bar, value

            cell, self.mouse_sens, self.mouse_sens_label = slider()
            rows.add("Mouse sensitivity", "How far the view turns. Lower for mice with a high DPI.", cell)
            cell, self.mouse_sens_y, self.mouse_sens_y_label = slider()
            rows.add("Vertical sensitivity", "Up and down, on top of the mouse sensitivity.", cell)
            cell, self.mouse_aim, self.mouse_aim_label = slider()
            rows.add("Aim sensitivity", "On top while the aim button (right mouse) is held.", cell)
            self.mouse_invert_y = Toggle()
            rows.add("Invert up and down", "Mouse up looks down.", self.mouse_invert_y)
            rows = group(v, "Keys")
            self.key_guide = QComboBox()
            self.key_guide.addItems([name for name, _ in KEY_GUIDE])
            rows.add("Key guide", "Names the keys in the lower right corner. F1 shows or hides it. The layout (on foot, vehicle) is named for 4 s when it changes.", self.key_guide)
            for what, keys in KEY_LIST:
                rows.add(what, keys, QWidget())
            rows.add("Your own keys", f"Change keys in {KEYS_FILE} (how: docs/keyboard-mouse.md).", QWidget())
            v.addStretch(1)
            self.stack.addWidget(area)

        # Settings <-> widgets.
        def toggles(self) -> list:
            return [self.fullscreen, self.ui_4k, self.fsr4, self.frame_generation, self.reflections_hold, self.ray_tracing,
                    self.stats_overlay, self.hw_log,
                    self.keyboard_mouse, self.mouse_invert_y, self.music]

        def connect_changes(self) -> None:
            for w in (self.resolution, self.frame_cap, self.upscaler, self.fsr_quality, self.key_guide, self.stats_overlay_style):
                w.currentIndexChanged.connect(self.changed)
            for w in self.toggles():
                w.toggled.connect(self.changed)
            for w in (self.ambient, self.mouse_sens, self.mouse_sens_y, self.mouse_aim, self.music_start, self.music_volume):
                w.valueChanged.connect(self.changed)

        def show_settings(self) -> None:
            s = self.s
            self.loading = True
            self.resolution.setCurrentText(s.resolution)
            self.fullscreen.setChecked(s.fullscreen)
            self.frame_cap.setCurrentText(s.frame_cap)
            self.ambient.setValue(int(round(s.ambient * 100)))
            self.ui_4k.setChecked(s.ui_4k)
            self.reflections_hold.setChecked(s.reflections_hold)
            self.ray_tracing.setChecked(s.ray_tracing)
            self.upscaler.setCurrentIndex(max(0, self.upscaler.findData(s.upscaler)))
            self.fsr_quality.setCurrentIndex(max(0, self.fsr_quality.findData(s.fsr_quality)))
            self.fsr4.setChecked(s.fsr4)
            self.frame_generation.setChecked(s.frame_generation)
            self.stats_overlay.setChecked(s.stats_overlay)
            self.stats_overlay_style.setCurrentIndex(max(0, self.stats_overlay_style.findData(s.stats_overlay_style)))
            self.hw_log.setChecked(s.hw_log)
            self.keyboard_mouse.setChecked(s.keyboard_mouse)
            self.mouse_sens.setValue(int(round(s.mouse_sens * 100)))
            self.mouse_sens_y.setValue(int(round(s.mouse_sens_y * 100)))
            self.mouse_aim.setValue(int(round(s.mouse_aim * 100)))
            self.mouse_invert_y.setChecked(s.mouse_invert_y)
            self.key_guide.setCurrentIndex(max(0, self.key_guide.findText(s.key_guide)))
            self.music.setChecked(s.music and self.player is not None)
            self.music_start.setValue(s.music_start)
            self.music_volume.setValue(s.music_volume)
            for b in self.preset_buttons.buttons():
                b.setChecked(b.property("preset") == s.preset)
            self.refresh()
            self.loading = False

        def read_settings(self) -> None:
            s = self.s
            s.resolution = self.resolution.currentText()
            s.fullscreen = self.fullscreen.isChecked()
            s.frame_cap = self.frame_cap.currentText()
            s.ambient = self.ambient.value() / 100
            s.ui_4k = self.ui_4k.isChecked()
            s.reflections_hold = self.reflections_hold.isChecked()
            s.ray_tracing = self.ray_tracing.isChecked()
            s.upscaler = self.upscaler.currentData()
            s.fsr_quality = self.fsr_quality.currentData()
            s.fsr4 = self.fsr4.isChecked()
            s.frame_generation = self.frame_generation.isChecked()
            s.stats_overlay = self.stats_overlay.isChecked()
            s.stats_overlay_style = self.stats_overlay_style.currentData()
            s.hw_log = self.hw_log.isChecked()
            s.keyboard_mouse = self.keyboard_mouse.isChecked()
            s.mouse_sens = self.mouse_sens.value() / 100
            s.mouse_sens_y = self.mouse_sens_y.value() / 100
            s.mouse_aim = self.mouse_aim.value() / 100
            s.mouse_invert_y = self.mouse_invert_y.isChecked()
            s.key_guide = self.key_guide.currentText()
            s.music = self.music.isChecked()
            s.music_start = self.music_start.value()
            s.music_volume = self.music_volume.value()

        def refresh(self) -> None:
            s = self.s
            fsr = self.upscaler.currentData() == "fsr" and fsr_there()
            for w in (self.fsr_quality, self.fsr4, self.frame_generation):
                w.setEnabled(fsr)
            self.ambient_label.setText(f"{self.ambient.value() / 100:.2f}")
            for bar, value in ((self.mouse_sens, self.mouse_sens_label), (self.mouse_sens_y, self.mouse_sens_y_label),
                               (self.mouse_aim, self.mouse_aim_label)):
                value.setText(f"{bar.value() / 100:.2f}")
            for w in (self.mouse_sens, self.mouse_sens_y, self.mouse_aim, self.mouse_invert_y, self.key_guide):
                w.setEnabled(self.keyboard_mouse.isChecked())
            self.music.setEnabled(self.player is not None)
            for w in (self.music_choose, self.music_start, self.music_volume):
                w.setEnabled(self.player is not None and self.music.isChecked())
            self.music_file_label.setText(Path(s.music_file).name if s.music_file else "None chosen")
            self.music_start_label.setText(clock(self.music_start.value()))
            self.music_volume_label.setText(f"{self.music_volume.value()}%")
            up = f"FSR {'4' if s.fsr4 and can_fsr4() else '3.1'} {s.fsr_quality}" if s.upscaler == "fsr" else "GAME UPSCALER"
            chips = [s.resolution, up.upper(),
                     "FRAME GENERATION" if s.upscaler == "fsr" and s.frame_generation else "NO FRAME GENERATION",
                     "SERIES X", s.frame_cap.upper()]
            for c, text in zip(self.chip_labels, chips):
                c.setText(text)
            custom = s.preset == "Custom" and s.base_preset in PRESETS
            self.back_button.setVisible(custom)
            self.back_button.setText(f"BACK TO {s.base_preset.upper()}")
            if not hasattr(self, "suggested"):
                self.suggested = recommended_preset(card_memory_gb(), card_name())
            name, why = self.suggested
            self.suggest_line.setText(f"Suggested for this PC: {name} ({why})." + ("" if s.preset == name else
                                      f"  You have {s.preset}."))
            bad = [what for what, _, ok in system_info() if not ok]
            self.checks_line.setText("Everything Valhalla needs is in place." if not bad
                                     else "Missing: " + ", ".join(bad) + "  (see System)")
            for w in self.toggles():
                w.update()

        def changed(self, *_: object) -> None:
            if self.loading:
                return
            self.read_settings()
            if self.s.preset != "Custom" and any(
                getattr(self.s, k) != v for k, v in preset_values(self.s.preset).items()
            ):
                self.s.preset = "Custom"
                for b in self.preset_buttons.buttons():
                    b.setChecked(b.property("preset") == "Custom")
            self.refresh()
            self.s.save()
            self.tick()

        def choose_preset(self, name: str) -> None:
            apply_preset(self.s, name)
            self.show_settings()
            self.s.save()
            self.tick()

        # Play, stop and the status.
        def play(self) -> None:
            if game_pids():
                QMessageBox.information(self, "Valhalla", "The game is running already.")
                return
            missing = [f"{what}: {found}" for what, found, ok in system_info() if not ok and what in
                       ("Proton", "Game files", "Valhalla build", "Launch script", "Shader compiler", "Vulkan driver", "Resizable BAR")]
            if any(m.startswith("Game files") for m in missing) and self.find_game(ask_first=True):
                missing = [m for m in missing if not m.startswith("Game files")]
            if missing:
                log("Play: not started, " + "; ".join(missing))
                QMessageBox.warning(self, "Valhalla", "The game cannot start yet.\n\n" + "\n".join(missing))
                return
            self.read_settings()
            self.s.save()
            # Without the patched Proton: half the speed and random crashes. Said once a start of this.
            proton = proton_dir()
            if proton is not None and not proton_patched(proton) and not getattr(self, "asked_setup", False):
                self.asked_setup = True
                box = QMessageBox(self)
                box.setWindowTitle("Valhalla")
                box.setText("Your Proton does not have this project's patches.\n\nWithout them the game runs at about half "
                            "the speed and can crash at random. Setting it up makes a patched copy of Proton Experimental "
                            "(Steam's own is not changed); it downloads about 400 MB and takes some minutes.")
                setup = box.addButton("Set up now", QMessageBox.AcceptRole)
                box.addButton("Play anyway", QMessageBox.RejectRole)
                box.exec()
                if box.clickedButton() is setup:
                    self.setup_proton()
                    return
            # (The driver is asked for first of all: it is among what is missing above.)
            # The first start on a PC: the shaders are translated and the
            # pipelines built first (else the world is black while they are
            # made in play), then the game starts by itself.
            if not shaders_prepared():
                self.play_after_prepare = True
                self.status.setText("First start: preparing the shaders (a few minutes, once)…")
                self.go(4)
                self.nav.button(4).setChecked(True)
                self.prepare()
                return
            # An update changed how shaders are translated: the old ones would be made again while
            # playing (stutter, dark places) until they are prepared again.
            if shaders_stale():
                box = QMessageBox(self)
                box.setWindowTitle("Valhalla")
                box.setText("SlaktarnVI was updated and now translates the game's shaders differently.\n\nPreparing them "
                            "again takes a few minutes and saves stutter and dark places while you play.")
                again = box.addButton("Prepare, then play", QMessageBox.AcceptRole)
                box.addButton("Play now", QMessageBox.RejectRole)
                box.exec()
                if box.clickedButton() is again:
                    self.play_after_prepare = True
                    self.go(4)
                    self.nav.button(4).setChecked(True)
                    self.prepare()
                    return
            env = dict(os.environ)
            own = launch_env(self.s)
            env.update(own)
            if not self.s.hw_log:
                env["NO_HW_LOG"] = "1"
            log("Play: preset " + self.s.preset + "\n" + "\n".join(f"  {k}={v}" for k, v in sorted(own.items())))
            # What the script and Proton say goes to the launcher's log, the game's own to its log.
            try:
                LOG_DIR.mkdir(parents=True, exist_ok=True)
                said = open(LAUNCHER_LOG, "ab")
            except OSError:
                said = subprocess.DEVNULL
            try:
                self.game = subprocess.Popen(["bash", str(BASE / "run-xmem.sh")], cwd=BASE, env=env,
                                             stdout=said, stderr=subprocess.STDOUT, start_new_session=True)
            except OSError as e:
                log(f"the start script did not start: {e}")
                QMessageBox.warning(self, "Valhalla", f"The start script did not start: {e}")
                return
            finally:
                if said is not subprocess.DEVNULL:
                    said.close()
            self.started_at = time.time()
            self.stopping = False
            self.tick()

        def ended(self, code: int) -> None:
            """The game's script ended: said in the log, and to the user when nobody asked for it."""
            secs = int(time.time() - self.started_at)
            log(f"the game ended after {secs} s, code {code}" + (" (stopped here)" if self.stopping else ""))
            if code == 0 or self.stopping:
                self.last_session_text = None
                return
            tail = read_tail(LOG_FILE) if LOG_FILE.exists() and LOG_FILE.stat().st_mtime >= self.started_at - 1 else ""
            why = why_it_ended(tail + read_tail(LAUNCHER_LOG, 2_000) if "VALHALLA:" not in tail else tail)
            log("  " + why)
            self.last_session_text = None
            box = QMessageBox(self)
            box.setIcon(QMessageBox.Warning)
            box.setWindowTitle("Valhalla")
            box.setText(f"The game stopped by itself after {secs // 60}:{secs % 60:02d}.\n\n" + private(why))
            copy = box.addButton("Copy a report", QMessageBox.ActionRole)
            logs = box.addButton("Open the logs", QMessageBox.ActionRole)
            box.addButton("Close", QMessageBox.RejectRole)
            box.exec()
            if box.clickedButton() is copy:
                self.copy_report()
                QMessageBox.information(self, "Valhalla", "The report is on the clipboard: paste it into an issue on GitHub. "
                                        "Read it first; your folder's name is left out.")
            elif box.clickedButton() is logs:
                self.open_path(LOG_DIR)

        def copy_report(self) -> None:
            QApplication.clipboard().setText(report(self.s))
            self.console_out.appendPlainText("The report is on the clipboard. Read it before you post it.")

        def stop(self) -> None:
            self.stopping = True
            for pid in game_pids():
                try:
                    os.kill(pid, signal.SIGTERM)
                except OSError:
                    pass
            self.tick()

        def tick(self) -> None:
            if self.game is not None and (code := self.game.poll()) is not None:
                self.game = None
                self.ended(code)
            running = bool(game_pids()) or (self.game is not None and self.game.poll() is None)
            self.play_button.setEnabled(not running)
            self.stop_button.setEnabled(running)
            self.game_running = running
            self.update_music()
            if running:
                secs = int(time.time() - self.started_at) if self.started_at else 0
                fps = last_fps() if secs > 5 or not self.started_at else None
                text = "Running" + (f"  ·  {secs // 60}:{secs % 60:02d}" if self.started_at else "")
                if fps:
                    text += f"  ·  {fps}"
                self.status.setText(text)
                self.side_status.setText("●  GAME RUNNING")
            else:
                s = self.s
                parts = [s.resolution,
                         (f"FSR {'4' if s.fsr4 and can_fsr4() else '3.1'} {s.fsr_quality}" if s.upscaler == "fsr" else "Game upscaler"),
                         ("Frame generation" if s.upscaler == "fsr" and s.frame_generation else None),
                         "Series X", s.frame_cap]
                if getattr(self, "last_session_text", None) is None:
                    self.last_session_text = last_session(LOG_FILE) or ""
                self.status.setText("Ready" + (f"  ·  {self.last_session_text}" if self.last_session_text else ""))
                self.side_status.setText("")

        # Tools.
        def prepare(self) -> None:
            if self.tool is not None:
                return
            fault = folder_fault(self.s.game_path())
            if fault:
                self.play_after_prepare = False
                QMessageBox.warning(self, "Valhalla", f"The shaders cannot be prepared: {fault}.")
                return
            self.console_out.clear()
            steps = [["bash", str(BASE / "run-xmem.sh"), "shaders"], ["bash", str(BASE / "run-xmem.sh"), "warm"]]
            env = dict(os.environ)
            env.update({"EXE": str(EXE), "GAME_DIR": str(self.s.game_path()), "VALHALLA_HOME": str(STORE),
                        "LOG": str(LOG_DIR / "prepare.log")})
            LOG_DIR.mkdir(parents=True, exist_ok=True)
            self.prepare_button.setEnabled(False)
            self.prepare_button.setText("Preparing…")
            self.preparing = True
            self.run_steps(steps, env)

        def setup_proton(self) -> None:
            if self.tool is not None:
                return
            if game_pids():
                QMessageBox.information(self, "Valhalla", "Close the game first.")
                return
            self.console_out.clear()
            env = dict(os.environ)
            # (Steam's, not the copy there is.)
            env.pop("PROTON", None)
            self.setup_button.setEnabled(False)
            self.setup_button.setText("Setting up…")
            self.go(4)
            self.nav.button(4).setChecked(True)
            self.run_steps([["bash", str(BASE / "setup-proton.sh")]], env)

        def setup_dlls(self) -> None:
            if self.tool is not None:
                return
            self.console_out.clear()
            self.dlls_button.setEnabled(False)
            self.dlls_button.setText("Fetching…")
            self.go(4)
            self.nav.button(4).setChecked(True)
            self.run_steps([["bash", str(BASE / "setup-dlls.sh")]], dict(os.environ))

        def setup_driver(self) -> None:
            if self.tool is not None:
                return
            if game_pids():
                QMessageBox.information(self, "Valhalla", "Close the game first.")
                return
            self.console_out.clear()
            self.driver_button.setEnabled(False)
            self.driver_button.setText("Setting up…")
            self.go(4)
            self.nav.button(4).setChecked(True)
            self.run_steps([["bash", str(BASE / "setup-driver.sh")]], dict(os.environ))

        def tools_idle(self) -> None:
            """The Tools buttons back, once no step runs."""
            self.tool = None
            self.prepare_button.setEnabled(True)
            self.prepare_button.setText("Prepare")
            self.setup_button.setEnabled(True)
            self.setup_button.setText("Set up Proton")
            self.driver_button.setEnabled(True)
            self.driver_button.setText("Set up the driver")
            self.dlls_button.setEnabled(True)
            self.dlls_button.setText("Get the DLLs")
            self.update_button.setText("Update")
            self.update_button.setEnabled((ROOT / ".git").is_dir() and (ROOT / "install.sh").is_file())

        def steps_failed(self, reason: str) -> None:
            """A step failed: the steps after it are not run, nothing is called done and Play does not follow
            (PR #45 by BottyIvan)."""
            log(f"failed: {reason}")
            self.tools_idle()
            self.preparing = False
            self.play_after_prepare = False
            updating, self.updating = getattr(self, "updating", None), None
            self.refresh()
            self.tick()
            self.console_out.appendPlainText(f"\nFailed: {reason}")
            if updating is not None:
                QMessageBox.warning(self, "Valhalla", f"The update failed: {reason}.\n\nIts output is in TOOLS.")

        def run_steps(self, steps: list[list[str]], env: dict[str, str]) -> None:
            if not steps:
                self.tools_idle()
                if getattr(self, "preparing", False):
                    self.preparing = False
                    if shaders_prepared():
                        mark_prepared()
                if getattr(self, "updating", None) is not None:
                    before, self.updating = self.updating, None
                    after = Path(__file__).stat().st_mtime if Path(__file__).exists() else 0
                    QMessageBox.information(self, "Valhalla", "The update is done." + (
                        "\n\nThe launcher itself was updated: close it and start it again." if after != before else
                        "") + "\n\nIts output is in TOOLS.")
                self.refresh()
                self.tick()
                self.console_out.appendPlainText("\nDone.")
                if getattr(self, "play_after_prepare", False):
                    self.play_after_prepare = False
                    if shaders_prepared():
                        self.play()
                    else:
                        QMessageBox.warning(self, "Valhalla", "The shaders were not prepared: see Tools.")
                return
            proc = QProcess(self)
            proc.setWorkingDirectory(str(BASE))
            penv = QProcessEnvironment()
            for k, v in env.items():
                penv.insert(k, v)
            proc.setProcessEnvironment(penv)
            proc.setProcessChannelMode(QProcess.MergedChannels)

            def said() -> None:
                text = re.sub(r"\x1b\[[0-9;]*m", "", bytes(proc.readAllStandardOutput()).decode(errors="replace")).rstrip()
                self.console_out.appendPlainText(text)
                log(text)
            proc.readyReadStandardOutput.connect(said)

            def done(code: int, status: QProcess.ExitStatus) -> None:
                log(f"ended, code {code}: {' '.join(steps[0][1:])}")
                if self.tool is not proc or self.closing:  # (a window being closed has no buttons left to set)
                    return
                name = next((Path(a).name for a in steps[0] if a.endswith(".sh")), Path(steps[0][0]).name)
                if status != QProcess.ExitStatus.NormalExit:
                    self.steps_failed(f"{name} crashed (code {code})")
                elif code != 0:
                    self.steps_failed(f"{name} ended with code {code}")
                else:
                    self.run_steps(steps[1:], env)
            proc.finished.connect(done)

            def not_started(error: QProcess.ProcessError) -> None:
                if error == QProcess.ProcessError.FailedToStart and self.tool is proc and not self.closing:
                    self.steps_failed(f"could not start {steps[0][0]}: {proc.errorString()}")
            proc.errorOccurred.connect(not_started)
            log("$ " + " ".join(steps[0][1:]))
            self.console_out.appendPlainText("$ " + " ".join(steps[0][1:]))
            self.tool = proc
            proc.start(steps[0][0], steps[0][1:])

        def find_game(self, ask_first: bool) -> bool:
            """Looks for the game in the usual places and offers what it found; whether one was taken."""
            if ask_first and QMessageBox.question(self, "Valhalla", "The game's folder is not set. Look for it in the "
                                                  "usual places (home, Games, Steam's libraries, other drives)?") != QMessageBox.Yes:
                return False
            QApplication.setOverrideCursor(Qt.WaitCursor)
            try:
                found = find_game_dirs()
            finally:
                QApplication.restoreOverrideCursor()
            if not found:
                QMessageBox.information(self, "Valhalla", "No copy of the game was found in the usual places. Choose its "
                                        "folder with SYSTEM, Game folder, Change.")
                return False
            if len(found) == 1:
                chosen = str(found[0])
                if QMessageBox.question(self, "Valhalla", f"Found:\n\n{private(chosen)}\n\nUse this folder?") != QMessageBox.Yes:
                    return False
            else:
                from PySide6.QtWidgets import QInputDialog
                chosen, ok = QInputDialog.getItem(self, "Valhalla", "Copies of the game found; which one?",
                                                  [str(p) for p in found], 0, False)
                if not ok:
                    return False
            self.s.game_dir = chosen
            self.s.save()
            self.game_label.setText(chosen)
            self.refresh()
            return True

        def update_now(self) -> None:
            if self.tool is not None:
                return
            if game_pids():
                QMessageBox.information(self, "Valhalla", "Close the game first.")
                return
            self.console_out.clear()
            self.update_button.setEnabled(False)
            self.update_button.setText("Updating…")
            self.updating = Path(__file__).stat().st_mtime
            self.go(4)
            self.nav.button(4).setChecked(True)
            self.run_steps([["bash", str(ROOT / "install.sh"), "--no-launch", "--no-menu", "--no-prepare"]], dict(os.environ))

        def clear_caches(self) -> None:
            if self.tool is not None:
                return
            if game_pids():
                QMessageBox.information(self, "Valhalla", "Close the game first.")
                return
            there = [p for p in caches() if p.exists()]
            if not there:
                QMessageBox.information(self, "Valhalla", "There are no caches to clear.")
                return
            gb = sum(folder_bytes(p) for p in there) / (1 << 30)
            if QMessageBox.question(self, "Valhalla", f"Delete {gb:.1f} GB of caches?\n\n" + "\n".join(private(str(p)) for p in there)
                                    + "\n\nYour saves and settings are kept. The next start prepares the shaders again "
                                    "(several minutes). This cannot be undone.") != QMessageBox.Yes:
                return
            for p in there:
                shutil.rmtree(p, ignore_errors=True)
            log("caches cleared: " + ", ".join(str(p) for p in there))
            self.refresh()
            QMessageBox.information(self, "Valhalla", "The caches are cleared.")

        def closeEvent(self, event: object) -> None:
            """Closing stops a Tools job that is still running: said first, and the job's end is not acted on."""
            if self.tool is not None and self.tool.state() != QProcess.NotRunning:
                if QMessageBox.question(self, "Valhalla", "A job in Tools is still running. Closing the launcher "
                                        "stops it, and it starts over the next time.\n\nClose anyway?") != QMessageBox.Yes:
                    event.ignore()
                    return
                log("closed while a job ran: it was stopped")
            self.closing = True
            if self.tool is not None:
                self.tool.kill()
                self.tool.waitForFinished(3000)
            if self.player is not None:
                self.player.stop()
            event.accept()

        # Launcher music.
        def update_music(self) -> None:
            """Plays, pauses or stops the music as the settings and the game say."""
            if self.player is None:
                return
            from PySide6.QtCore import QUrl
            from PySide6.QtMultimedia import QMediaPlayer
            src = music_source(self.s)
            self.audio.setVolume(music_gain(self.s.music_volume))
            self.music_button.setVisible(src is not None)
            self.music_button.setText("MUSIC ON" if self.s.music_muted else "MUTE MUSIC")
            if src is None:
                if self.music_loaded is not None:
                    self.player.stop()
                    self.player.setSource(QUrl())
                    self.music_loaded = None
                return
            if src != self.music_loaded:
                self.music_loaded = src
                self.music_seek = True  # music_status seeks and starts it once it is loaded
                self.player.setSource(QUrl.fromLocalFile(str(src)))
                return
            if self.music_seek:
                return
            playing = self.player.playbackState() == QMediaPlayer.PlayingState
            if music_wanted(self.s, self.game_running):
                if not playing:
                    self.player.play()
            elif playing:
                self.player.pause()

        def music_status(self, status: object) -> None:
            from PySide6.QtMultimedia import QMediaPlayer
            if status in (QMediaPlayer.LoadedMedia, QMediaPlayer.BufferedMedia) and self.music_seek:
                self.music_seek = False
                self.player.setPosition(music_start_ms(self.s.music_start, self.player.duration()))
                self.update_music()
            elif status == QMediaPlayer.EndOfMedia:
                self.player.setPosition(music_start_ms(self.s.music_start, self.player.duration()))
                self.update_music()
            elif status == QMediaPlayer.InvalidMedia:
                log(f"launcher music: cannot play {self.s.music_file}: {self.player.errorString()}")
                self.music_seek = False

        def seek_music(self) -> None:
            if self.player is not None and self.music_loaded is not None and not self.music_seek:
                self.player.setPosition(music_start_ms(self.music_start.value(), self.player.duration()))

        def mute_music(self) -> None:
            self.s.music_muted = not self.s.music_muted
            self.s.save()
            self.update_music()

        def choose_music(self) -> None:
            from PySide6.QtWidgets import QFileDialog
            start = str(Path(self.s.music_file).parent) if self.s.music_file else str(Path.home() / "Music")
            chosen, _ = QFileDialog.getOpenFileName(self, "Launcher music", start,
                                                    "Music (" + " ".join("*" + t for t in MUSIC_TYPES) + ")")
            if not chosen:
                return
            self.s.music_file = chosen
            self.s.music_muted = False
            self.s.save()
            self.refresh()
            self.update_music()

        def choose_game_dir(self) -> None:
            from PySide6.QtWidgets import QFileDialog
            chosen = QFileDialog.getExistingDirectory(self, "The game's folder", str(self.s.game_path()))
            if not chosen:
                return
            if game_exe(Path(chosen)) is None:
                QMessageBox.warning(self, "Valhalla", "There is no game executable in that folder"
                                    + (f" ({os.environ['GAME_EXE']}, named by GAME_EXE)." if os.environ.get("GAME_EXE") else "."))
                return
            fault = folder_fault(Path(chosen))
            if fault:
                QMessageBox.warning(self, "Valhalla", f"That folder cannot be used: {fault}.")
                return
            self.s.game_dir = chosen
            self.s.save()
            self.game_label.setText(chosen)
            QMessageBox.information(self, "Valhalla", "Game folder set. Restart the launcher to see its art.")
            self.refresh()

        def open_path(self, path: Path) -> None:
            if not path.exists():
                QMessageBox.information(self, "Valhalla", f"{path} does not exist yet.")
                return
            subprocess.Popen(["xdg-open", str(path)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                             start_new_session=True)

    w = Window()
    w.show()
    return app.exec()


def selftest() -> int:
    """The presets and settings give the environments the runs were tested with."""
    # The Tools page's scripts are where it starts them.
    for script in ("run-xmem.sh", "setup-driver.sh", "setup-proton.sh", "setup-dlls.sh"):
        assert (BASE / script).exists(), f"{script} beside run-xmem.sh"
    global can_fsr4
    real, can_fsr4 = can_fsr4, lambda: True  # whatever card is here
    global fsr_there
    there, fsr_there = fsr_there, lambda: True  # and whether AMD's DLL is
    global card_memory_gb
    memory, card_memory_gb = card_memory_gb, lambda: 16.0
    s = apply_preset(Settings(), "S70")
    env = launch_env(s)
    assert env["VICTORY_FULLSCREEN"] == "1" and env["VICTORY_PILLARBOX"] == "1", env
    plain = launch_env(Settings())
    assert plain["VICTORY_FULLSCREEN"] == "0" and plain["VICTORY_PILLARBOX"] == "0", plain
    assert launch_env(Settings(fullscreen=True))["VICTORY_FULLSCREEN"] == "1"
    assert env["VICTORY_OUTPUT"] == "2560x1440" and env["VICTORY_FRAME_INTERVAL_MS"] == "16.667", env
    for name in ("S70", "S700"):  # the title's own upscaler, no frame generation
        own = launch_env(apply_preset(Settings(upscaler="fsr", frame_generation=True), name))
        assert not {"VICTORY_UPSCALER", "VICTORY_FIDELITYFX_DIR", "VICTORY_FIDELITYFX_FRAMEGEN", "FSR4_UPGRADE"} & set(own), own
    fsr = launch_env(Settings(upscaler="fsr", frame_generation=True))
    assert fsr["VICTORY_UPSCALER"] == "7" and fsr["VICTORY_FFX_SCALE"] == "0.6667" and fsr["VICTORY_FIDELITYFX_FRAMEGEN"] == "1", fsr
    assert fsr["VICTORY_FIDELITYFX_FRAMEGEN_DIRECT"] == "1", fsr
    assert fsr["FSR4_UPGRADE"] == "1" and fsr["VICTORY_FSR_VERSION"] == "4", fsr
    assert "RT" not in env and env["VALHALLA_HOME"] == str(STORE), env
    # A card of 8 GB: the same at 1080p, and that is the preset there.
    card_memory_gb = lambda: 8.0
    small = apply_preset(Settings(), "S70")
    assert small.preset == "S70" and small.resolution == "1920x1080" and preset_values("S70")["fsr_quality"] == "Quality"
    for gb, s70_wants, s700_wants in ((0.0, "2560x1440", "2560x1440"), (8.0, "1920x1080", "1920x1080"), (12.0, "2560x1440", "2560x1440"),
                                      (15.9, "2560x1440", "3840x2160"), (24.0, "2560x1440", "3840x2160")):
        card_memory_gb = lambda gb=gb: gb
        assert preset_values("S70")["resolution"] == s70_wants and preset_values("S700")["resolution"] == s700_wants, gb
    card_memory_gb = lambda: 16.0
    s700 = launch_env(apply_preset(Settings(), "S700"))
    assert s700["VICTORY_OUTPUT"] == "3840x2160" and "RT" not in s700, s700
    assert apply_preset(Settings(), "S700").preset == "S700" and list(PRESETS) == ["Low", "Medium", "High", "Ultra", "S70", "S700"]
    # The preset for a card; Back to the preset a Custom set-up came from.
    assert recommended_preset(8.0, "Navi 23 [Radeon RX 6600]")[0] == "Low"
    assert recommended_preset(10.0, "")[0] == "Medium" and recommended_preset(12.0, "")[0] == "High"
    assert recommended_preset(16.0, "Navi 48 [Radeon RX 9070 XT]")[0] == "S70"
    assert recommended_preset(16.0, "Navi 31 [Radeon RX 7900 XT]")[0] == "High" and recommended_preset(0, "")[0] == "S70"
    b = apply_preset(Settings(), "High")
    assert b.base_preset == "High" and apply_preset(b, "nope").base_preset == "High"
    # The game found in a made-up home, and only there; caches never hold the saves.
    import tempfile
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        game = t / "Games" / "My copy"
        game.mkdir(parents=True)
        (game / "shaders.rpf").write_bytes(b"x")
        with open(game / "title.exe", "wb") as f:
            f.truncate(5 << 20)
        (t / "Games" / "other").mkdir()
        (t / "Games" / "other" / "title.exe").write_bytes(b"small")
        assert find_game_dirs([t], depth=3) == [game], find_game_dirs([t], depth=3)
        assert find_game_dirs([t], depth=1) == [], "not deeper than asked"
        # The last session in a log: its length and median real rate.
        logf = t / "valhalla.log"
        logf.write_text("2026-12-02T10:00:00.1Z INFO start\n" + "".join(
            f"2026-12-02T10:{m:02d}:00.0Z INFO stats: frame fps={fps} frame_ms=25.0 draws=7000\n"
            for m, fps in ((1, 40.0), (2, 44.0), (3, 41.0))) + "2026-12-02T11:02:30.0Z INFO end\n")
        assert last_session(logf) == "Last time: 1:02:30 played, median 41 fps real", last_session(logf)
        assert last_session(t / "none.log") is None
        # Shaders prepared by an older translator: stale until prepared again.
        global SHADER_CACHE, PREPARED_STAMP, ROOT
        saved = (SHADER_CACHE, PREPARED_STAMP, ROOT)
        SHADER_CACHE, ROOT = t / "cache" / "shaders", t / "tree"
        PREPARED_STAMP = SHADER_CACHE.parent / "prepared-for-translator.txt"
        (ROOT / "crates" / "victory-shader" / "src").mkdir(parents=True)
        (ROOT / "crates" / "victory-shader" / "src" / "lib.rs").write_text("pub const TRANSLATOR_VERSION: u32 = 13;\n")
        assert not shaders_stale(), "nothing prepared: the first start prepares"
        SHADER_CACHE.mkdir(parents=True)
        (SHADER_CACHE / "a").write_text("x")
        assert not shaders_stale() and PREPARED_STAMP.read_text().strip() == "13", "prepared before the stamp: taken as this one"
        PREPARED_STAMP.write_text("12\n")
        assert shaders_stale(), "prepared by translator 12, this tree is 13"
        mark_prepared()
        assert not shaders_stale()
        SHADER_CACHE, PREPARED_STAMP, ROOT = saved
    assert all("data" not in p.parts for p in caches()) and SHADER_CACHE.parent in caches()
    # The four of the first release: each a preset of its own, all with every setting a preset sets.
    assert all(set(PRESETS[n]) == set(PRESETS["S70"]) for n in PRESETS), "a preset leaves a setting as the one before had it"
    low, med, high, ultra = (launch_env(apply_preset(Settings(), n)) for n in ("Low", "Medium", "High", "Ultra"))
    assert low["VICTORY_OUTPUT"] == "1920x1080" and low["VICTORY_FFX_SCALE"] == "0.5" and low["VICTORY_FRAME_INTERVAL_MS"] == "33.333", low
    assert med["VICTORY_OUTPUT"] == "1920x1080" and med["VICTORY_FFX_SCALE"] == "0.6667", med
    assert high["VICTORY_OUTPUT"] == "2560x1440" and ultra["VICTORY_OUTPUT"] == "3840x2160", (high, ultra)
    assert not any("VICTORY_FIDELITYFX_FRAMEGEN" in e or "RT" in e for e in (low, med, high, ultra)), "no frame generation, no ray tracing"
    assert all(e["VICTORY_UPSCALER"] == "7" for e in (low, med, high, ultra)), "AMD FSR where its DLLs are"
    card_memory_gb = lambda: 12.0
    assert preset_values("Ultra")["resolution"] == "2560x1440", "4K only on cards of 16 GB"
    card_memory_gb = lambda: 16.0
    plane = lambda **k: launch_env(Settings(**k)).get("VICTORY_UI_PLANE")
    assert "VICTORY_UI_PLANE" not in s700 and env["VICTORY_UI_PLANE"] == "3840x2160", "4K lays the HUD out itself"
    assert plane(ui_4k=False) is None and plane(resolution="1920x1080", frame_generation=False) == "3840x2160"
    assert plane(resolution="3840x2160", frame_generation=True, upscaler="fsr") == "3840x2160", "a still HUD between generated frames"
    assert plane(resolution="3840x2160", frame_generation=True, upscaler="game") is None
    card_memory_gb = lambda: 16.0
    low = launch_env(Settings(resolution="1920x1080", upscaler="fsr", fsr_quality="Performance", fsr4=False, frame_cap="30 fps"))
    # A preset that is no more: its values stay, as settings of one's own.
    was = apply_preset(Settings(preset="Series S", resolution="1920x1080"), "Series S")
    assert was.preset == "Custom" and was.resolution == "1920x1080"
    # A DLL that is none, or another processor's, is told; so is a Proton.
    for name in ("a b 1.0", "a..b", ".hidden", "c:d", "åäö 1.0", "sp in side", "./x", "../x", "/x/y"):
        assert folder_fault(Path("/games") / name) == "", name
    for name, what in (("x 1.0.", "dot"), ("sp ", "space"), ("mid./inner", "dot"), ("q?x", "?"), ("st*r", "*"),
                       ("b\\s", "\\"), ("l<t", "<"), ("g>t", ">"), ("p|p", "|"), ('q"q', '"')):
        assert what in folder_fault(Path("/games") / name), name
    assert dll_fault(b"<!DOCTYPE html>" + b" " * 5000) == "damaged or no DLL"
    head = bytearray(b"MZ" + bytes(0x3A) + (0x40).to_bytes(4, "little") + b"PE\0\0" + bytes(20 + 240 + 40))
    head[0x44:0x46], head[0x46:0x48], head[0x54:0x56] = (0x8664).to_bytes(2, "little"), (1).to_bytes(2, "little"), (240).to_bytes(2, "little")
    assert dll_fault(bytes(head)) == ""
    head[0x44:0x46] = (0xAA64).to_bytes(2, "little")
    assert "another processor" in dll_fault(bytes(head))
    import tempfile
    with tempfile.TemporaryDirectory() as d:
        for version, said in (("1794497090 experimental-11.0-20261112-x86_64", ""), ("1 experimental-11.0-20261001-x86_64", "older"),
                              ("1 GE-Proton11-11", "not the Proton"), ("1 proton-10.0-4b", "not Proton Experimental")):
            (Path(d) / "version").write_text(version + "\n")
            assert proton_note(Path(d)).startswith(said) and bool(proton_note(Path(d))) == bool(said), version
        assert not proton_patched(Path(d))
        (Path(d) / "valhalla-patched").write_text("x")
        assert proton_patched(Path(d))
    for tail, said in (("exit 3\n", "code 3"), ("exit 53\n", "53"), ("VALHALLA: no such thing\nexit 1\n", "no such thing"),
                       ("ERROR x: it ends the program (code 3): a fault\nexit 3\n", "The Vulkan driver")):
        assert said in why_it_ended(tail), (tail, why_it_ended(tail))
    # No preset has ray tracing on, and nothing here sets the Series S profile, low memory mode or
    # captures: 1 fps, starts that fail, 4 fps.
    for name, values in PRESETS.items():
        assert not values["ray_tracing"], name
        assert not {"CONSOLE", "VICTORY_WINDOW_PLAIN", "VICTORY_CAPTURE", "RT"} & set(launch_env(apply_preset(Settings(), name))), name
    # Settings saved before: what is no more is left out, and a preset is what it is now.
    global SETTINGS_FILE
    import tempfile
    kept, folder = SETTINGS_FILE, tempfile.TemporaryDirectory()
    SETTINGS_FILE = Path(folder.name) / "launcher.json"
    SETTINGS_FILE.write_text(json.dumps(dict(preset="S70", ray_tracing=True, console="series-s", low_memory=True,
                                             frame_cap="Unlimited", pipeline_wait_ms=500, resolution="1x1")))
    old = Settings.load()
    assert not old.ray_tracing and old.frame_cap == "60 fps" and old.resolution == "2560x1440", old
    SETTINGS_FILE.write_text(json.dumps(dict(preset="Custom", ray_tracing=True, frame_cap="Unlimited", resolution="1x1")))
    old = Settings.load()
    assert old.ray_tracing and old.frame_cap == "60 fps" and old.resolution == "2560x1440" and old.preset == "Custom", old
    SETTINGS_FILE, _ = kept, folder.cleanup()
    # Without AMD's DLL, whatever is chosen: the title's own upscaler.
    fsr_there = lambda: False
    without = launch_env(Settings(upscaler="fsr", frame_generation=True))
    assert not {"VICTORY_UPSCALER", "VICTORY_FIDELITYFX_DIR", "VICTORY_FIDELITYFX_FRAMEGEN"} & set(without), without
    fsr_there = lambda: True
    assert low["VICTORY_FRAME_INTERVAL_MS"] == "33.333" and low["VICTORY_FFX_SCALE"] == "0.5", low
    own = Settings(upscaler="game", frame_generation=True)
    assert "VICTORY_UPSCALER" not in launch_env(own) and "VICTORY_FIDELITYFX_FRAMEGEN" not in launch_env(own)
    assert env["VICTORY_PANEL"] == "1" and launch_env(Settings(stats_overlay_style="compact"))["VICTORY_PANEL"] == "compact"
    assert launch_env(Settings(stats_overlay=False))["VICTORY_PANEL"] == "0"
    # The light memory and the flash fixes are on in every launch.
    fixes = {"VICTORY_AMBIENT_MEMORY": "1", "VICTORY_PARTLY_CLAMP": "1", "VICTORY_KEEP_SHOWN": "2",
             "VICTORY_GRAY_WAITING": "1", "VICTORY_NEUTRAL_ALPHA": "127"}
    for preset in ("S70", "S700"):
        e = launch_env(apply_preset(Settings(), preset))
        assert all(e.get(k) == v for k, v in fixes.items()), (preset, {k: e.get(k) for k in fixes})
    # A changed setting is no longer the preset.
    s2 = apply_preset(Settings(), "S70")
    assert s2.preset == "S70" and apply_preset(s2, "nope").preset == "Custom"
    assert windows_path(Path("/a/b")) == "Z:\\a\\b"
    s70 = launch_env(apply_preset(Settings(), "S70"))
    assert s70["VICTORY_OUTPUT"] == "2560x1440", s70
    assert launch_env(Settings(upscaler="fsr", fsr4=False))["VICTORY_FSR_VERSION"] == "3"
    import tempfile
    with tempfile.TemporaryDirectory() as d:
        def card(name: str, vendor: str, device: str) -> None:
            (Path(d) / name / "device").mkdir(parents=True)
            (Path(d) / name / "device" / "vendor").write_text(vendor + "\n")
            (Path(d) / name / "device" / "device").write_text(device + "\n")
        assert real(d), "nothing to be read: the setting stands"
        card("card0", "0x1002", "0x13c0")
        card("card0-DP-1", "0x1002", "0x7550")
        assert not real(d), "an older card"
        card("card1", "0x10de", "0x7550")
        assert not real(d), "another maker's"
        card("card2", "0x1002", "0x7590")
        assert real(d)
    can_fsr4 = lambda: False
    older = launch_env(Settings(upscaler="fsr", fsr4=True))
    assert older["VICTORY_FSR_VERSION"] == "3" and "PROTON_FSR4_UPGRADE" not in older, older
    can_fsr4 = lambda: True
    assert "VICTORY_FSR_VERSION" not in launch_env(Settings(upscaler="game"))
    assert s70["VICTORY_FRAME_INTERVAL_MS"] == "16.667", s70
    assert "RT" not in s70 and launch_env(Settings(ray_tracing=True))["RT"] == "1", s70
    # Keyboard and mouse: on unless turned off, kept by presets, no preset's business.
    keys = launch_env(Settings(mouse_sens=1.5, mouse_sens_y=0.8, mouse_aim=0.5, mouse_invert_y=True))
    assert Settings().keyboard_mouse and keys["VICTORY_KBM"] == "1" and keys["VICTORY_MOUSE_SENS"] == "1.5", keys
    assert keys["VICTORY_MOUSE_SENS_Y"] == "0.8" and keys["VICTORY_MOUSE_AIM"] == "0.5", keys
    assert keys["VICTORY_MOUSE_INVERT_Y"] == "1" and keys["VICTORY_KBM_FILE"].endswith("\\keys.txt"), keys
    assert launch_env(Settings(mouse_sens=99))["VICTORY_MOUSE_SENS"] == "5"
    off = launch_env(Settings(keyboard_mouse=False))
    assert off["VICTORY_NATIVE_INPUT"] == "0" and "VICTORY_NATIVE_INPUT" not in keys
    assert off["VICTORY_KBM"] == "0" and not any(k.startswith("VICTORY_MOUSE") for k in off), off
    # The key guide: the layout's name at its changes and F1 unless asked for; nothing without the keys.
    assert keys["VICTORY_KEY_GUIDE"] == "layout" and "VICTORY_KEY_GUIDE" not in off
    assert launch_env(Settings(key_guide="Always on"))["VICTORY_KEY_GUIDE"] == "always"
    assert launch_env(Settings(key_guide="Only with F1"))["VICTORY_KEY_GUIDE"] == "0"
    # (Settings saved with a name that is no more.)
    assert launch_env(Settings(key_guide="F1 only"))["VICTORY_KEY_GUIDE"] == "layout"
    # What a game that ended by itself is told by.
    assert why_it_ended("a\nVALHALLA: no dll\nexit 1") == "no dll"
    stop = "VIctory: unhandled exception 0x80000003 at victory-image.dll+0x1"
    assert "crashed" in why_it_ended("20 fps, 9000 draws/frame\n" + stop)
    assert "three" in why_it_ended("info:  x\none\ntwo\nthree")
    assert private(f"{Path.home()}/x " + str(Path.home()).replace("/", "\\")) == "~/x ~"
    with tempfile.TemporaryDirectory() as d:
        assert game_exe(Path(d)) is None and game_exe(Path(d) / "no") is None
        (Path(d) / "small.exe").write_bytes(b"0")
        assert game_exe(Path(d)) is None, "a helper program"
        with open(Path(d) / "The Title.EXE", "wb") as f:
            f.truncate(5 << 20)
        if not os.environ.get("GAME_EXE"):
            assert game_exe(Path(d)).name == "The Title.EXE"
    # The driver and the card's memory.
    global DRIVER, MESA_PATCH
    kept = DRIVER, MESA_PATCH
    with tempfile.TemporaryDirectory() as d:
        DRIVER, MESA_PATCH = Path(d) / "driver", Path(d) / "mesa.patch"
        MESA_PATCH.write_text("a patch")
        assert not driver_state()[1]
        (DRIVER / "lib").mkdir(parents=True)
        (DRIVER / "lib" / "libvulkan_radeon.so").write_text("x")
        (DRIVER / "valhalla-driver").write_text("commit " + hashlib.sha256(b"a patch").hexdigest()[:16] + "\n")
        assert driver_state() == ("found", True)
        MESA_PATCH.write_text("another patch")
        assert "another version" in driver_state()[0] and not driver_state()[1]

        def memory_of(name: str, vendor: str, total: int, seen: int) -> None:
            at = Path(d) / "drm" / name / "device"
            at.mkdir(parents=True)
            for what, value in (("vendor", vendor), ("mem_info_vram_total", total), ("mem_info_vis_vram_total", seen)):
                (at / what).write_text(f"{value}\n")
        drm = str(Path(d) / "drm")
        assert "AMD cards only" in resizable_bar(drm)[0]
        memory_of("card0", "0x1002", 512 << 20, 512 << 20)
        memory_of("card1", "0x1002", 16 << 30, 256 << 20)
        assert resizable_bar(drm)[0].startswith("off (256 of 16384 MB)") and not resizable_bar(drm)[1]
        (Path(d) / "drm" / "card1" / "device" / "mem_info_vis_vram_total").write_text(f"{16 << 30}\n")
        assert resizable_bar(drm) == ("on", True)
    DRIVER, MESA_PATCH = kept
    assert last_fps_of("x stats: frame fps=39.49 frame_ms=25.32 preparing_ms=2.26 draws=8665.7 dropped=1\n") == "39.5 fps real · 25.3 ms a frame · 8666 draws"
    assert last_fps_of("nothing") is None
    for name in PRESETS:
        assert apply_preset(Settings(key_guide="Always on"), name).key_guide == "Always on"
        assert apply_preset(Settings(mouse_sens=2.0, keyboard_mouse=False), name).mouse_sens == 2.0
        assert not apply_preset(Settings(keyboard_mouse=False), name).keyboard_mouse
    # Every variable any setting sets is read: by the runtime's sources, the
    # launch scripts, or Proton (the FSR 4 upgrade).
    every = Settings(upscaler="fsr", fsr4=True, frame_generation=True, ray_tracing=True,
                     stats_overlay=False)
    names = set(launch_env(every)) | {"NO_HW_LOG"}
    # (VALHALLA_SOURCE: another checkout, for a branch that is not merged yet.)
    tree = Path(os.environ.get("VALHALLA_SOURCE") or BASE.parent)
    sources = [BASE / "run-xmem.sh", BASE / "run-victory.sh"] + list((tree / "crates").rglob("*.rs")) \
        + list((tree / "apps").rglob("*.rs"))
    text = "\n".join(p.read_text(errors="replace") for p in sources if p.exists())
    proton_read = {"FSR4_UPGRADE", "PROTON_FSR4_UPGRADE"}
    if (tree / "crates").exists():  # (a package has no sources)
        unread = sorted(n for n in names - proton_read if n not in text)
        assert not unread, f"set by the launcher, read nowhere: {unread}"
    # Launcher music: off and silent until a file of the user's own is chosen; the start second and
    # the volume as the sliders say; quiet while the game runs; and never in a bug report.
    import tempfile
    assert music_source(Settings()) is None and not Settings().music
    with tempfile.TemporaryDirectory() as d:
        song = Path(d) / "a.ogg"
        song.write_bytes(b"x")
        (Path(d) / "a.txt").write_bytes(b"x")
        on = Settings(music=True, music_file=str(song))
        assert music_source(on) == song
        assert music_source(Settings(music=False, music_file=str(song))) is None
        assert music_source(Settings(music=True, music_file=str(Path(d) / "a.txt"))) is None
        assert music_source(Settings(music=True, music_file=str(Path(d) / "gone.ogg"))) is None
        assert music_wanted(on, game_running=False)
        assert not music_wanted(on, game_running=True)
        assert not music_wanted(Settings(music=True, music_file=str(song), music_muted=True), game_running=False)
        assert "a.ogg" not in report(on) and "music_volume=40" in report(on)
    assert music_start_ms(20, 180_000) == 20_000 and music_start_ms(20, 0) == 20_000
    assert music_start_ms(200, 180_000) == 0 and music_start_ms(-5, 180_000) == 0
    assert music_gain(0) == 0 and music_gain(100) == 1 and abs(music_gain(50) - 0.25) < 1e-9 and music_gain(150) == 1
    assert Settings().music_start == 20
    for name in PRESETS:  # a preset leaves the music alone
        kept_music = apply_preset(Settings(music=True, music_volume=10, music_start=5), name)
        assert kept_music.music and kept_music.music_volume == 10 and kept_music.music_start == 5
    assert clock(20) == "0:20" and clock(125) == "2:05"
    # No frame limit: no wait of ours, and the title told "no limit" (0).
    assert launch_env(Settings(frame_cap="No limit"))["VICTORY_FRAME_INTERVAL_MS"] == "0"
    print("selftest ok")
    return 0


if __name__ == "__main__":
    if "--selftest" in sys.argv:
        sys.exit(selftest())
    if "--dry-run" in sys.argv:
        settings = Settings.load()
        for k, v in sorted(launch_env(settings).items()):
            print(f"{k}={v}")
        print(f"bash {BASE / 'run-xmem.sh'}")
        sys.exit(0)
    sys.exit(run_window())
