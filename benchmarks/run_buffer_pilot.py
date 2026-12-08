"""Compare forwarding/proxy buffers using one current YAML executable."""
import argparse
import csv
from datetime import datetime
import hashlib
import json
from pathlib import Path
import subprocess
from zoneinfo import ZoneInfo
from run_support import current_binary

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'benchmarks/pilots'


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--prefix', required=True)
    parser.add_argument('--binary-dir', type=Path, default=ROOT / 'target/release')
    args = parser.parse_args()
    assert not list(OUT.glob(args.prefix + '-*')), 'Existing pilot results must be preserved'
    binary = args.binary_dir.resolve()
    current_binary(binary / 'tcpudp-http-tunnel')
    perf = ROOT / 'target/release/examples/perf'
    nginx = ROOT / 'benchmarks/tools/nginx-1.28.0/objs/nginx'
    cases = {'baseline': [], 'tcp16k': ['--buffer-size', '16384'],
             'proxy64k': ['--nginx-buffer-size', '65536'],
             'both': ['--buffer-size', '16384', '--nginx-buffer-size', '65536']}
    manifest = {'date': datetime.now(ZoneInfo('Asia/Shanghai')).isoformat(), 'cases': cases,
        'driver_sha256': sha(perf), 'binary_sha256': sha(binary / 'tcpudp-http-tunnel'),
        'nginx_sha256': sha(nginx), 'runs': [], 'duration_ms': 3000}
    path = OUT / f'{args.prefix}-manifest.json'
    path.write_text(json.dumps(manifest, indent=2) + '\n')
    orders = [list(cases), list(reversed(cases)), ['tcp16k', 'proxy64k', 'baseline', 'both']]
    for repeat, order in enumerate(orders):
        for case in order:
            output = OUT / f'{args.prefix}-{case}-{repeat}.csv'
            log = output.with_suffix('.log')
            cmd = [str(perf), '--binary-dir', str(binary), '--tunnel-protocol', 'auto',
                '--nginx', str(nginx), '--modes', 'https2', '--duration-ms', '3000',
                '--workloads', 'latency,duplex,mixed', '--samples', '150', '--repeats', '1',
                '--label', output.stem, '--output', str(output), *cases[case]]
            print(f'{case} round {repeat + 1}/3', flush=True)
            with log.open('w') as handle:
                handle.write('Command: ' + ' '.join(cmd) + '\n'); handle.flush()
                subprocess.run(cmd, cwd=ROOT, stdout=handle, stderr=subprocess.STDOUT, check=True)
            assert len(list(csv.DictReader(output.open()))) == 6
            manifest['runs'].append({'case': case, 'round': repeat, 'csv': output.name,
                                    'sha256': sha(output), 'log': log.name, 'log_sha256': sha(log)})
            path.write_text(json.dumps(manifest, indent=2) + '\n')
    print('PASS: all 12 buffer pilot runs completed', flush=True)


if __name__ == '__main__':
    main()
