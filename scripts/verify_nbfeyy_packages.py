"""Extract and verify the final YAML/multi-role platform archives."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib

from release_support import ROOT, verify_elf
from release_package import CONFIG_TEMPLATES, DEPLOY_TEMPLATES


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', default='m.daocloud.io/docker.io/library/python:3.13-alpine',
                        help='Linux amd64 image containing python3, used only for package verification')
    args = parser.parse_args()
    version = tomllib.loads((ROOT / 'Cargo.toml').read_text())['package']['version']
    records = []
    shared_archives = []
    metadata = json.loads(subprocess.check_output(
        ['cargo', 'metadata', '--locked', '--no-deps', '--format-version', '1'], cwd=ROOT, text=True))
    binaries = [t['name'] for t in metadata['packages'][0]['targets'] if 'bin' in t['kind']]
    assert binaries == ['tcpudp-http-tunnel'], binaries
    for platform, binary_path in (
        ('linux-amd64', ROOT / 'target/x86_64-unknown-linux-musl/release/tcpudp-http-tunnel'),
        ('macos-arm64', ROOT / 'target/release/tcpudp-http-tunnel'),
    ):
        name = f'tcpudp-http-tunnel-{version}-{platform}-nbfeyy'
        archive_path = ROOT / 'dist' / f'{name}.tar.gz'
        checksum = digest(archive_path)
        assert archive_path.with_suffix('.gz.sha256').read_text().strip() == f'{checksum}  {archive_path.name}'
        with tempfile.TemporaryDirectory(prefix='package-check-', dir=ROOT / 'target') as temporary:
            temporary = Path(temporary)
            with tarfile.open(archive_path) as archive:
                members = archive.getnames()
                assert f'{name}/tunnel-client' not in members and f'{name}/tunnel-server' not in members
                regular = {m[len(name) + 1:] for m in members if archive.getmember(m).isfile()}
                assert {m for m in regular if m.startswith('config/')} == set(CONFIG_TEMPLATES)
                assert {m for m in regular if m.startswith('deploy/')} == set(DEPLOY_TEMPLATES)
                assert not any(Path(m).suffix.lower() in {'.key', '.pem', '.p12', '.pfx'} for m in regular)
                shared_archives.append({m[len(name) + 1:]: hashlib.sha256(archive.extractfile(m).read()).hexdigest()
                    for m in members if archive.getmember(m).isfile()
                    and m[len(name) + 1:] not in {'tcpudp-http-tunnel', 'BUILD-INFO.txt', 'PLATFORM-VERIFICATION.txt'}})
                archive.extractall(temporary, filter='data')
            extracted = temporary / name
            executable = extracted / 'tcpudp-http-tunnel'
            assert executable.stat().st_mode & 0o111
            assert digest(executable) == digest(binary_path)
            verification = (extracted / 'PLATFORM-VERIFICATION.txt').read_text(encoding='utf-8').splitlines()
            assert f'Binary SHA-256: {digest(executable)}' in verification
            assert f'tcpudp-http-tunnel {version}' in verification
            assert (extracted / 'PLATFORM-VERIFICATION.txt').read_bytes() == (ROOT / 'target' / f'{platform}-verification.txt').read_bytes()
            assert f'Binary SHA-256: {digest(executable)}' in (extracted / 'BUILD-INFO.txt').read_text(encoding='utf-8').splitlines()
            if platform == 'linux-amd64':
                verify_elf(executable.read_bytes())
            else:
                assert 'Mach-O 64-bit executable arm64' in subprocess.check_output(['file', str(executable)], text=True)
            assert 'Roles: server, client' in (extracted / 'BUILD-INFO.txt').read_text()
            for relative in ('deploy/UDP.md', 'config/udp-server.yml', 'config/udp-client.yml', 'config/multi.yml', 'config/full.yml', 'src/service.rs', 'src/udp.rs', 'Cargo.toml', 'Cargo.lock', 'README.md'):
                assert (extracted / relative).read_bytes() == (ROOT / relative).read_bytes()
            for mode in ('server', 'client'):
                assert (extracted / f'config/{mode}.yml').read_bytes() == (ROOT / f'deploy/nbfeyy/{mode}.yml').read_bytes()
            for relative in DEPLOY_TEMPLATES:
                assert (extracted / relative).read_bytes() == (ROOT / relative).read_bytes()
            assert (extracted / 'QUICKSTART.md').read_bytes() == (ROOT / 'deploy/nbfeyy/QUICKSTART.md').read_bytes()
            for packaged, source in (
                ('PROFILE-VERIFICATION.txt', 'nbfeyy-profile-verification.txt'),
                ('NATIVE-VERIFICATION.txt', f'tests-{version}.txt'),
                ('UDP-VERIFICATION.txt', f'udp-{version}-verification.txt'),
                ('SERVICE-VERIFICATION.txt', f'service-{version}-verification.txt'),
            ):
                assert (extracted / packaged).read_bytes() == (ROOT / 'target' / source).read_bytes()
            # Templates are exercised by the production parser and local Nginx profile test.
            # Here check exact packaged bytes above, plus the expected public deployment values.
            profile = (extracted / 'config/client.yml').read_text()
            server = (extracted / 'config/server.yml').read_text()
            assert 'server: "https://nbfeyy.scibooks.net:3001/helloworld"' in profile
            assert 'tunnel_protocol:' not in profile and 'tunnel_protocol:' not in server  # default auto
            assert 'reload_interval_ms' not in profile and 'reload_interval_ms' not in server
            assert '\n    transport:' not in profile and '\n    protocol:' not in profile
            assert '\n    transport:' not in server and '\n    protocol:' not in server
            assert '    forwards:' in profile and '    targets:' in server
            assert '    forwards:' not in server and '    targets:' not in profile
            for target in ('server-ssh', 'server-3000', 'server-mysql'):
                assert f'      {target}:' in server and f'target: {target}' in profile
            for address in ('127.0.0.1:10022', '127.0.0.1:13000', '127.0.0.1:13306'):
                assert f'listen: "{address}"' in profile
            for address in ('127.0.0.1:22', '127.0.0.1:3000', '127.0.0.1:3306'):
                assert f'address: "{address}"' in server
            assert server.count('REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES') == 1
            assert profile.count('REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES') == 1
            assert not list((extracted / 'config').glob('*.toml'))
            if platform == 'linux-amd64':
                command = ['docker', 'run', '--rm', '--platform', 'linux/amd64', '--network', 'none',
                           '--user', '65534:65534', '--read-only', '-v', f'{extracted}:/package:ro',
                           args.image, '/package/tcpudp-http-tunnel', '--version']
            else:
                command = [str(executable), '--version']
            actual_version = subprocess.check_output(command, text=True).strip()
            assert actual_version == f'tcpudp-http-tunnel {version}'
            if platform == 'linux-amd64':
                command = ['docker', 'run', '--rm', '--platform', 'linux/amd64', '--network', 'none',
                    '--user', '65534:65534', '--read-only', '--tmpfs', '/tmp:rw',
                    '-v', f'{extracted}:/package:ro', args.image,
                    'python3', '/package/scripts/dual_role_smoke.py',
                    '--binary', '/package/tcpudp-http-tunnel', '--scratch', '/tmp']
            else:
                command = [sys.executable, str(extracted / 'scripts/dual_role_smoke.py'),
                           '--binary', str(executable), '--scratch', str(temporary)]
            smoke = subprocess.check_output(command, text=True, stderr=subprocess.STDOUT, timeout=90)
            assert 'PASS: same packaged executable' in smoke
            records.append(f'PASS: {name}\nArchive SHA-256: {checksum}\nBinary SHA-256: {digest(executable)}\n'
                           f'Executed: {actual_version}\n{smoke}Checks: checksum, extracted binary, architecture, executable permissions, '
                           'YAML URL/forwards/targets/default-auto/placeholder, template allowlists without secrets, actual bidirectional TCP/UDP, key-file and manual configuration reload, deployment docs, Nginx configs, verification records.\n')
    assert shared_archives[0] == shared_archives[1], 'Platform archives must have identical shared content'
    records.append('PASS: Cargo exposes one binary target; both archives have identical YAML configs, sources, docs, benchmark data and shared validation records; platform-specific verification records are checked separately.\n')
    text = '\n'.join(records)
    (ROOT / f'target/package-{version}-verification.txt').write_text(text)
    print(text)


if __name__ == '__main__':
    main()
