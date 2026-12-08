"""Exercise a packaged binary: both TCP/UDP directions and manual reload in one process.

Uses only the Python standard library on macOS or Linux. The production executable
has no Python dependency; this is a release verification tool.
"""
import argparse
import concurrent.futures
import contextlib
import os
from pathlib import Path
import signal
import socket
import socketserver
import subprocess
import tempfile
import threading
import time


class TcpEcho(socketserver.BaseRequestHandler):
    def handle(self):
        with contextlib.suppress(ConnectionError, OSError):
            self.request.settimeout(8)
            self.request.sendall(self.server.marker)
            data = bytearray()
            while chunk := self.request.recv(65536):
                data.extend(chunk)
            # Reply only after EOF: this verifies the tunnel preserves half-close.
            self.request.sendall(data)
            self.request.shutdown(socket.SHUT_WR)


class UdpEcho(socketserver.BaseRequestHandler):
    def handle(self):
        data, connection = self.request
        connection.sendto(self.server.marker + data, self.client_address)


class TcpServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


class UdpServer(socketserver.ThreadingUDPServer):
    allow_reuse_address = True
    daemon_threads = True


def unused_port(kind):
    with socket.socket(type=kind) as connection:
        connection.bind(('127.0.0.1', 0))
        return connection.getsockname()[1]


def stop(process):
    if process is not None and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=8)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def check_tcp(port, marker):
    payload = bytes(range(256)) * 256
    with socket.create_connection(('127.0.0.1', port), timeout=2) as connection:
        connection.settimeout(8)
        assert connection.recv(1) == marker, 'TCP reached the wrong target'
        connection.sendall(payload)
        connection.shutdown(socket.SHUT_WR)
        received = bytearray()
        while chunk := connection.recv(65536):
            received.extend(chunk)
        assert bytes(received) == payload, 'TCP binary or half-close reply mismatch'


def check_udp(port, marker):
    with socket.socket(type=socket.SOCK_DGRAM) as connection:
        connection.bind(('127.0.0.1', 0))
        connection.settimeout(0.5)
        for payload in (b'', b'smoke-datagram', bytes(range(256)) * 5):
            connection.sendto(payload, ('127.0.0.1', port))
            received, _ = connection.recvfrom(65536)
            assert received == marker + payload, 'UDP boundary or target mismatch'


def until(check, process, timeout=12):
    deadline = time.monotonic() + timeout
    last_error = None
    while time.monotonic() < deadline:
        assert process.poll() is None, f'tunnel process exited: {process.returncode}'
        try:
            result = check()
            if result is not False:
                return result
        except (OSError, AssertionError) as error:
            last_error = error
        time.sleep(0.05)
    raise AssertionError(f'condition did not become ready: {last_error}')


def document(http_port, forwards, targets):
    return f'''instances:
  smoke-server:
    mode: server
    auth_key_file: secrets/shared.key
    listen: "127.0.0.1:{http_port}"
    heartbeat_interval: 15s
    forwards:
      - listen: "127.0.0.1:{forwards[2]}"
        target: client-tcp
      - listen: "127.0.0.1:{forwards[3]}"
        target: client-udp
        protocol: udp
    targets:
      server-tcp:
        address: "127.0.0.1:{targets[0]}"
      server-udp:
        address: "127.0.0.1:{targets[1]}"
        protocol: udp
  smoke-client:
    mode: client
    auth_key_file: secrets/shared.key
    server: "http://127.0.0.1:{http_port}/tunnel"
    heartbeat_interval: 15s
    forwards:
      - listen: "127.0.0.1:{forwards[0]}"
        target: server-tcp
      - listen: "127.0.0.1:{forwards[1]}"
        target: server-udp
        protocol: udp
    targets:
      client-tcp:
        address: "127.0.0.1:{targets[2]}"
      client-udp:
        address: "127.0.0.1:{targets[3]}"
        protocol: udp
'''


def run(binary, scratch):
    servers, threads = [], []
    process = None
    log = None
    try:
        for index, cls in enumerate((TcpServer, UdpServer, TcpServer, UdpServer)):
            target = cls(('127.0.0.1', 0), TcpEcho if cls is TcpServer else UdpEcho)
            target.marker = bytes([65 + index])
            servers.append(target)
            thread = threading.Thread(target=target.serve_forever, kwargs={'poll_interval': 0.05}, daemon=True)
            thread.start()
            threads.append(thread)
        ports = []
        while len(ports) < 5:
            candidate = unused_port(socket.SOCK_DGRAM if len(ports) in (2, 4) else socket.SOCK_STREAM)
            if candidate not in ports and all(candidate != target.server_address[1] for target in servers):
                ports.append(candidate)
        http_port, *forwards = ports
        key_file = scratch / 'secrets/shared.key'
        key_file.parent.mkdir()
        key = subprocess.check_output([str(binary), '--generate-key'], text=True).strip()
        key_file.write_text(key + '\n')
        key_file.chmod(0o600)
        config = scratch / 'service.yml'
        current = document(http_port, forwards, [target.server_address[1] for target in servers])
        config.write_text(current)
        config.chmod(0o600)
        other_cwd = scratch / 'other-cwd'
        other_cwd.mkdir()
        # Relative key paths must resolve against YAML, independently of the process cwd.
        checked = subprocess.run([str(binary), '--config', str(config), '--check'], cwd=other_cwd,
                                 capture_output=True, text=True)
        assert checked.returncode == 0, checked.stderr
        log_path = scratch / 'service.log'
        log = log_path.open('w')
        process = subprocess.Popen([str(binary), '--config', str(config)], cwd=other_cwd,
                                   env={**os.environ, 'RUST_LOG': 'info', 'NO_COLOR': '1'},
                                   stdout=log, stderr=subprocess.STDOUT)

        def count(message):
            return log_path.read_text().count(message)

        def routes():
            with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
                tasks = [pool.submit(until, lambda index=index: (check_tcp if index % 2 == 0 else check_udp)(
                    forwards[index], bytes([65 + index])), process) for index in range(4)]
                for task in tasks:
                    task.result(timeout=20)

        until(lambda: count('authenticated server connected') >= 1, process)
        assert 'using WebSocket' in log_path.read_text()
        routes()
        authenticated_before = count('authenticated server connected')
        started_before = count('instance started')
        current = current.replace('heartbeat_interval: 15s', 'heartbeat_interval: 16s')
        next_config = config.with_name('next.yml')
        next_config.write_text(current)
        next_config.chmod(0o600)
        next_config.replace(config)
        time.sleep(3)  # exceeds the removed 1–2 second automatic reload interval
        assert process.poll() is None
        assert count('authenticated server connected') == authenticated_before
        assert count('instance started') == started_before, 'saved YAML was applied without SIGHUP'
        routes()
        process.send_signal(signal.SIGHUP)
        until(lambda: count('authenticated server connected') > authenticated_before, process)
        routes()

        # Reload a new key from the same relative path, with unchanged YAML bytes.
        authenticated_before = count('authenticated server connected')
        second_key = subprocess.check_output([str(binary), '--generate-key'], text=True).strip()
        key_file.write_text(second_key + '\r\n')
        process.send_signal(signal.SIGHUP)
        until(lambda: count('authenticated server connected') > authenticated_before, process)
        routes()

        # A malformed reload must leave real forward/reverse TCP and UDP traffic working.
        rejected_before = count('configuration reload rejected')
        config.write_text('instances: [invalid\n')
        rejected = subprocess.run([str(binary), '--config', str(config), '--check'], cwd=other_cwd,
                                  capture_output=True, text=True)
        assert rejected.returncode != 0
        assert key not in rejected.stderr and second_key not in rejected.stderr
        process.send_signal(signal.SIGHUP)
        until(lambda: count('configuration reload rejected') > rejected_before, process)
        routes()
        config.write_text(current)
        requested_before = count('configuration reload requested')
        process.send_signal(signal.SIGHUP)
        until(lambda: count('configuration reload requested') > requested_before, process)
        routes()
        process.terminate()
        assert process.wait(timeout=8) == 0
        print('PASS: same packaged executable ran server and client simultaneously in ONE process; '
              'real forward/reverse TCP 64 KiB binary echo with half-close and UDP empty/short/1280-byte datagrams; '
              'relative auth_key_file; saved YAML stayed inactive for 3 seconds; same-port SIGHUP reload; '
              'key-file rotation with unchanged YAML; invalid YAML retained working TCP/UDP routes; clean SIGTERM')
    except Exception:
        if log is not None:
            log.flush()
            print((scratch / 'service.log').read_text())
        raise
    finally:
        stop(process)
        if log is not None:
            log.close()
        for target in servers:
            target.shutdown()
            target.server_close()
        for thread in threads:
            thread.join(timeout=2)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--scratch', type=Path, help='Parent directory for temporary fixtures; defaults to system temp')
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if args.scratch:
        args.scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='dual-role-smoke-', dir=args.scratch) as temporary:
        run(binary, Path(temporary).resolve())


if __name__ == '__main__':
    main()
