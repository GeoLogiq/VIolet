#!/usr/bin/env python3
"""Check that a rebuilt PE ntdll matches Proton's exports and syscall stubs."""

import struct
import sys
from pathlib import Path

STUB_PREFIX = b"\x4c\x8b\xd1\xb8"
STUB_SIZE = 32


def exports(data: bytes) -> dict[str, tuple[int, bytes]]:
    u16 = lambda at: struct.unpack_from("<H", data, at)[0]
    u32 = lambda at: struct.unpack_from("<I", data, at)[0]
    if data[:2] != b"MZ":
        raise ValueError("not a PE file")
    pe = u32(0x3C)
    if data[pe:pe + 4] != b"PE\0\0" or u16(pe + 4) != 0x8664:
        raise ValueError("not an x86-64 PE file")
    optional = pe + 24
    if u16(optional) != 0x20B:
        raise ValueError("not a PE32+ file")
    sections = optional + u16(pe + 20)
    mappings = []
    for i in range(u16(pe + 6)):
        virtual_size, address, raw_size, raw = struct.unpack_from(
            "<IIII", data, sections + i * 40 + 8
        )
        mappings.append((address, max(virtual_size, raw_size), raw, raw_size))

    def offset(rva: int, size: int = 1) -> int:
        for address, length, raw, raw_size in mappings:
            within = rva - address
            if 0 <= within < length and within + size <= raw_size and raw + within + size <= len(data):
                return raw + within
        raise ValueError(f"unmapped PE address {rva:#x}")

    directory = offset(u32(optional + 112), 40)
    base, function_count, name_count, functions_rva, names_rva, ordinals_rva = struct.unpack_from(
        "<IIIIII", data, directory + 16
    )
    functions = offset(functions_rva, function_count * 4)
    names = offset(names_rva, name_count * 4)
    ordinals = offset(ordinals_rva, name_count * 2)
    result = {}
    for i in range(name_count):
        name_at = offset(u32(names + i * 4))
        end = data.find(b"\0", name_at)
        if end == -1:
            raise ValueError("unterminated export name")
        name = data[name_at:end].decode("ascii")
        index = u16(ordinals + i * 2)
        if index >= function_count or name in result:
            raise ValueError(f"invalid export {name}")
        code = b""
        rva = u32(functions + index * 4)
        for address, length, raw, raw_size in mappings:
            within = rva - address
            if 0 <= within < length and within + STUB_SIZE <= raw_size and raw + within + STUB_SIZE <= len(data):
                code = data[raw + within:raw + within + STUB_SIZE]
                break
        result[name] = (base + index, code)
    return result


def compare(original: dict[str, tuple[int, bytes]], rebuilt: dict[str, tuple[int, bytes]]) -> int:
    if {name: item[0] for name, item in original.items()} != {
        name: item[0] for name, item in rebuilt.items()
    }:
        raise ValueError("export names or ordinals differ")
    stubs = {
        name for name, (_, code) in original.items()
        if name.startswith(("Nt", "Zw")) and code.startswith(STUB_PREFIX)
    }
    new_stubs = {
        name for name, (_, code) in rebuilt.items()
        if name.startswith(("Nt", "Zw")) and code.startswith(STUB_PREFIX)
    }
    if not stubs or stubs != new_stubs:
        raise ValueError("syscall stub names differ or are not recognized")
    for name in sorted(stubs):
        if original[name][1] != rebuilt[name][1]:
            raise ValueError(f"syscall stub differs: {name}")
    return len(stubs)


def main() -> int:
    if len(sys.argv) != 3:
        print("usage: check_ntdll_syscalls.py ORIGINAL REBUILT", file=sys.stderr)
        return 2
    try:
        original, rebuilt = (exports(Path(path).read_bytes()) for path in sys.argv[1:])
        count = compare(original, rebuilt)
    except (OSError, ValueError, UnicodeError, struct.error) as error:
        print(f"ntdll compatibility check failed: {error}", file=sys.stderr)
        return 1
    print(f"ntdll compatibility: {len(original)} exports and {count} syscall stubs match")
    return 0


if __name__ == "__main__":
    sys.exit(main())
