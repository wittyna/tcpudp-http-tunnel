"""Shared target paths and static ELF validation for unified releases."""
import struct
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-musl"
BINARY = ROOT / "target" / TARGET / "release" / "tcpudp-http-tunnel"


def verify_elf(data):
    if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01":
        raise SystemExit("Expected a little-endian ELF64 Linux executable")
    if struct.unpack_from("<H", data, 18)[0] != 62:
        raise SystemExit("Expected x86-64 / amd64 machine type")
    offset = struct.unpack_from("<Q", data, 32)[0]
    size, count = struct.unpack_from("<HH", data, 54)
    for i in range(count):
        kind, _, start, _, _, length, _, _ = struct.unpack_from(
            "<IIQQQQQQ", data, offset + i * size
        )
        if kind == 3:
            raise SystemExit("Unexpected dynamic interpreter: binary must be static")
        if kind == 2:
            for position in range(start, start + length, 16):
                tag, _ = struct.unpack_from("<qQ", data, position)
                if tag == 0:
                    break
                if tag == 1:
                    raise SystemExit("Unexpected shared-library dependency")
