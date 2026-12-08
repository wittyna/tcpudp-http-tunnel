"""Run non-overlapping black-box benchmarks; all results are appended as CSV.

Usage: python3 benchmarks/run_suite.py target/release optimized
Run from the project root. Requires the release `examples/perf` benchmark.
"""
import pathlib
import subprocess
import argparse
from run_support import current_binary

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary_dir", type=pathlib.Path)
    parser.add_argument("label")
    args = parser.parse_args()
    binary_dir, label = str(args.binary_dir.resolve()), args.label
    current_binary(args.binary_dir / "tcpudp-http-tunnel")
    profiles = {
        "lan": ["--duration-ms", "1000", "--samples", "300", "--repeats", "3"],
        "wan": ["--rtt-ms", "40", "--bandwidth-mbps", "1000", "--duration-ms", "1500", "--samples", "15", "--repeats", "3"],
        "wan80": ["--rtt-ms", "80", "--bandwidth-mbps", "1000", "--duration-ms", "1500", "--samples", "10", "--repeats", "1", "--modes", "direct,http2,https2", "--workloads", "latency,upload,download,mixed"],
        "slow": ["--rtt-ms", "80", "--bandwidth-mbps", "100", "--duration-ms", "1500", "--samples", "10", "--repeats", "1", "--modes", "direct,http1,http2,https1,https2", "--workloads", "latency,upload,download,mixed"],
        "concurrency32": ["--parallel", "32", "--duration-ms", "1000", "--samples", "100", "--repeats", "3", "--modes", "http2,https2", "--workloads", "parallel,mixed,slowreader"],
    }
    for profile, options in profiles.items():
        output = pathlib.Path(f"benchmarks/results/{label}-{profile}.csv")
        if output.exists():
            print(f"Already exists, skipping: {output}", flush=True)
            continue
        command = ["target/release/examples/perf", "--binary-dir", binary_dir,
                   "--label", label, "--output", str(output), *options]
        print("Running", profile, label, flush=True)
        with output.with_suffix(".log").open("w") as log:
            subprocess.run(command, stdout=log, stderr=log, check=True)


if __name__ == "__main__":
    main()
