"""Compare WSS and HTTP/2 through two Nginx hops, one workload at a time."""
import argparse
from pathlib import Path
import subprocess
from run_support import current_binary

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("nginx", type=Path)
    parser.add_argument("--prefix", default="ws-current")
    args = parser.parse_args()
    current_binary(ROOT / "target/release/tcpudp-http-tunnel")
    groups = [(network, tunnel_protocol) for network in ("lan", "wan40") for tunnel_protocol in ("websocket", "http2")]
    outputs = [ROOT / "benchmarks/results" / f"{args.prefix}-{network}-{tunnel_protocol}.csv"
               for network, tunnel_protocol in groups]
    for output in outputs:
        if output.exists() or output.with_suffix(".log").exists():
            raise SystemExit(f"Refusing to overwrite {output}; use a different --prefix")
    for (network, tunnel_protocol), output in zip(groups, outputs):
        output.parent.mkdir(parents=True, exist_ok=True)
        workloads = "latency,upload,download,duplex,mixed"
        if network == "lan":
            workloads += ",slowreader"
        command = [str(ROOT / "target/release/examples/perf"),
                   "--tunnel-protocol", tunnel_protocol, "--nginx", str(args.nginx.resolve()),
                   "--modes", "https2", "--workloads", workloads,
                   "--duration-ms", "1500", "--samples", "100" if network == "lan" else "20",
                   "--repeats", "3", "--label", output.stem, "--output", str(output)]
        if network == "wan40":
            command += ["--rtt-ms", "40", "--bandwidth-mbps", "1000"]
        print(f"Running {output.stem}", flush=True)
        with output.with_suffix(".log").open("w") as log:
            log.write("Command: " + " ".join(command) + "\n")
            log.flush()
            subprocess.run(command, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT, check=True)
        print(f"PASS: {output.name}", flush=True)


if __name__ == "__main__":
    main()
