"""Fixed exploratory fairness comparison; keep pilots separate from release measurements."""
import argparse
from datetime import datetime
import hashlib
import json
from pathlib import Path
import subprocess
from zoneinfo import ZoneInfo
from run_support import current_binary

ROOT = Path(__file__).resolve().parents[1]


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before', type=Path, required=True)
    parser.add_argument('--after', type=Path, default=ROOT / 'target/release')
    parser.add_argument('--prefix', required=True)
    args = parser.parse_args()
    output = ROOT / 'benchmarks/pilots'
    assert not list(output.glob(args.prefix + '-*')), 'Output exists; choose a new prefix'
    directories = {'before': args.before.resolve(), 'after': args.after.resolve()}
    for directory in directories.values():
        current_binary(directory / "tcpudp-http-tunnel")
    driver = ROOT / 'target/release/examples/perf'
    nginx = ROOT / 'benchmarks/tools/nginx-1.28.0/objs/nginx'
    manifest = {'date': datetime.now(ZoneInfo('Asia/Shanghai')).isoformat(), 'duration_ms': 3000,
        'scenarios': ['direct-wss', 'nginx-wss'], 'runs': [], 'driver_sha256': sha(driver),
        'candidate_wire_sha256': sha(ROOT / 'src/wire.rs'), 'nginx_sha256': sha(nginx),
        'candidate_sources': {str(p.relative_to(ROOT)): sha(p) for p in (ROOT / 'src').rglob('*.rs')},
        'binaries': {v: {'directory': str(p), 'sha256': sha(p / 'tcpudp-http-tunnel')}
                     for v, p in directories.items()}}
    path = output / f'{args.prefix}-manifest.json'

    def save():
        path.write_text(json.dumps(manifest, indent=2) + '\n')

    save()
    for scenario in manifest['scenarios']:
        for repeat in range(3):
            for variant in (('before', 'after') if repeat % 2 == 0 else ('after', 'before')):
                csv = output / f'{args.prefix}-{scenario}-{variant}-{repeat}.csv'
                log = csv.with_suffix('.log')
                cmd = [str(driver), '--binary-dir', str(directories[variant]),
                    '--tunnel-protocol', 'auto', '--modes', 'https2', '--duration-ms', '3000',
                    '--workloads', 'latency,duplex,mixed', '--samples', '150',
                    '--repeats', '1', '--label', csv.stem, '--output', str(csv)]
                if scenario == 'nginx-wss':
                    cmd += ['--nginx', str(nginx)]
                print(f'{scenario} {variant} round {repeat + 1}/3', flush=True)
                with log.open('w') as handle:
                    handle.write('Command: ' + ' '.join(cmd) + '\n'); handle.flush()
                    subprocess.run(cmd, cwd=ROOT, stdout=handle, stderr=subprocess.STDOUT, check=True)
                manifest['runs'].append({'scenario': scenario, 'round': repeat, 'variant': variant,
                    'csv': csv.name, 'sha256': sha(csv), 'log': log.name, 'log_sha256': sha(log)})
                save()
    print('PASS: all 12 pilot runs completed', flush=True)


if __name__ == '__main__':
    main()
