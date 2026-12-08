"""Preflight helpers for current YAML benchmark runners (no measurements on import)."""
from pathlib import Path
import re
import subprocess


def current_binary(binary):
    """Reject historical executables before creating results or starting listeners."""
    binary = Path(binary).resolve()
    try:
        version = subprocess.check_output([str(binary), "--version"], text=True, timeout=10).strip()
    except (OSError, subprocess.SubprocessError) as error:
        raise SystemExit(f"Cannot inspect benchmark executable {binary}: {error}") from error
    match = re.fullmatch(r"tcpudp-http-tunnel (\d+)\.(\d+)\.(\d+)(?:[-+].*)?", version)
    if not match or tuple(map(int, match.groups())) < (0, 5, 1):
        raise SystemExit(
            f"{binary}: this runner requires tunnel_protocol-configured tcpudp-http-tunnel 0.5.1 or later "
            f"(found {version!r}). Reproduce older measurements with that release's frozen "
            "source snapshot and benchmark driver; do not mix it with the current driver."
        )
    return version
