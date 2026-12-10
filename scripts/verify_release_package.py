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
from release_package import native_platform
from release_support import ROOT, PLATFORMS, TARGETS, binary_path, verify_executable

CONFIG_TEMPLATES = tuple('config/' + name for name in (
    'server.yml', 'client.yml', 'udp-server.yml', 'udp-client.yml', 'multi.yml', 'full.yml'))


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
    check_documentation(ROOT)
    check_templates(ROOT, binary)
    check_readme(binary)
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
            entries = archive.infolist()
            assert len(entries) == 1 and entries[0].filename == 'tcpudp-http-tunnel.exe', 'ZIP must contain only tcpudp-http-tunnel.exe at its root'
            entry = entries[0]
            mode = stat.S_IFMT(entry.external_attr >> 16)
            assert not entry.is_dir() and mode in (0, stat.S_IFREG), 'Executable must be a regular file'
            with archive.open(entry) as source, (destination / entry.filename).open('xb') as output:
                shutil.copyfileobj(source, output)
    else:
        with tarfile.open(archive_path, 'r:gz') as archive:
            entries = archive.getmembers()
            assert len(entries) == 1 and entries[0].name == 'tcpudp-http-tunnel', 'Tarball must contain only tcpudp-http-tunnel at its root'
            entry = entries[0]
            assert entry.isfile() and entry.mode == 0o755, 'Executable must be a regular file with mode 755'
            target = destination / entry.name
            with archive.extractfile(entry) as source, target.open('xb') as output:
                shutil.copyfileobj(source, output)
            target.chmod(entry.mode)
    return destination


def check_documentation(root):
    readme = (root / 'README.md').read_text(encoding='utf-8')
    assert 'tcpudp-http-tunnel' in readme and '```yaml' in readme, 'Missing README identity or YAML quickstart'
    readmes = [root / 'README.md', *sorted(root.glob('README.*.md'))]
    link_count = 0
    def commands(text):
        return [(language, '\n'.join(line for line in block.splitlines() if not line.lstrip().startswith('#')))
                for language, block in re.findall(r'```([^\n]+)\n(.*?)```', text, flags=re.DOTALL)]
    for path in readmes:
        translated = path.read_text(encoding='utf-8')
        links = re.findall(r'!?\[[^\]]*\]\(([^)]+)\)', translated)
        links += re.findall(r'<(?:a|img)\b[^>]*\b(?:href|src)="([^"]+)"', translated)
        link_count += len(links)
        for link in links:
            if '://' not in link and not link.startswith('#'):
                target = link.split('#', 1)[0]
                assert safe_path(root, target).is_file(), f'{path.name}: missing link: {target}'
        for other in readmes:
            if other != path:
                assert other.name in links, f'{path.name}: missing language switch to {other.name}'
        assert commands(translated) == commands(readme), f'{path.name}: commands or YAML differ from the primary README'
    assert (root / 'docs/assets/tunnel-overview.svg').is_file()
    assert (root / 'deploy/WINDOWS-AMD64.md').is_file()
    quickstart = readme.split('## 快速上手', 1)[1].split('## 配置约定', 1)[0]
    assert 'target/release' not in quickstart and 'cargo build' not in quickstart, 'Download quickstart must use the extracted executable'
    print(f'PASS: {len(readmes)} READMEs, {link_count} links, language switches, matching YAML and commands')


def check_readme(binary):
    readme = (ROOT / 'README.md').read_text(encoding='utf-8')
    configs = re.findall(r'```yaml\n(.*?)```', readme, flags=re.DOTALL)
    assert len(configs) == 1, 'Expected one complete README quickstart config'
    with tempfile.TemporaryDirectory(prefix='readme-quickstart-') as temporary:
        root = Path(temporary)
        executable = root / binary.name
        shutil.copy2(binary, executable)
        key = subprocess.check_output([str(executable), '--generate-key'], text=True).strip()
        (root / 'tunnel.key').write_text(key + '\n', encoding='utf-8')
        (root / 'config.yml').write_text(configs[0], encoding='utf-8')
        subprocess.run([str(executable), '--config', 'config.yml', '--check'], cwd=root, check=True, capture_output=True)
    print('PASS: README config and generated key work beside the standalone executable')


def check_templates(root, binary):
    key = subprocess.check_output([str(binary), '--generate-key'], text=True).strip()
    assert re.fullmatch(r'[a-f0-9]{64}', key), 'Unexpected generated key format'
    templates = (*CONFIG_TEMPLATES, 'deploy/nbfeyy/server.yml', 'deploy/nbfeyy/client.yml')
    with tempfile.TemporaryDirectory(prefix='release-templates-') as temporary:
        for index, relative in enumerate(templates):
            original = (root / relative).read_text(encoding='utf-8')
            placeholder = 'REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES'
            active = '\n'.join(line for line in original.splitlines() if not line.lstrip().startswith('#'))
            values = re.findall(r'^[ ]*auth_key:[ ]*(.*?)[ ]*$', active, flags=re.MULTILINE)
            keys = re.findall(r"(?<![\w])['\"]?auth_key['\"]?\s*:", active)
            assert values and len(keys) == len(values) and all(value in {placeholder, f'"{placeholder}"', f"'{placeholder}'"} for value in values), f'Unexpected credentials in {relative}'
            config = Path(temporary) / f'config-{index}.yml'
            config.write_text(original.replace('REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES', key),
                              encoding='utf-8', newline='\n')
            checked = subprocess.run([str(binary), '--config', str(config), '--check'], capture_output=True, text=True)
            assert checked.returncode == 0, f'Repository template failed validation: {relative}\n{checked.stderr}'
    print(f'PASS: {len(templates)} repository YAML templates passed --check')


def verify_archive(archive_path, platform_name):
    extension = '.zip' if platform_name == 'windows-amd64' else '.tar.gz'
    expected_name = f'tcpudp-http-tunnel-{version()}-{platform_name}{extension}'
    assert archive_path.name == expected_name, 'Archive filename does not match release version/platform'
    checksum_path = archive_path.with_name(archive_path.name + '.sha256')
    expected = checksum_path.read_text(encoding='utf-8').strip()
    assert expected == f'{digest(archive_path)}  {archive_path.name}', 'Archive SHA-256 mismatch'
    with tempfile.TemporaryDirectory(prefix='extracted-release-') as temporary:
        root = extract(archive_path, Path(temporary))
        executable = 'tcpudp-http-tunnel.exe' if platform_name == 'windows-amd64' else 'tcpudp-http-tunnel'
        binary = root / executable
        check_binary(binary, platform_name)
        assert digest(binary) == digest(binary_path(platform_name)), 'Packaged executable differs from the build'
        record = (ROOT / 'target' / f'{platform_name}-verification.txt').read_text(encoding='utf-8').splitlines()
        assert f'Binary SHA-256: {digest(binary)}' in record, 'Executable differs from native verification record'
        check_readme(binary)
        smoke(binary)
    print(f'PASS: extracted {archive_path.name}; exactly one executable, checksum, README and native bidirectional communication verified')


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
