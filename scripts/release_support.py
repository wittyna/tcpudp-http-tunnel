"""Shared binary paths and executable format validation for unified releases."""
import struct
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-musl"
BINARY = ROOT / "target" / TARGET / "release" / "tcpudp-http-tunnel"
PLATFORMS = ('linux-amd64', 'linux-arm64', 'macos-arm64', 'windows-amd64')
TARGETS = {
    'linux-amd64': TARGET,
    'linux-arm64': 'aarch64-unknown-linux-musl',
    'macos-arm64': 'aarch64-apple-darwin',
    'windows-amd64': 'x86_64-pc-windows-msvc',
}


def binary_path(platform_name):
    if platform_name.startswith('linux-'):
        return ROOT / 'target' / TARGETS[platform_name] / 'release/tcpudp-http-tunnel'
    return ROOT / 'target/release' / ('tcpudp-http-tunnel.exe' if platform_name == 'windows-amd64' else 'tcpudp-http-tunnel')


def verify_executable(data, platform_name):
    if platform_name.startswith('linux-'):
        verify_elf(data, platform_name)
    elif platform_name == 'macos-arm64':
        if len(data) < 32 or data[:4] != b'\xcf\xfa\xed\xfe' or struct.unpack_from('<I', data, 4)[0] != 0x0100000C:
            raise SystemExit('Expected a Mach-O 64-bit ARM64 executable')
    elif platform_name == 'windows-amd64':
        if len(data) < 64 or data[:2] != b'MZ':
            raise SystemExit('Expected a PE32+ Windows executable')
        offset = struct.unpack_from('<I', data, 60)[0]
        if (offset + 26 > len(data) or data[offset:offset + 4] != b'PE\0\0'
                or struct.unpack_from('<H', data, offset + 4)[0] != 0x8664
                or struct.unpack_from('<H', data, offset + 24)[0] != 0x20B):
            raise SystemExit('Expected an AMD64 PE32+ Windows executable')
    else:
        raise SystemExit(f'Unsupported release platform: {platform_name}')


def verify_elf(data, platform_name='linux-amd64'):
    if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01":
        raise SystemExit("Expected a little-endian ELF64 Linux executable")
    machine = {'linux-amd64': 62, 'linux-arm64': 183}[platform_name]
    if struct.unpack_from("<H", data, 18)[0] != machine:
        raise SystemExit(f"Unexpected ELF machine type for {platform_name}")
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
