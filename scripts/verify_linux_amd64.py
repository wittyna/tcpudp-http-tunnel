"""Validate the static Linux amd64 build in an isolated Docker container."""
import argparse
from datetime import datetime
import hashlib
import subprocess
from zoneinfo import ZoneInfo

from release_support import BINARY, ROOT, TARGET, verify_elf


def test_binary(prefix, marker):
    candidates = []
    for path in (ROOT / "target" / TARGET / "release/deps").glob(prefix + "-*"):
        if path.is_file() and path.suffix == "":
            data = path.read_bytes()
            if data.startswith(b"\x7fELF") and marker in data:
                candidates.append(path)
    if not candidates:
        raise SystemExit(f"Build the current {prefix} tests for {TARGET} first")
    return "/work/" + str(max(candidates, key=lambda p: p.stat().st_mtime).relative_to(ROOT))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="m.daocloud.io/docker.io/library/alpine:3.22")
    args = parser.parse_args()
    verify_elf(BINARY.read_bytes())
    base = ["docker", "run", "--rm", "--platform", "linux/amd64", "--network", "none",
            "--sysctl", "net.ipv6.conf.all.disable_ipv6=0", "--sysctl", "net.ipv6.conf.lo.disable_ipv6=0",
            "-e", "TCPUDP_HTTP_TUNNEL_TEST_BINARY=/work/target/x86_64-unknown-linux-musl/release/tcpudp-http-tunnel",
            "--user", "65534:65534", "--read-only", "--tmpfs", "/tmp:rw",
            "-v", f"{ROOT}:/work:ro", "-w", "/work", args.image]
    shell = r'''set -eu
export NO_COLOR=1
binary=/work/target/x86_64-unknown-linux-musl/release/tcpudp-http-tunnel
"$binary" --version
key=$("$binary" --generate-key)
[ "${#key}" -eq 64 ]
case "$key" in *[!0-9a-f]*) exit 1;; esac
for mode in server client; do
    sed "s/REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES/$key/" "/work/deploy/nbfeyy/$mode.yml" > "/tmp/$mode.yml"
    "$binary" --config "/tmp/$mode.yml" --check
    sed "s/REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES/$key/" "/work/config/udp-$mode.yml" > "/tmp/udp-$mode.yml"
    "$binary" --config "/tmp/udp-$mode.yml" --check
done
if "$binary" --config /work/deploy/nbfeyy/server.yml --check > /tmp/invalid.log 2>&1; then
    echo 'ERROR: example placeholder key was accepted'
    exit 1
fi
grep -q 'replace the example auth_key' /tmp/invalid.log
for attempt in 1 2 3; do
    "$binary" --config /tmp/server.yml > /tmp/server.log 2>&1 &
    server_pid=$!
    trap 'kill -TERM "$server_pid" 2>/dev/null || true' EXIT
    sleep 1
    kill -0 "$server_pid"
    kill -TERM "$server_pid"
    status=0
    wait "$server_pid" || status=$?
    cat /tmp/server.log
    [ "$status" -eq 0 ] || exit "$status"
    trap - EXIT
done
echo 'PASS: CLI version, key generation, both profile configs validated, placeholder rejection, server startup and SIGTERM shutdown (3 runs)'
'''
    commands = [
        ("CLI smoke test", ["sh", "-c", shell]),
        ("Library tests", [test_binary("tcpudp_http_tunnel", b"requested_shutdown_succeeds_when_worker_has_already_stopped"), "--test-threads=1"]),
        ("UDP regression tests", [test_binary("udp", b"udp_all_transports_boundaries_sources_and_reverse"), "--test-threads=1"]),
        ("HTTP transport regression tests", [test_binary("tunnel", b"protocol_matrix_and_bidirectional_binary_data"), "--test-threads=1"]),
        ("Service YAML/reload tests", [test_binary("service", b"one_process_runs_multiple_tcp_udp_pairs_over_ws_h1_h2"), "--test-threads=1"]),
        ("Runtime regression tests", [test_binary("runtime", b"websocket_multiport_and_explicit_ws_wss_urls"), "--test-threads=1", "--skip", "nginx_idle_heartbeats_halfclose_and_restart"]),
    ]
    date = datetime.now(ZoneInfo("Asia/Shanghai")).date()
    image_id = subprocess.check_output(["docker", "image", "inspect", "--format", "{{.Id}}", args.image], text=True).strip()
    parts = [f"Linux amd64 release validation — {date} (Asia/Shanghai)\n"
             f"Binary SHA-256: {hashlib.sha256(BINARY.read_bytes()).hexdigest()}\n"
             f"Target: {TARGET}\nToolchain: rustc 1.95.0; cargo-zigbuild 0.24.1; Zig 0.14.1\n"
             "ELF inspection: ELF64 little-endian x86-64, static, stripped; no PT_INTERP or DT_NEEDED\n"
             "Execution: Docker Desktop Linux VM on macOS ARM64, amd64 emulation\n"
             f"Container image: {image_id}\n"
             "Tests used unprivileged UID 65534, read-only filesystem, temporary /tmp and isolated loopback networking with IPv6 loopback enabled.\n"]
    for title, command in commands:
        print(title, flush=True)
        result = subprocess.run(base + command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True, timeout=180)
        print(result.stdout, flush=True)
        result.check_returncode()
        parts.append(title + ":\n" + result.stdout)
    parts.append("Coverage includes YAML-only configuration, multiple simultaneous server/client instances, transactional reload rejection, same-port reload, isolated long-lived connections, SIGHUP certificate rotation, WebSocket, WS/WSS URLs, automatic HTTP fallback, authentication, "
                 "forward/reverse TCP/UDP routes, UDP empty/max datagrams, IPv6, bounded queues, loss, idle reclamation, multiport binary transfer, half-close, limits, reconnect and orderly shutdown.\n"
                 "Real Nginx tests and performance measurements ran separately on macOS ARM64. "
                 "No native amd64 hardware performance measurement or systemd boot test was performed.\n")
    (ROOT / "target/linux-amd64-verification.txt").write_text("\n".join(parts))


if __name__ == "__main__":
    main()
