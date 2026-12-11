#!/usr/bin/env python3
"""Measure current channels serially; preserve every invocation and its output."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import signal
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]
CHANNELS = [
    ("direct", None, "direct"),
    ("ws", "websocket", "http1"),
    ("wss", "websocket", "https1"),
    ("http1", "http1", "http1"),
    ("https1", "http1", "https1"),
    ("http2", "http2", "http2"),
    ("https2", "http2", "https2"),
    ("webtransport", "webtransport", "https2"),
]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--nginx", type=Path)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    os.chdir(ROOT)
    binaries = [Path("target/release") / p for p in
                ("tcpudp-http-tunnel", "examples/perf", "examples/udp_perf")]
    tracked = subprocess.check_output(["git", "ls-files", "src", "examples", "tests/support", "Cargo.toml", "Cargo.lock"], text=True).splitlines()
    hashes = {str(p): digest(p) for p in binaries}
    env = {
        "source_commit": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
        "platform": platform.platform(),
        "cpu": subprocess.check_output(["sysctl", "-n", "machdep.cpu.brand_string"], text=True).strip(),
        "logical_cpus": os.cpu_count(),
        "memory_bytes": subprocess.check_output(["sysctl", "-n", "hw.memsize"], text=True).strip(),
        "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        "build_command": "cargo build --release --locked --bin tcpudp-http-tunnel --example perf --example udp_perf",
        "binary_sha256": hashes,
        "source_sha256": {p: digest(Path(p)) for p in tracked},
        "workers_per_tunnel_process": 4,
        "load_duration_ms": 3000,
        "tcp_parallel_downloads": 32,
        "tcp_idle_samples_per_size": 200,
        "primary_repeats": 3,
        "nginx": str(args.nginx.resolve()) if args.nginx else None,
    }
    if args.nginx:
        args.nginx = args.nginx.resolve()
        env["nginx_version"] = subprocess.check_output([str(args.nginx), "-V"], stderr=subprocess.STDOUT, text=True)
        env["nginx_sha256"] = digest(args.nginx)
    (out / "environment.json").write_text(json.dumps(env, indent=2) + "\n")
    failures = []

    def run(name, command):
        started = time.time()
        print(f"START {name}", flush=True)
        with (out / f"{name}.log").open("w") as log:
            process = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
            try:
                rc = process.wait(timeout=210)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait()
                rc = 124
        record = {"name": name, "argv": command, "start_epoch": started,
                  "elapsed_seconds": time.time() - started, "exit_code": rc}
        with (out / "commands.jsonl").open("a") as manifest:
            manifest.write(json.dumps(record) + "\n")
        if rc:
            failures.append(name)
        print(f"END {name}: exit={rc} elapsed={record['elapsed_seconds']:.1f}s", flush=True)
        time.sleep(0.25)

    def tcp(channel, scenario, repeat, extra=()):
        name, protocol, mode = channel
        label = f"tcp-{scenario}-{name}-r{repeat}"
        workloads = "latency,upload,download,duplex,mixed,slowreader" if scenario == "local" else "latency,download,mixed"
        cmd = [str(binaries[1]), "--binary-dir", "target/release", "--modes", mode,
               "--output", str(out / f"{label}.csv"), "--label", label,
               "--duration-ms", "3000", "--repeats", "1", "--parallel", "32",
               "--samples", "200", "--workers", "4", "--workloads", workloads]
        if protocol:
            cmd += ["--tunnel-protocol", protocol]
        run(label, cmd + list(extra))

    def udp(channel, scenario, repeat, size=1024, extra=()):
        name = channel[0]
        label = f"udp-{scenario}-{name}-{size}-r{repeat}"
        cmd = [str(binaries[2]), "--binary", str(binaries[0]), "--mode", name,
               "--output", str(out / f"{label}.json"), "--duration-ms", "3000",
               "--size", str(size), "--parallel", "8", "--rate", "20000" if size == 1024 else "1000",
               "--batch-size", "16" if size == 1024 else "1",
               "--drain-ms", "350" if size == 1024 else "2000"]
        run(label, cmd + list(extra))

    for repeat in range(3):
        order = CHANNELS[repeat:] + CHANNELS[:repeat]
        for channel in order:
            tcp(channel, "local", repeat)
        for channel in order:
            udp(channel, "local", repeat)
    for channel in CHANNELS:
        udp(channel, "large", 0, size=8192)
    for channel in CHANNELS[1:]:
        tcp(channel, "reverse", 0, ["--reverse"])
        udp(channel, "reverse", 0, extra=["--reverse"])
    if args.nginx:
        for channel in CHANNELS[1:-1]:
            proxy = ["--nginx", str(args.nginx)]
            tcp(channel, "nginx", 0, proxy)
            udp(channel, "nginx", 0, extra=proxy)
        # Confirm the low-sample, long-stall behavior observed in H2 proxy load.
        for repeat in (1, 2):
            for channel in CHANNELS[5:7]:
                tcp(channel, "nginx", repeat, ["--nginx", str(args.nginx)])
    unchanged = all(digest(Path(p)) == sha for p, sha in hashes.items())
    summary = {"failures": failures, "binaries_unchanged": unchanged}
    (out / "completion.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary), flush=True)
    return 1 if failures or not unchanged else 0


if __name__ == "__main__":
    raise SystemExit(main())
