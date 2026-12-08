"""Paired UDP CLI measurements with immutable binaries and retained raw evidence."""
import argparse
import hashlib
import json
import platform
import subprocess
from datetime import datetime
from pathlib import Path
from zoneinfo import ZoneInfo
from run_support import current_binary

ROOT = Path(__file__).resolve().parents[1]


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--prefix', required=True)
    p.add_argument('--before', type=Path, required=True, help='Baseline YAML executable (0.5.1+)')
    p.add_argument('--after', type=Path, default=ROOT / 'target/release/tcpudp-http-tunnel')
    p.add_argument('--rounds', type=int, default=3)
    p.add_argument('--duration-ms', type=int, default=2000)
    p.add_argument('--extended', action='store_true')
    p.add_argument('--scenarios', nargs='+', help='Restrict follow-up measurements to these scenario names')
    a = p.parse_args()
    out = ROOT / 'benchmarks/pilots'
    assert not list(out.glob(a.prefix + '-*')), 'Choose an unused prefix'
    driver = ROOT / 'target/release/examples/udp_perf'
    nginx = ROOT / 'benchmarks/tools/nginx-1.28.0/objs/nginx'
    bins = {'before': a.before.resolve(), 'after': a.after.resolve()}
    for binary in bins.values():
        current_binary(binary)
    assert a.rounds > 0 and a.duration_ms > 0, 'Rounds and duration must be positive'
    scenarios = [('direct-low', 'wss', 1200, 1, 10000, False, False),
                 ('direct-load', 'wss', 1200, 8, 80000, False, False),
                 ('nginx-low', 'wss', 1200, 1, 10000, True, False),
                 ('nginx-load', 'wss', 1200, 8, 80000, True, False)]
    if a.extended:
        scenarios += [('small-load', 'wss', 64, 8, 80000, False, False),
                      ('http2-load', 'https2', 1200, 8, 80000, False, False),
                      ('http1-low', 'https1', 1200, 1, 10000, True, False),
                      ('reverse-load', 'wss', 1200, 8, 80000, True, True)]
    if a.scenarios:
        assert set(a.scenarios) <= {s[0] for s in scenarios}, 'Unknown scenario (use --extended for extended cases)'
        scenarios = [s for s in scenarios if s[0] in a.scenarios]
    m = {'date': datetime.now(ZoneInfo('Asia/Shanghai')).isoformat(),
         'platform': platform.platform(), 'driver_sha256': sha(driver), 'nginx_sha256': sha(nginx),
         'binary_paths': {v: str(b) for v, b in bins.items()},
         'binaries': {v: sha(b) for v, b in bins.items()},
         'sources': {str(p.relative_to(ROOT)): sha(p) for p in (ROOT / 'src').rglob('*.rs')},
         'runs': []}
    manifest = out / f'{a.prefix}-manifest.json'
    manifest.write_text(json.dumps(m, indent=2) + '\n')
    for repeat in range(a.rounds):
        for name, mode, size, parallel, rate, proxy, reverse in (scenarios if repeat % 2 == 0 else list(reversed(scenarios))):
            for variant in (('before', 'after') if repeat % 2 == 0 else ('after', 'before')):
                assert sha(bins[variant]) == m['binaries'][variant], 'Binary changed during measurement'
                record = out / f'{a.prefix}-{name}-{variant}-{repeat}.json'
                log = record.with_suffix('.log')
                cmd = [str(driver), '--binary', str(bins[variant]), '--mode', mode,
                       '--size', str(size), '--parallel', str(parallel), '--rate', str(rate),
                       '--duration-ms', str(a.duration_ms), '--output', str(record)]
                if proxy:
                    cmd += ['--nginx', str(nginx)]
                if reverse:
                    cmd += ['--reverse']
                print(name, variant, repeat + 1, flush=True)
                with log.open('w') as f:
                    f.write('Command: ' + ' '.join(cmd) + '\n')
                    f.flush()
                    subprocess.run(cmd, cwd=ROOT, stdout=f, stderr=subprocess.STDOUT, check=True, timeout=60)
                files = [record, log, *sorted(out.glob(record.stem + '.*.log'))]
                m['runs'].append({'scenario': name, 'round': repeat, 'variant': variant,
                                  'result': record.name, 'files': {p.name: sha(p) for p in files}})
                manifest.write_text(json.dumps(m, indent=2) + '\n')
    print(f'PASS: {len(m["runs"])} UDP paired measurements completed', flush=True)


if __name__ == '__main__':
    main()
