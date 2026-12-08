"""Verify native release binaries or extracted archives using only the standard library."""
import argparse
import contextlib
from datetime import datetime, timezone
import hashlib
import io
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile

from dual_role_smoke import run, signal_console
from release_package import CONFIG_TEMPLATES, native_platform
from release_support import ROOT, PLATFORMS, TARGETS, verify_executable


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def version():
    return tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['package']['version']


def check_binary(binary, platform_name):
    verify_executable(binary.read_bytes(), platform_name)
    actual = subprocess.check_output([str(binary), '--version'], text=True).strip()
    assert actual == f'tcpudp-http-tunnel {version()}', f'Unexpected release version: {actual}'
    return actual


def smoke(binary):
    output = io.StringIO()
    with signal_console(), tempfile.TemporaryDirectory(prefix='release-smoke-') as temporary:
        try:
            with contextlib.redirect_stdout(output):
                run(binary, Path(temporary).resolve())
        finally:
            print(output.getvalue(), end='', flush=True)
    return output.getvalue()


def verify_binary(binary, platform_name):
    actual = check_binary(binary, platform_name)
    result = smoke(binary)
    record = (f'Native release smoke validation — {datetime.now(timezone.utc).isoformat()}\n'
              f'Binary SHA-256: {digest(binary)}\n{actual}\n'
              f'Target: {TARGETS[platform_name]}\n'
              f'Execution: native {platform_name}\n'
              'Scope: binary format/version, simultaneous client/server, forward/reverse TCP/UDP, '
              'TCP half-close, UDP boundaries, authentication keys, manual reload and failed-reload retention.\n'
              'Cargo regression tests run separately in the release workflow.\n' + result)
    record_path = ROOT / 'target' / f'{platform_name}-verification.txt'
    record_path.parent.mkdir(exist_ok=True)
    record_path.write_text(record, encoding='utf-8', newline='\n')
    print(f'Verification record: {record_path}', flush=True)


def safe_path(destination, name):
    relative = PurePosixPath(name)
    if (relative.is_absolute() or not relative.parts or '..' in relative.parts
            or '\\' in name or ':' in name):
        raise AssertionError(f'Unsafe archive path: {name}')
    return destination.joinpath(*relative.parts)


def extract(archive_path, destination):
    if archive_path.suffix == '.zip':
        with zipfile.ZipFile(archive_path) as archive:
            for entry in archive.infolist():
                target = safe_path(destination, entry.filename)
                assert not stat.S_ISLNK(entry.external_attr >> 16), 'Symlinks are not release inputs'
                if entry.is_dir():
                    target.mkdir(parents=True, exist_ok=True)
                else:
                    target.parent.mkdir(parents=True, exist_ok=True)
                    with archive.open(entry) as source, target.open('xb') as output:
                        shutil.copyfileobj(source, output)
    else:
        with tarfile.open(archive_path, 'r:gz') as archive:
            for entry in archive:
                target = safe_path(destination, entry.name)
                assert entry.isdir() or entry.isfile(), 'Only regular files/directories belong in release archives'
                if entry.isdir():
                    target.mkdir(parents=True, exist_ok=True)
                else:
                    target.parent.mkdir(parents=True, exist_ok=True)
                    with archive.extractfile(entry) as source, target.open('xb') as output:
                        shutil.copyfileobj(source, output)
                    target.chmod(entry.mode & 0o777)
    roots = list(destination.iterdir())
    assert len(roots) == 1 and roots[0].is_dir(), 'Expected a single archive root directory'
    return roots[0]


def check_documentation(root):
    readme = (root / 'README.md').read_text(encoding='utf-8')
    assert 'tcpudp-http-tunnel' in readme and '```yaml' in readme, 'Missing README identity or YAML quickstart'
    links = re.findall(r'!?\[[^\]]*\]\(([^)]+)\)', readme)
    for link in links:
        if '://' not in link and not link.startswith('#'):
            target = link.split('#', 1)[0]
            assert safe_path(root, target).is_file(), f'Missing README link: {target}'
    assert (root / 'docs/assets/tunnel-overview.svg').is_file()
    assert (root / 'deploy/WINDOWS-AMD64.md').is_file()
    assert (root / 'src/bin/tunnel.rs').is_file()
    print(f'PASS: README, {len(links)} documentation links, illustration, platform docs and source included')


def check_templates(root, binary):
    key = subprocess.check_output([str(binary), '--generate-key'], text=True).strip()
    assert re.fullmatch(r'[a-f0-9]{64}', key), 'Unexpected generated key format'
    templates = (*CONFIG_TEMPLATES, 'deploy/nbfeyy/server.yml', 'deploy/nbfeyy/client.yml')
    with tempfile.TemporaryDirectory(prefix='release-templates-') as temporary:
        for index, relative in enumerate(templates):
            original = (root / relative).read_text(encoding='utf-8')
            assert 'REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES' in original, f'Unexpected credentials in {relative}'
            config = Path(temporary) / f'config-{index}.yml'
            config.write_text(original.replace('REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES', key),
                              encoding='utf-8', newline='\n')
            checked = subprocess.run([str(binary), '--config', str(config), '--check'], capture_output=True, text=True)
            assert checked.returncode == 0, f'Packaged template failed validation: {relative}\n{checked.stderr}'
    print(f'PASS: {len(templates)} packaged YAML templates passed --check')


def verify_archive(archive_path, platform_name):
    expected_name = f'tcpudp-http-tunnel-{version()}-{platform_name}'
    assert archive_path.name.startswith(expected_name), 'Archive filename does not match release version/platform'
    checksum_path = archive_path.with_name(archive_path.name + '.sha256')
    expected = checksum_path.read_text(encoding='utf-8').strip()
    assert expected == f'{digest(archive_path)}  {archive_path.name}', 'Archive SHA-256 mismatch'
    with tempfile.TemporaryDirectory(prefix='extracted-release-') as temporary:
        root = extract(archive_path, Path(temporary))
        executable = 'tcpudp-http-tunnel.exe' if platform_name == 'windows-amd64' else 'tcpudp-http-tunnel'
        binary = root / executable
        check_binary(binary, platform_name)
        info = (root / 'BUILD-INFO.txt').read_text(encoding='utf-8').splitlines()
        assert f'Binary SHA-256: {digest(binary)}' in info, 'BUILD-INFO binary digest mismatch'
        assert f'Target: {TARGETS[platform_name]}' in info, 'BUILD-INFO target mismatch'
        assert f'Version: {version()}' in info, 'BUILD-INFO version mismatch'
        assert (root / 'PLATFORM-VERIFICATION.txt').is_file()
        check_documentation(root)
        check_templates(root, binary)
        smoke(binary)
    print(f'PASS: extracted {archive_path.name}; checksum, contents and native bidirectional communication verified')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', choices=('native', *PLATFORMS), default='native')
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument('--binary', type=Path)
    source.add_argument('--archive', type=Path)
    args = parser.parse_args()
    platform_name = native_platform() if args.platform == 'native' else args.platform
    if platform_name != native_platform():
        parser.error('This verifier executes the binary and requires a matching native host; use verify_linux_amd64.py for Docker emulation')
    if args.binary:
        verify_binary(args.binary.resolve(strict=True), platform_name)
    else:
        verify_archive(args.archive.resolve(strict=True), platform_name)


if __name__ == '__main__':
    main()
