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
    'server.yml', 'client.yml', 'udp-server.yml', 'udp-client.yml', 'multi.yml', 'full.yml',
    'webtransport-server.yml', 'webtransport-client.yml'))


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
                for protocol in ('auto', 'webtransport'):
                    scratch = Path(temporary).resolve() / protocol
                    scratch.mkdir()
                    run(binary, scratch, protocol)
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
              'Scope: binary format/version, WebSocket and HTTP/3 WebTransport, simultaneous client/server, forward/reverse TCP/UDP, '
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
    quickstart = readme.split('## 快速上手', 1)[1].split('## 配置约定', 1)[0]
    configs = re.findall(r'```yaml\n(.*?)```', quickstart, flags=re.DOTALL)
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


def uncomment_fields(source, fields):
    pattern = r'^( *)# ( *)(' + '|'.join(fields) + r'):([^\n]*)$'
    return re.sub(pattern, lambda match: ''.join((match[1], match[2], match[3], ':', match[4])),
                  source, flags=re.MULTILINE)


def template_variants(relative, source):
    yield 'default', source
    if relative == 'config/full.yml':
        # Check the documented alternative, rather than inventing a separate
        # example that could drift away from full.yml's commented fields.
        key_files = re.sub(r'^[ ]*auth_key:[^\n]*\n', '', source, flags=re.MULTILINE)
        key_files = uncomment_fields(key_files, ('auth_key_file',))
        assert len(re.findall(r'^ +auth_key_file:', key_files, flags=re.MULTILINE)) == 2
        yield 'key-files', key_files
        tls = uncomment_fields(key_files, ('tls', 'cert', 'key', 'ca_cert'))
        assert len(re.findall(r'^ +tls:', tls, flags=re.MULTILINE)) == 2
        tls = re.sub(r'^( +server: [\'"]?)http://', r'\1https://', tls, flags=re.MULTILINE)
        yield 'tls-auto', tls
        webtransport, count = re.subn(r'^( +tunnel_protocol:) auto$', r'\1 webtransport',
                                     tls, flags=re.MULTILINE)
        assert count == 2, 'full.yml must describe both tunnel protocol choices'
        yield 'tls-webtransport', webtransport
    elif relative == 'config/webtransport-client.yml':
        tls = uncomment_fields(source, ('tls', 'ca_cert'))
        assert re.search(r'^ +ca_cert:', tls, flags=re.MULTILINE)
        yield 'private-ca', tls


def prepare_template(source, directory, key, fixtures):
    placeholder = 'REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES'
    active = '\n'.join(line for line in source.splitlines() if not line.lstrip().startswith('#'))
    inline = re.findall(r'^[ ]*auth_key:[ ]*(.*?)[ ]*$', active, flags=re.MULTILINE)
    expected = {placeholder, f'"{placeholder}"', f"'{placeholder}'"}
    assert all(value in expected for value in inline), 'Template contains unexpected inline credentials'
    # Example resource paths use plain or quoted scalar strings. Reject other
    # forms instead of accepting a partial parse or touching files outside the
    # per-variant temporary directory. The binary remains the YAML validator.
    resource_fields = r'auth_key_file|cert|key|ca_cert'
    resources = re.findall(
        rf'^[ \t]*({resource_fields}):[ \t]*(?:"([^"\n]+)"|\'([^\'\n]+)\'|([^#\s]+))[ \t]*(?:#[^\n]*)?$',
        active, flags=re.MULTILINE)
    declared_resources = re.findall(rf'^[ \t]*(?:{resource_fields}):', active, flags=re.MULTILINE)
    assert len(resources) == len(declared_resources), 'Unsupported resource path in repository template'
    auth_fields = re.findall(r'^[ \t]*auth_key(?:_file)?:', active, flags=re.MULTILINE)
    file_keys = sum(field == 'auth_key_file' for field, *_ in resources)
    assert auth_fields and len(auth_fields) == len(inline) + file_keys, 'Missing or unsupported template credentials'
    written = {}
    for field, quoted, single_quoted, plain in resources:
        target = safe_path(directory, quoted or single_quoted or plain)
        if field == 'auth_key_file':
            contents = (key + '\n').encode()
        else:
            contents = (fixtures / ('localhost.test-key' if field == 'key' else 'localhost.crt')).read_bytes()
        assert target not in written or written[target] == contents, 'Template reuses a path for incompatible resources'
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(contents)
        target.chmod(0o600)
        written[target] = contents
    return source.replace(placeholder, key)


def check_templates(root, binary):
    key = subprocess.check_output([str(binary), '--generate-key'], text=True).strip()
    assert re.fullmatch(r'[a-f0-9]{64}', key), 'Unexpected generated key format'
    templates = (*CONFIG_TEMPLATES, 'deploy/nbfeyy/server.yml', 'deploy/nbfeyy/client.yml')
    variants = 0
    with tempfile.TemporaryDirectory(prefix='release-templates-') as temporary:
        other_cwd = Path(temporary) / 'other-cwd'
        other_cwd.mkdir()
        for index, relative in enumerate(templates):
            original = (root / relative).read_text(encoding='utf-8')
            for name, source in template_variants(relative, original):
                directory = Path(temporary) / f'config-{index}-{name}'
                directory.mkdir()
                config = directory / 'config.yml'
                prepared = prepare_template(source, directory, key, root / 'scripts/fixtures')
                config.write_text(prepared, encoding='utf-8', newline='\n')
                checked = subprocess.run([str(binary), '--config', str(config), '--check'], cwd=other_cwd,
                                         capture_output=True, text=True)
                assert checked.returncode == 0, f'Repository template failed validation: {relative} ({name})\n{checked.stderr}'
                variants += 1
    print(f'PASS: {len(templates)} repository YAML templates / {variants} variants passed --check with temporary key/TLS files')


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
        check_templates(ROOT, binary)
        smoke(binary)
    print(f'PASS: extracted {archive_path.name}; exactly one executable, checksum, README and native bidirectional WebSocket/WebTransport communication verified')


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
