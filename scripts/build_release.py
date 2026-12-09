"""Build the same dual-role Rust executable once for each selected platform."""
import argparse
import os
import subprocess

from release_package import native_platform
from release_support import ROOT, TARGETS, PLATFORMS


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', nargs='+', choices=('native', *PLATFORMS), default=['native'])
    parser.add_argument('--tests', action='store_true', help='Also build test executables for platform verification')
    args = parser.parse_args()
    selected = list(dict.fromkeys(native_platform() if p == 'native' else p for p in args.platform))
    env = os.environ.copy()
    local_tools = ROOT / 'target/linux-build-tools/bin'
    if local_tools.is_dir():
        env['PATH'] = str(local_tools) + os.pathsep + env.get('PATH', '')
    for platform_name in selected:
        linux = platform_name.startswith('linux-')
        command = ['cargo', 'zigbuild' if linux and native_platform() != platform_name else 'build',
                   '--release', '--locked', '--bin', 'tcpudp-http-tunnel']
        if linux:
            command += ['--target', TARGETS[platform_name]]
        elif native_platform() != platform_name:
            raise SystemExit(f'{platform_name} builds require a matching native build host')
        if args.tests:
            command += ['--tests']
        build_env = env.copy()
        if linux and native_platform() == platform_name:
            build_env.setdefault(f'CARGO_TARGET_{TARGETS[platform_name].upper().replace("-", "_")}_LINKER', 'musl-gcc')
            build_env.setdefault(f'CC_{TARGETS[platform_name].replace("-", "_")}', 'musl-gcc')
        if platform_name == 'windows-amd64' and 'target-feature=+crt-static' not in build_env.get('RUSTFLAGS', ''):
            build_env['RUSTFLAGS'] = (build_env.get('RUSTFLAGS', '') + ' -C target-feature=+crt-static').strip()
        print(f'Building {platform_name}: one tcpudp-http-tunnel for both roles', flush=True)
        subprocess.run(command, cwd=ROOT, env=build_env, check=True)


if __name__ == '__main__':
    main()
