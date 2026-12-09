"""Package exactly one executable per platform; keep configuration and docs in the repository."""
import argparse
import hashlib
import platform
import subprocess
import tarfile
import tomllib
import zipfile

from release_support import ROOT, PLATFORMS, binary_path, verify_executable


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


def package(platform_name, version):
    binary = binary_path(platform_name)
    verify_executable(binary.read_bytes(), platform_name)
    verification = ROOT / 'target' / f'{platform_name}-verification.txt'
    if not verification.exists() or f'Binary SHA-256: {sha(binary)}' not in verification.read_text(encoding='utf-8').splitlines():
        raise SystemExit(f'Run scripts/verify_release_package.py --platform {platform_name} --binary {binary} before packaging')
    if f'tcpudp-http-tunnel {version}' not in verification.read_text(encoding='utf-8').splitlines():
        raise SystemExit('The verified binary does not match the release version')
    if native_platform() == platform_name and subprocess.check_output([str(binary), '--version'], text=True).strip() != f'tcpudp-http-tunnel {version}':
        raise SystemExit('Build the current version before packaging')
    extension = '.zip' if platform_name == 'windows-amd64' else '.tar.gz'
    output = ROOT / 'dist' / f'tcpudp-http-tunnel-{version}-{platform_name}{extension}'
    if output.exists():
        raise SystemExit(f'Refusing to overwrite an existing release: {output}')
    executable = 'tcpudp-http-tunnel.exe' if platform_name == 'windows-amd64' else 'tcpudp-http-tunnel'
    output.parent.mkdir(exist_ok=True)
    temporary = output.with_name(output.name + '.tmp')
    try:
        if platform_name == 'windows-amd64':
            with zipfile.ZipFile(temporary, 'w', compression=zipfile.ZIP_DEFLATED, compresslevel=6) as archive:
                archive.write(binary, arcname=executable)
        else:
            with tarfile.open(temporary, 'w:gz') as archive:
                entry = archive.gettarinfo(str(binary), arcname=executable)
                entry.mode = 0o755
                entry.uid = entry.gid = 0
                entry.uname = entry.gname = ''
                with binary.open('rb') as stream:
                    archive.addfile(entry, stream)
        temporary.replace(output)
    finally:
        temporary.unlink(missing_ok=True)
    checksum = sha(output)
    # Internal CI integrity check; neither this sidecar nor validation logs are published.
    output.with_name(output.name + '.sha256').write_text(f'{checksum}  {output.name}\n', encoding='utf-8', newline='\n')
    print(f'{output}\n{output.stat().st_size / 1024**2:.2f} MiB; SHA-256: {checksum}')
    return output


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', nargs='+', choices=('native', *PLATFORMS), default=['native'])
    args = parser.parse_args(argv)
    version = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['package']['version']
    selected = list(dict.fromkeys(native_platform() if p == 'native' else p for p in args.platform))
    for platform_name in selected:
        package(platform_name, version)
