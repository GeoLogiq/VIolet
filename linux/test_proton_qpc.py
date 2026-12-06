"""Tests for the optional Proton QPC copy and its Wine ABI check."""

import hashlib
import os
import re
import runpy
import shutil
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
CHECKER = runpy.run_path(str(HERE / "check_ntdll_syscalls.py"))


def write(path: Path, data: bytes = b"x") -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def fake_pe() -> bytes:
    data = bytearray(0x700)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 0x80)
    data[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<HH", data, 0x84, 0x8664, 1)
    struct.pack_into("<H", data, 0x94, 0xF0)
    struct.pack_into("<H", data, 0x98, 0x20B)
    struct.pack_into("<I", data, 0x98 + 112, 0x1100)
    struct.pack_into("<IIII", data, 0x188 + 8, 0x500, 0x1000, 0x500, 0x200)
    struct.pack_into("<IIIIII", data, 0x300 + 16, 1, 1, 1, 0x1140, 0x1148, 0x1150)
    struct.pack_into("<I", data, 0x340, 0x1200)
    struct.pack_into("<I", data, 0x348, 0x1160)
    struct.pack_into("<H", data, 0x350, 0)
    data[0x360:0x36A] = b"NtExample\0"
    data[0x400:0x404] = b"\x4c\x8b\xd1\xb8"
    return bytes(data)


class NtdllCompatibilityTest(unittest.TestCase):
    def test_matching_export_and_syscall_stub(self):
        found = CHECKER["exports"](fake_pe())
        self.assertEqual(CHECKER["compare"](found, found), 1)

    def test_rejects_changed_syscall_and_export_ordinal(self):
        original = CHECKER["exports"](fake_pe())
        changed = bytearray(fake_pe())
        changed[0x404] = 9
        with self.assertRaisesRegex(ValueError, "syscall stub differs"):
            CHECKER["compare"](original, CHECKER["exports"](changed))
        changed = bytearray(fake_pe())
        struct.pack_into("<I", changed, 0x310, 2)
        with self.assertRaisesRegex(ValueError, "ordinals differ"):
            CHECKER["compare"](original, CHECKER["exports"](changed))

    def test_rejects_unrecognized_or_invalid_dll(self):
        with self.assertRaises(ValueError):
            CHECKER["exports"](b"not a PE")
        with self.assertRaisesRegex(ValueError, "not recognized"):
            CHECKER["compare"]({"NtExample": (1, b"other")}, {"NtExample": (1, b"other")})


class ProtonQpcTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.here = self.root / "linux"
        self.here.mkdir()
        (self.root / ".victory-root").touch()
        shutil.copy2(HERE / "run-victory.sh", self.here / "run-victory.sh")
        shutil.copy2(HERE / "setup-proton-qpc.sh", self.here / "setup-proton-qpc.sh")
        self.store = self.root / "store"
        self.output = self.root / "used-prefix"
        self.exe = self.root / "victory.exe"
        self.exe.touch()
        self.env = os.environ.copy()
        for key in ("PROTON", "PROTON_QPC", "PREFIX", "PATCHED", "WINEPREFIX", "WINEDLLOVERRIDES"):
            self.env.pop(key, None)
        self.env.update(VALHALLA_HOME=str(self.store), VICTORY_EXE=str(self.exe), QPC_TEST_PREFIX=str(self.output))

    def proton(self, name: str, qpc: bool = False) -> Path:
        proton = self.here / name
        wine = proton / "files/bin/wine"
        write(wine, b'#!/bin/sh\nprintf "%s\\n" "$WINEPREFIX" > "$QPC_TEST_PREFIX"\n')
        wine.chmod(0o755)
        server = proton / "files/bin/wineserver"
        write(server)
        server.chmod(0o755)
        write(proton / "files/lib/wine/x86_64-unix/ntdll.so", b"unix")
        write(proton / "files/lib/wine/x86_64-windows/ntdll.dll", b"qpc" if qpc else b"original")
        write(proton / "version", b"1 experimental-11.0-20261203b-x86_64\n")
        write(proton / "valhalla-patched", b"normal-patches\n")
        if qpc:
            dll_sha = hashlib.sha256(b"qpc").hexdigest()
            write(proton / "valhalla-qpc", f"experimental-build\nbase\npatch\n{dll_sha}\n".encode())
        return proton

    def prefix(self, folder: Path, dll: bytes) -> None:
        write(folder / "pfx/system.reg")
        write(folder / "pfx/drive_c/windows/system32/d3d12core.dll")
        write(folder / "pfx/drive_c/windows/system32/ntdll.dll", dll)

    def run_launcher(self, **overrides):
        return subprocess.run(
            ["bash", str(self.here / "run-victory.sh"), "config"],
            env=self.env | overrides,
            text=True,
            capture_output=True,
        )

    def test_qpc_copy_uses_its_own_versioned_prefix(self):
        qpc = self.proton("proton-patched-qpc", qpc=True)
        marker = (qpc / "valhalla-qpc").read_bytes()
        prefix = self.store / ("proton-prefix-qpc-" + hashlib.sha256(marker).hexdigest()[:16])
        self.prefix(prefix, b"qpc")
        result = self.run_launcher(PROTON_QPC="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_text().strip(), str(prefix / "pfx"))

        marker = f"another-build\nbase\npatch\n{hashlib.sha256(b'qpc').hexdigest()}\n".encode()
        write(qpc / "valhalla-qpc", marker)
        prefix = self.store / ("proton-prefix-qpc-" + hashlib.sha256(marker).hexdigest()[:16])
        self.prefix(prefix, b"qpc")
        result = self.run_launcher(PROTON_QPC="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_text().strip(), str(prefix / "pfx"))

    def test_default_and_explicit_proton_do_not_select_qpc(self):
        base = self.proton("proton-patched")
        self.proton("proton-patched-qpc", qpc=True)
        prefix = self.store / "proton-prefix-exp"
        self.prefix(prefix, b"original")
        for overrides in ({}, {"PROTON_QPC": "1", "PROTON": str(base)}):
            result = self.run_launcher(**overrides)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.output.read_text().strip(), str(prefix / "pfx"))

    def test_missing_copy_and_incompatible_explicit_prefix_fail(self):
        result = self.run_launcher(PROTON_QPC="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("setup-proton-qpc.sh", result.stderr)
        qpc = self.proton("proton-patched-qpc", qpc=True)
        (qpc / "valhalla-qpc").unlink()
        result = self.run_launcher(PROTON=str(qpc))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("QPC Proton is incomplete", result.stderr)
        self.proton("proton-patched-qpc", qpc=True)
        prefix = self.root / "existing-prefix"
        self.prefix(prefix, b"original")
        result = self.run_launcher(PROTON_QPC="1", PREFIX=str(prefix))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("matching ntdll.dll", result.stderr)
        self.assertEqual((prefix / "pfx/drive_c/windows/system32/ntdll.dll").read_bytes(), b"original")
        self.assertFalse((prefix / "valhalla-proton").exists())

    def test_changed_qpc_dll_is_rejected(self):
        qpc = self.proton("proton-patched-qpc", qpc=True)
        write(qpc / "files/lib/wine/x86_64-windows/ntdll.dll", b"damaged")
        result = self.run_launcher(PROTON_QPC="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("damaged or changed", result.stderr)
        self.assertFalse(self.output.exists())

    def test_setup_check_detects_stale_or_damaged_copy(self):
        base = self.proton("proton-patched")
        script = self.here / "setup-proton-qpc.sh"
        command = ["bash", str(script), "--check"]
        result = subprocess.run(command, env=self.env, text=True, capture_output=True, check=True)
        self.assertIn("to do", result.stdout)
        qpc = self.proton("proton-patched-qpc", qpc=True)
        source = script.read_text()
        patch_sha = re.search(r"^PATCH_SHA=([0-9a-f]{64})$", source, re.MULTILINE).group(1)
        paths = ("files/bin/wineserver", "files/lib/wine/x86_64-unix/ntdll.so",
                 "files/lib/wine/x86_64-windows/ntdll.dll")
        hashes = "".join(hashlib.sha256((base / p).read_bytes()).hexdigest() + "\n" for p in paths)
        identity = hashlib.sha256((base / "version").read_bytes() + (base / "valhalla-patched").read_bytes()
                                  + hashes.encode()).hexdigest()
        patched_sha = hashlib.sha256((qpc / paths[2]).read_bytes()).hexdigest()
        marker = "\n".join(((base / "version").read_text().strip(), identity, patch_sha, patched_sha)) + "\n"
        write(qpc / "valhalla-qpc", marker.encode())
        result = subprocess.run(command, env=self.env, text=True, capture_output=True, check=True)
        self.assertIn("current", result.stdout)
        write(qpc / paths[2], b"damaged")
        result = subprocess.run(command, env=self.env, text=True, capture_output=True, check=True)
        self.assertIn("to do", result.stdout)
        write(qpc / paths[2], b"qpc")
        write(base / paths[1], b"new-unix")
        result = subprocess.run(command, env=self.env, text=True, capture_output=True, check=True)
        self.assertIn("to do", result.stdout)

    def test_launcher_reports_the_selected_copy(self):
        launcher = runpy.run_path(str(HERE / "launcher/valhalla.py"))
        globals_ = launcher["proton_dir"].__globals__
        with patch.dict(globals_, {"BASE": self.here}), patch.dict(os.environ, {"PROTON_QPC": "1"}, clear=True):
            self.assertIsNone(launcher["proton_dir"]())
            qpc = self.proton("proton-patched-qpc", qpc=True)
            self.assertEqual(launcher["proton_dir"](), qpc)
            base = self.proton("proton-patched")
            os.environ["PROTON"] = str(base)
            self.assertEqual(launcher["proton_dir"](), base)


if __name__ == "__main__":
    unittest.main()
