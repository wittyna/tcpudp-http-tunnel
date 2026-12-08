"""Run one fixed three-round WSS LAN throughput diagnostic and preserve every result."""
import argparse
from datetime import datetime
import hashlib
import json
from pathlib import Path
import subprocess
from zoneinfo import ZoneInfo
from run_support import current_binary

ROOT = Path(__file__).resolve().parents[1]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before', type=Path, required=True)
    parser.add_argument('--after', type=Path, default=ROOT / 'target/release')
    parser.add_argument('--prefix', required=True)
    parser.add_argument('--workload', choices=('upload', 'download', 'duplex'), required=True)
    parser.add_argument('--duration-ms', type=int, default=10000)
    args = parser.parse_args()
    assert args.duration_ms > 0
    output = ROOT / 'benchmarks/results'
    assert not list(output.glob(args.prefix + '-*')), 'Output exists; use a new prefix'
    directories = {'before': args.before.resolve(), 'after': args.after.resolve()}
    for directory in directories.values():
        current_binary(directory / "tcpudp-http-tunnel")
    perf = ROOT / 'target/release/examples/perf'
    nginx = ROOT / 'benchmarks/tools/nginx-1.28.0/objs/nginx'
    manifest = {'date': datetime.now(ZoneInfo('Asia/Shanghai')).isoformat(),
        'duration_ms': args.duration_ms, 'workload': args.workload, 'repeats': 3,
        'scenario': 'ws-lan', 'tunnel_protocol': 'auto', 'runs': [],
        'driver_sha256': digest(perf), 'nginx_sha256': digest(nginx),
        'binaries': {v: {'directory': str(p), 'sha256': digest(p / 'tcpudp-http-tunnel'),
                        'version': subprocess.check_output([str(p / 'tcpudp-http-tunnel'), '--version'], text=True).strip()}
                     for v, p in directories.items()}}
    metadata = output / f'{args.prefix}-manifest.json'

    def save():
        metadata.write_text(json.dumps(manifest, indent=2) + '\n')

    save()
    for repeat in range(3):
        for variant in (('before', 'after') if repeat % 2 == 0 else ('after', 'before')):
            path = output / f'{args.prefix}-{variant}-{repeat}.csv'
            command = [str(perf), '--binary-dir', str(directories[variant]),
                '--tunnel-protocol', 'auto', '--nginx', str(nginx), '--modes', 'https2',
                '--workloads', args.workload, '--duration-ms', str(args.duration_ms),
                '--repeats', '1', '--label', path.stem, '--output', str(path)]
            print(f'{args.workload} {args.duration_ms} ms: {variant}, round {repeat + 1}/3', flush=True)
            log_path = path.with_suffix('.log')
            with log_path.open('w') as log:
                log.write('Command: ' + ' '.join(command) + '\n'); log.flush()
                subprocess.run(command, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT, check=True)
            manifest['runs'].append({'variant': variant, 'round': repeat, 'csv': path.name,
                                    'sha256': digest(path), 'log': log_path.name, 'log_sha256': digest(log_path)})
            save()
    print('PASS: all 6 diagnostic runs completed', flush=True)


if __name__ == '__main__':
    main()
