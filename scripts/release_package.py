"""One multi-role executable per platform, with identical YAML, sources and docs."""
import argparse
import hashlib
import io
import platform
import re
import subprocess
import tarfile
import tomllib
import zipfile

from release_support import ROOT, PLATFORMS, TARGETS, binary_path, verify_executable

# Exact template allowlists: local secrets, certificates and extra YAML files are not package inputs.
CONFIG_TEMPLATES = tuple('config/' + name for name in (
    'server.yml', 'client.yml', 'udp-server.yml', 'udp-client.yml', 'multi.yml', 'full.yml'))
DEPLOY_TEMPLATES = (
    'deploy/LINUX.md', 'deploy/WINDOWS-AMD64.md', 'deploy/UDP.md', 'deploy/nginx-chain.conf',
    'deploy/ingress-nginx.yaml', 'deploy/tcpudp-http-tunnel.service',
    'deploy/nbfeyy/CLIENT.md', 'deploy/nbfeyy/DEPLOY.md', 'deploy/nbfeyy/QUICKSTART.md',
    'deploy/nbfeyy/server.yml', 'deploy/nbfeyy/client.yml',
    'deploy/nbfeyy/nginx-location.conf', 'deploy/nbfeyy/nginx-server.conf',
    'deploy/nbfeyy/nginx-upgrade-map.conf',
)


def shared_inputs():
    files = {s: ROOT / s for s in (
        'Cargo.toml', 'Cargo.lock', 'README.md', 'QUICKSTART.md', '.gitignore',
        'docs/assets/tunnel-overview.svg',
        *CONFIG_TEMPLATES, *DEPLOY_TEMPLATES)}
    for directory, suffix in (('src', '.rs'), ('tests', '.rs'), ('examples', '.rs'), ('scripts', '.py')):
        for path in (ROOT / directory).rglob('*' + suffix):
            if path.is_file() and '__pycache__' not in path.parts:
                files[path.relative_to(ROOT).as_posix()] = path
    for path in (ROOT / 'benchmarks').iterdir():
        if path.is_file() and path.suffix in {'.md', '.py', '.csv'}:
            files[path.relative_to(ROOT).as_posix()] = path
    for directory in ('results', 'pilots'):
        for path in (ROOT / 'benchmarks' / directory).iterdir():
            if path.is_file() and path.suffix in {'.log', '.csv', '.json', '.rs'}:
                files[path.relative_to(ROOT).as_posix()] = path
    return files


def validate_inputs(files):
    for relative, path in files.items():
        if not path.is_file():
            raise SystemExit(f'Missing package input: {relative}')
        if path.is_symlink() or not path.resolve().is_relative_to(ROOT.resolve()):
            raise SystemExit(f'Package input must be a regular in-repository file: {relative}')
        if relative in CONFIG_TEMPLATES or relative in ('deploy/nbfeyy/server.yml', 'deploy/nbfeyy/client.yml'):
            # Only the explicit block-style placeholder used by our templates is publishable.
            # Reject alternate spellings/flow mappings too; never print the secret value.
            active = '\n'.join(line for line in path.read_text(encoding='utf-8').splitlines()
                               if not line.lstrip().startswith('#'))
            values = re.findall(r'^[ ]*auth_key:[ ]*(.*?)[ ]*$', active, flags=re.MULTILINE)
            keys = re.findall(r"(?<![\w])['\"]?auth_key['\"]?\s*:", active)
            if len(keys) != len(values) or any(value not in {
                '"REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES"',
                "'REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES'",
                'REPLACE_WITH_SAME_RANDOM_SECRET_ON_BOTH_SIDES',
            } for value in values):
                raise SystemExit(f'Restore the placeholder auth_key before packaging: {relative}')


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def native_platform():
    native = (platform.system(), platform.machine().lower())
    if native == ('Darwin', 'arm64'):
        return 'macos-arm64'
    if native in (('Linux', 'x86_64'), ('Linux', 'amd64')):
        return 'linux-amd64'
    if native in (('Linux', 'aarch64'), ('Linux', 'arm64')):
        return 'linux-arm64'
    if native in (('Windows', 'amd64'), ('Windows', 'x86_64')):
        return 'windows-amd64'
    raise SystemExit(f'No verified release target configured for {native}')


def package(platform_name, profile, version):
    binary, target = binary_path(platform_name), TARGETS[platform_name]
    verify_executable(binary.read_bytes(), platform_name)
    verification = ROOT / 'target' / f'{platform_name}-verification.txt'
    if not verification.exists() or f'Binary SHA-256: {sha(binary)}' not in verification.read_text(encoding='utf-8').splitlines():
        raise SystemExit(f'Run scripts/verify_release_package.py --platform {platform_name} --binary {binary} before packaging')
    if f'tcpudp-http-tunnel {version}' not in verification.read_text(encoding='utf-8').splitlines():
        raise SystemExit('The verified binary does not match the release version')
    if native_platform() == platform_name and subprocess.check_output([str(binary), '--version'], text=True).strip() != f'tcpudp-http-tunnel {version}':
        raise SystemExit('Build the current version before packaging')
    name = f'tcpudp-http-tunnel-{version}-{platform_name}' + (f'-{profile}' if profile != 'generic' else '')
    extension = '.zip' if platform_name == 'windows-amd64' else '.tar.gz'
    output = ROOT / 'dist' / (name + extension)
    if output.exists():
        raise SystemExit(f'Refusing to overwrite an existing release: {output}')
    files = shared_inputs()
    if profile == 'nbfeyy':
        for role in ('server', 'client'):
            files[f'config/{role}.yml'] = ROOT / f'deploy/nbfeyy/{role}.yml'
        files['QUICKSTART.md'] = ROOT / 'deploy/nbfeyy/QUICKSTART.md'
        for relative, original in (
            ('PROFILE-VERIFICATION.txt', 'nbfeyy-profile-verification.txt'),
            ('NATIVE-VERIFICATION.txt', f'tests-{version}.txt'),
            ('UDP-VERIFICATION.txt', f'udp-{version}-verification.txt'),
            ('SERVICE-VERIFICATION.txt', f'service-{version}-verification.txt'),
        ):
            files[relative] = ROOT / 'target' / original
    files['PLATFORM-VERIFICATION.txt'] = verification
    validate_inputs(files)
    executable = 'tcpudp-http-tunnel.exe' if platform_name == 'windows-amd64' else 'tcpudp-http-tunnel'
    info = (f'Package: {name}\nTarget: {target}\nVersion: {version}\n'
            f'Binary SHA-256: {sha(binary)}\nRoles: server, client (simultaneous named YAML instances)\n'
            f'Executable: {executable} (one process can run multiple instances of both roles)\n'
            'Cargo dependencies: Cargo.lock (--locked)\n'
            f'Compiler: {subprocess.check_output(["rustc", "--version"], text=True).strip()}\n'
            'Packaging: scripts/package.py; identical shared content across platforms\n')
    if platform_name.startswith('linux-'):
        architecture = 'AArch64' if platform_name == 'linux-arm64' else 'x86-64'
        info += f'Linkage: static ELF64 {architecture}; no PT_INTERP or DT_NEEDED\n'
    output.parent.mkdir(exist_ok=True)
    temporary = output.with_name(output.name + '.tmp')
    try:
        if platform_name == 'windows-amd64':
            with zipfile.ZipFile(temporary, 'w', compression=zipfile.ZIP_DEFLATED, compresslevel=6) as archive:
                archive.write(binary, arcname=f'{name}/{executable}')
                for relative, path in sorted(files.items()):
                    archive.write(path, arcname=f'{name}/{relative}')
                archive.writestr(f'{name}/BUILD-INFO.txt', info)
        else:
            with tarfile.open(temporary, 'w:gz') as archive:
                entry = archive.gettarinfo(str(binary), arcname=f'{name}/{executable}')
                entry.mode = 0o755
                with binary.open('rb') as stream:
                    archive.addfile(entry, stream)
                for relative, path in sorted(files.items()):
                    archive.add(path, arcname=f'{name}/{relative}')
                entry = tarfile.TarInfo(f'{name}/BUILD-INFO.txt')
                contents = info.encode('utf-8')
                entry.size, entry.mode = len(contents), 0o644
                archive.addfile(entry, io.BytesIO(contents))
        temporary.replace(output)
    finally:
        temporary.unlink(missing_ok=True)
    checksum = sha(output)
    output.with_name(output.name + '.sha256').write_text(f'{checksum}  {output.name}\n', encoding='utf-8', newline='\n')
    print(f'{output}\n{output.stat().st_size / 1024**2:.2f} MiB; SHA-256: {checksum}')
    return output


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', nargs='+', choices=('native', *PLATFORMS), default=['native'])
    parser.add_argument('--profile', choices=('generic', 'nbfeyy'), default='generic')
    args = parser.parse_args(argv)
    version = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['package']['version']
    selected = list(dict.fromkeys(native_platform() if p == 'native' else p for p in args.platform))
    for platform_name in selected:
        package(platform_name, args.profile, version)
