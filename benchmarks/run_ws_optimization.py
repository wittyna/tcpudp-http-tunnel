"""Alternate baseline/candidate YAML binaries (0.5.1+) under identical load; preserve binary hashes and raw CSVs."""
import argparse
from datetime import datetime
import hashlib
import json
from pathlib import Path
import subprocess
from zoneinfo import ZoneInfo
from run_support import current_binary

ROOT = Path(__file__).resolve().parents[1]
SCENARIOS = {
    "ws-lan": ("websocket", False, 0),
    "ws-wan40": ("websocket", False, 40),
    "ws-reverse-lan": ("websocket", True, 0),
    "http-lan": ("http2", False, 0),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", type=Path, required=True, help="Directory containing the baseline YAML executable (0.5.1+)")
    parser.add_argument("--after", type=Path, default=ROOT / "target/release")
    parser.add_argument("--nginx", type=Path, default=ROOT / "benchmarks/tools/nginx-1.28.0/objs/nginx")
    parser.add_argument("--prefix", default="ws-opt-final")
    parser.add_argument("--websocket-mode", choices=("websocket", "auto"), default="websocket",
                        help="Use auto to include capability selection in the WS regression runs")
    args = parser.parse_args()
    output = ROOT / "benchmarks/results"
    if list(output.glob(args.prefix + "-*")):
        raise SystemExit("Output already exists; use a new --prefix")
    binaries = {"before": args.before.resolve(), "after": args.after.resolve()}
    for directory in binaries.values():
        current_binary(directory / "tcpudp-http-tunnel")
    scenarios = {name: (args.websocket_mode if tunnel_protocol == "websocket" else tunnel_protocol, reverse, rtt)
                 for name, (tunnel_protocol, reverse, rtt) in SCENARIOS.items()}
    manifest = {
        "date": datetime.now(ZoneInfo("Asia/Shanghai")).isoformat(),
        "duration_ms": 3000, "repeats": 3, "scenarios": scenarios, "runs": [],
        "binaries": {name: {
            "directory": str(directory),
            "version": subprocess.check_output([str(directory / "tcpudp-http-tunnel"), "--version"], text=True).strip(),
            "sha256": hashlib.sha256((directory / "tcpudp-http-tunnel").read_bytes()).hexdigest(),
        } for name, directory in binaries.items()},
    }
    metadata = output / f"{args.prefix}-manifest.json"
    metadata.write_text(json.dumps(manifest, indent=2) + "\n")
    for scenario, (tunnel_protocol, reverse, rtt) in scenarios.items():
        for repeat in range(3):
            order = ("before", "after") if repeat % 2 == 0 else ("after", "before")
            for variant in order:
                path = output / f"{args.prefix}-{scenario}-{variant}-{repeat}.csv"
                command = [str(ROOT / "target/release/examples/perf"),
                           "--binary-dir", str(binaries[variant]), "--tunnel-protocol", tunnel_protocol,
                           "--nginx", str(args.nginx.resolve()), "--modes", "https2",
                           "--workloads", "latency,upload,download,duplex,mixed" + (",slowreader" if rtt == 0 else ""),
                           "--duration-ms", "3000", "--samples", "20" if rtt else "150",
                           "--repeats", "1", "--label", path.stem, "--output", str(path)]
                if rtt:
                    command += ["--rtt-ms", str(rtt), "--bandwidth-mbps", "1000"]
                if reverse:
                    command += ["--reverse"]
                print(f"Running {scenario}: {variant}, round {repeat + 1}/3", flush=True)
                with path.with_suffix(".log").open("w") as log:
                    log.write("Command: " + " ".join(command) + "\n")
                    log.flush()
                    subprocess.run(command, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT, check=True)
                manifest["runs"].append({"scenario": scenario, "variant": variant, "round": repeat,
                                          "csv": path.name, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
                metadata.write_text(json.dumps(manifest, indent=2) + "\n")
    print("PASS: all 24 runs completed", flush=True)


if __name__ == "__main__":
    main()
