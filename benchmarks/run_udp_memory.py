"""Compare idle UDP association RSS using real dual-role CLI processes (macOS)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import socket
import subprocess
import tempfile
import threading
import time
from datetime import datetime
from zoneinfo import ZoneInfo
from run_support import current_binary

ROOT = Path(__file__).resolve().parents[1]


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def port(kind):
    with socket.socket(type=kind) as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


def measure(binary, count, stem):
    stop = threading.Event()
    echo = socket.socket(type=socket.SOCK_DGRAM)
    echo.bind(('127.0.0.1', 0))
    echo.settimeout(0.1)

    def serve():
        while not stop.is_set():
            try:
                data, peer = echo.recvfrom(65536)
                echo.sendto(data, peer)
            except TimeoutError:
                continue

    worker = threading.Thread(target=serve)
    worker.start()
    processes, peers, logs = [], [], []
    try:
        with tempfile.TemporaryDirectory(prefix='udp-memory-') as directory:
            directory = Path(directory)
            http, udp = port(socket.SOCK_STREAM), port(socket.SOCK_DGRAM)
            common = "auth_key: 'memory-test-0123456789abcdef0123456789'\ntunnel_protocol: websocket\nudp_idle_timeout: 120s\n"
            configs = {
                'server': f"mode: server\nlisten: '127.0.0.1:{http}'\n{common}targets:\n  echo:\n    protocol: udp\n    address: '127.0.0.1:{echo.getsockname()[1]}'\n",
                'client': f"mode: client\nserver: 'http://127.0.0.1:{http}/tunnel'\n{common}forwards:\n  - protocol: udp\n    listen: '127.0.0.1:{udp}'\n    target: echo\n",
            }
            for role, config in configs.items():
                path = directory / f'{role}.yml'
                path.write_text(config)
                log = open(str(stem) + f'.{role}.log', 'w')
                logs.append(log)
                processes.append(subprocess.Popen([str(binary), '--config', str(path)], cwd=ROOT,
                    env={**os.environ, 'TOKIO_WORKER_THREADS': '4'}, stdout=log, stderr=subprocess.STDOUT))
            for i in range(count):
                peer = socket.socket(type=socket.SOCK_DGRAM)
                peer.bind(('127.0.0.1', 0))
                peer.connect(('127.0.0.1', udp))
                peer.settimeout(0.15)
                peers.append(peer)
                data = f'association-{i}'.encode()
                deadline = time.monotonic() + 10
                while True:
                    assert all(p.poll() is None for p in processes), 'Tunnel process exited'
                    peer.send(data)
                    try:
                        assert peer.recv(65536) == data
                        break
                    except (TimeoutError, ConnectionRefusedError):
                        assert time.monotonic() < deadline, f'association {i} timed out'
            # All sockets remain open. No throughput load runs during RSS sampling.
            samples = []
            for _ in range(5):
                time.sleep(0.2)
                rss = [int(subprocess.check_output(['ps', '-o', 'rss=', '-p', str(p.pid)], text=True).strip()) for p in processes]
                samples.append({'server_kib': rss[0], 'client_kib': rss[1], 'total_kib': sum(rss)})
            return {'associations': count, 'mode': 'ws', 'business_payload_bytes': [len('association-0'), len(f'association-{count - 1}')], 'samples': samples}
    finally:
        for peer in peers:
            peer.close()
        for process in processes:
            if process.poll() is None:
                process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        for log in logs:
            log.close()
        stop.set()
        worker.join(timeout=2)
        echo.close()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--prefix', required=True)
    p.add_argument('--associations', type=int, default=128)
    p.add_argument('--before', type=Path, required=True, help='Baseline YAML executable (0.6.0+)')
    p.add_argument('--after', type=Path, default=ROOT / 'target/release/tcpudp-http-tunnel')
    a = p.parse_args()
    assert platform.system() == 'Darwin', 'RSS units and sampling are verified on macOS only'
    out = ROOT / 'benchmarks/pilots'
    assert not list(out.glob(a.prefix + '-*')), 'Choose an unused prefix'
    bins = {'before': a.before.resolve(), 'after': a.after.resolve()}
    for binary in bins.values():
        current_binary(binary)
    assert 1 <= a.associations <= 1024, 'Associations must be 1..1024'
    m = {'date': datetime.now(ZoneInfo('Asia/Shanghai')).isoformat(), 'platform': platform.platform(),
         'binaries': {v: sha(b) for v, b in bins.items()}, 'driver_sha256': sha(Path(__file__)), 'runs': []}
    for repeat in range(3):
        for variant in (('before', 'after') if repeat % 2 == 0 else ('after', 'before')):
            print(variant, repeat + 1, flush=True)
            stem = out / f'{a.prefix}-{variant}-{repeat}'
            data = measure(bins[variant], a.associations, stem)
            record = Path(str(stem) + '.json')
            record.write_text(json.dumps(data, indent=2) + '\n')
            m['runs'].append({'round': repeat, 'variant': variant, 'result': record.name, 'files':
                             {p.name: sha(p) for p in [record, *out.glob(stem.name + '.*.log')]}})
            (out / f'{a.prefix}-manifest.json').write_text(json.dumps(m, indent=2) + '\n')
    print('PASS: six idle UDP association RSS measurements', flush=True)


if __name__ == '__main__':
    main()
