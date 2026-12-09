import argparse
from datetime import datetime
from zoneinfo import ZoneInfo
import concurrent.futures
import hashlib
import os
import platform
from pathlib import Path
import signal
import socket
import socketserver
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
PROFILE = ROOT / 'deploy/nbfeyy'
BINARY = ROOT / 'target/release/tcpudp-http-tunnel'
parser = argparse.ArgumentParser(description='Verify YAML deployment profile routing locally through Nginx.')
parser.add_argument('--binary', type=Path, default=BINARY)
parser.add_argument('--output', type=Path, default=ROOT / 'target/nbfeyy-profile-verification.txt')
args = parser.parse_args()
NGINX = ROOT / 'benchmarks/tools/nginx-1.28.0/objs/nginx'
URL = 'https://nbfeyy.scibooks.net:3001/helloworld'
server_profile = (PROFILE / 'server.yml').read_text()
client_profile = (PROFILE / 'client.yml').read_text()
assert f'server: "{URL}"' in client_profile
for profile in (server_profile, client_profile):
    assert 'tunnel_protocol:' not in profile  # basic templates exercise the auto default
    assert 'reload_interval_ms' not in profile
    assert '\n    transport:' not in profile and '\n    protocol:' not in profile
assert 'listen: "127.0.0.1:18080"' in server_profile
assert server_profile.count('      server-') == 3
assert client_profile.count('      - listen:') == 3
assert '    forwards:' not in server_profile and '    targets:' not in client_profile
for address in ('127.0.0.1:22', '127.0.0.1:3000', '127.0.0.1:3306'):
    assert f'address: "{address}"' in server_profile
for address in ('127.0.0.1:10022', '127.0.0.1:13000', '127.0.0.1:13306'):
    assert f'listen: "{address}"' in client_profile
for route in ('server-ssh', 'server-3000', 'server-mysql'):
    assert f'      {route}:' in server_profile and f'target: {route}' in client_profile


def port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def stop(process):
    if process and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


class Echo(socketserver.BaseRequestHandler):
    def handle(self):
        try:
            self.request.settimeout(10)
            self.request.sendall(self.server.tag)
            chunks = []
            while True:
                chunk = self.request.recv(65536)
                if not chunk:
                    break
                if self.server.half_close:
                    chunks.append(chunk)
                else:
                    self.request.sendall(chunk)
            if self.server.half_close:
                self.request.sendall(b''.join(chunks))
            self.request.shutdown(socket.SHUT_WR)
        except (ConnectionError, OSError):
            pass


def check_route(address, tag):
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        connection = None
        try:
            connection = socket.create_connection(('127.0.0.1', address), timeout=1)
            if connection.recv(1) == tag:
                break
        except (OSError, TimeoutError):
            pass
        if connection:
            connection.close()
        time.sleep(0.1)
    else:
        raise AssertionError(f'route not ready on {address}')
    with connection:
        connection.settimeout(10)
        payload = bytes(range(256)) * 1024
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            def send():
                connection.sendall(payload)
                connection.shutdown(socket.SHUT_WR)
            sending = pool.submit(send)
            received = bytearray()
            while chunk := connection.recv(65536):
                received.extend(chunk)
            sending.result(timeout=10)
        assert bytes(received) == payload


results = []
with tempfile.TemporaryDirectory(prefix='nbfeyy-profile-', dir=ROOT / 'target') as temporary:
    base = Path(temporary)
    cert, key = base / 'cert.pem', base / 'key.pem'
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-noenc', '-days', '1', '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost,DNS:nbfeyy.scibooks.net', '-addext', 'basicConstraints=critical,CA:FALSE', '-addext', 'extendedKeyUsage=serverAuth', '-keyout', str(key), '-out', str(cert)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    auth = subprocess.check_output([str(args.binary), '--generate-key'], text=True).strip()
    cases = [
        ('wss', True, True, 'auto', 'auto'),
        ('h2-fallback', True, False, 'auto', 'auto'),
        ('h1-fallback', False, False, 'auto', 'auto'),
        ('forced-websocket', True, True, 'websocket', 'websocket'),
        ('forced-http2', True, True, 'http2', 'http1'),
        ('forced-http1', True, True, 'http1', 'http1'),
    ]
    for case_name, use_h2, upgrade, client_choice, server_choice in cases:
        case = base / case_name
        case.mkdir()
        (case / 'logs').mkdir()
        backend, frontend = port(), port()
        forwards = [port(), port(), port()]
        servers, processes, handles = [], [], []
        try:
            for number in range(3):
                target = socketserver.ThreadingTCPServer(('127.0.0.1', 0), Echo)
                target.daemon_threads = True
                target.tag = bytes([65 + number])
                target.half_close = number % 2 == 1
                threading.Thread(target=target.serve_forever, daemon=True).start()
                servers.append(target)
            source = (PROFILE / 'server.yml').read_text().replace('REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES', auth)
            source = source.replace('127.0.0.1:18080', f'127.0.0.1:{backend}')
            source = source.replace('    mode: server', f'    mode: server\n    tunnel_protocol: {server_choice}')
            source = source.replace('address: "127.0.0.1:22"', f'address: "127.0.0.1:{servers[0].server_address[1]}"')
            source = source.replace('address: "127.0.0.1:3000"', f'address: "127.0.0.1:{servers[1].server_address[1]}"')
            source = source.replace('address: "127.0.0.1:3306"', f'address: "127.0.0.1:{servers[2].server_address[1]}"')
            (case / 'server.yml').write_text(source)
            source = (PROFILE / 'client.yml').read_text().replace('REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES', auth)
            source = source.replace(URL, f'https://localhost:{frontend}/helloworld')
            source = source.replace('    mode: client', f'    mode: client\n    tunnel_protocol: {client_choice}\n    tls:\n      ca_cert: "{cert}"')
            source = source.replace('127.0.0.1:10022', f'127.0.0.1:{forwards[0]}').replace('127.0.0.1:13000', f'127.0.0.1:{forwards[1]}').replace('127.0.0.1:13306', f'127.0.0.1:{forwards[2]}')
            (case / 'client.yml').write_text(source)
            for binary, role in [(args.binary, 'server'), (args.binary, 'client')]:
                subprocess.run([str(binary), '--config', str(case / f'{role}.yml'), '--check'], check=True, capture_output=True, text=True)
            location = (PROFILE / 'nginx-location.conf').read_text().replace('127.0.0.1:18080', f'127.0.0.1:{backend}')
            if not upgrade:
                location = location.replace('proxy_set_header Upgrade $http_upgrade;', 'proxy_set_header Upgrade "";').replace('proxy_set_header Connection $tcpudp_tunnel_upgrade;', 'proxy_set_header Connection "";')
            (case / 'location.conf').write_text(location)
            virtual = (PROFILE / 'nginx-server.conf').read_text().replace('listen 3001 ssl;', f'listen 127.0.0.1:{frontend} ssl;')
            virtual = virtual.replace('/etc/nginx/ssl/nbfeyy.scibooks.net/fullchain.pem', str(cert)).replace('/etc/nginx/ssl/nbfeyy.scibooks.net/privkey.pem', str(key))
            virtual = virtual.replace('/etc/nginx/snippets/tcpudp-http-tunnel-helloworld.conf', str(case / 'location.conf'))
            if not use_h2:
                virtual = virtual.replace('http2 on;', 'http2 off;')
            upgrade_map = (PROFILE / 'nginx-upgrade-map.conf').read_text()
            config = f'''worker_processes 1;
error_log {case}/nginx-error.log info;
pid {case}/nginx.pid;
events {{ worker_connections 1024; }}
http {{
    {upgrade_map}
    log_format test '$request $status';
    access_log {case}/access.log test;
    client_body_temp_path {case}/body;
    proxy_temp_path {case}/proxy;
    {virtual}
}}
'''
            (case / 'nginx.conf').write_text(config)
            nginx_command = [str(NGINX), '-p', str(case), '-c', str(case / 'nginx.conf')]
            checked = subprocess.run([*nginx_command, '-t'], capture_output=True, text=True)
            assert checked.returncode == 0, checked.stderr
            for name, command in [('server', [str(args.binary), '--config', str(case / 'server.yml')]), ('nginx', [*nginx_command, '-g', 'daemon off; master_process off;']), ('client', [str(args.binary), '--config', str(case / 'client.yml')])]:
                log = (case / f'{name}.log').open('w')
                handles.append(log)
                processes.append(subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT))
            with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
                tasks = [pool.submit(check_route, address, bytes([65 + number])) for number, address in enumerate(forwards)]
                for task in tasks:
                    task.result(timeout=25)
            uses_ws = client_choice == 'websocket' or (client_choice == 'auto' and upgrade)
            protocol = 'HTTP/1.1' if uses_ws or client_choice == 'http1' or not use_h2 else 'HTTP/2.0'
            method = 'GET' if uses_ws else 'POST'
            status = '101' if uses_ws else '200'
            expected_requests = 3 if uses_ws else 6
            deadline = time.monotonic() + 5
            while True:
                log = (case / 'access.log').read_text()
                requests = [line for line in log.splitlines() if line.startswith(f'{method} /helloworld ')]
                if len(requests) >= expected_requests:
                    break
                assert time.monotonic() < deadline, log
                time.sleep(0.05)
            assert all(protocol in line and line.endswith(' ' + status) for line in requests), log
            # Control requests remain open until shutdown; inspect completed data requests above.
            for process in reversed(processes):
                stop(process)
            results.append(f'PASS: {case_name} ({method}/{status}) HTTPS {protocol}; named YAML instances; client tunnel_protocol={client_choice}; server tunnel_protocol={server_choice}; /helloworld -> /tunnel; all three configured forward routes; 256 KiB binary transfer per port; full-duplex echo and half-close reply; nginx -t passed.')
        except Exception:
            for log in case.glob('*.log'):
                print(log.name, log.read_text())
            raise
        finally:
            for process in reversed(processes):
                stop(process)
            for handle in handles:
                handle.close()
            for target in servers:
                target.shutdown()
                target.server_close()

report = '\n'.join([
    f'nbfeyy deployment profile verification — {datetime.now(ZoneInfo("Asia/Shanghai")).date()} (Asia/Shanghai)',
    'Configured production URL: ' + URL,
    'Server: ' + subprocess.check_output([str(args.binary), '--version'], text=True).strip() + '; SHA-256: ' + hashlib.sha256(args.binary.read_bytes()).hexdigest(),
    'Client: ' + subprocess.check_output([str(args.binary), '--version'], text=True).strip() + '; SHA-256: ' + hashlib.sha256(args.binary.read_bytes()).hexdigest(),
    f'Local test used the specified binaries on {platform.platform()}, Nginx 1.28.0, localhost ephemeral ports and a trusted temporary test certificate.',
    'No request was sent to the production domain; no remote server was modified.',
    *results,
    'Target addresses were replaced by three local echo fixtures during the test; production targets remain localhost TCP 22, 3000 and 3306.',
    'Platform-specific executable verification is recorded separately in target/<platform>-verification.txt and CI logs; release archives contain only the executable.',
    *[f'{path.name} SHA-256: {hashlib.sha256(path.read_bytes()).hexdigest()}' for path in sorted(PROFILE.iterdir()) if path.is_file()],
]) + '\n'
args.output.write_text(report)
print(report)
