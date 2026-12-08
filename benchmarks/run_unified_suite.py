"""Release process benchmarks for configuration mode. Run after building perf and tcpudp-http-tunnel.
Usage: python3 benchmarks/run_unified_suite.py /absolute/path/to/nginx
Runs serially: do not compile or run other benchmarks concurrently.
"""
import pathlib
import subprocess
import argparse
from run_support import current_binary
def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("nginx", type=pathlib.Path)
    parser.add_argument("prefix", nargs="?", default="service-current")
    args = parser.parse_args()
    current_binary(pathlib.Path("target/release/tcpudp-http-tunnel"))
    nginx, prefix = str(args.nginx.resolve()), args.prefix
    common = ['--duration-ms', '1000', '--samples', '100', '--repeats', '3']
    profiles = [
        ('unified-lan', ['--modes', 'http1,http2,https1,https2', '--workloads', 'latency,upload,download,duplex,mixed,slowreader']),
        ('unified-nginx-lan', ['--nginx', nginx, '--modes', 'http1,http2,https1,https2', '--workloads', 'latency,upload,download,duplex,mixed,slowreader']),
        ('unified-nginx-wan', ['--nginx', nginx, '--rtt-ms', '40', '--bandwidth-mbps', '1000', '--duration-ms', '1500', '--samples', '15', '--modes', 'http1,http2,https1,https2', '--workloads', 'latency,upload,download,duplex,mixed']),
        ('unified-reverse-lan', ['--reverse', '--modes', 'http2,https2', '--workloads', 'latency,upload,download,duplex,mixed,slowreader']),
        ('unified-reverse-nginx-wan', ['--reverse', '--nginx', nginx, '--rtt-ms', '40', '--bandwidth-mbps', '1000', '--duration-ms', '1500', '--samples', '15', '--modes', 'http2,https2', '--workloads', 'latency,upload,download,duplex,mixed']),
    ]
    for label, options in profiles:
        label = label.replace("unified-", prefix + "-", 1)
        output = pathlib.Path(f'benchmarks/results/{label}.csv')
        if output.exists():
            raise SystemExit(f'Refusing to overwrite existing measurements: {output}')
        base = common.copy()
        for option in ['--duration-ms', '--samples']:
            if option in options:
                index = base.index(option)
                del base[index:index+2]
        print(f'Running {label}', flush=True)
        with output.with_suffix('.log').open('w') as log:
            subprocess.run(['target/release/examples/perf', '--output', str(output), '--label', label, *base, *options], stdout=log, stderr=log, check=True)
        print(f'Completed {label}', flush=True)


if __name__ == "__main__":
    main()
