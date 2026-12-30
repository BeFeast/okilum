#!/usr/bin/env python3
"""Compile and verify the D3D11 bytecode required by GPUI 0.3.0 Windows builds."""
import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import subprocess
import sys

MODULES = (
    'quad', 'opaque_quad', 'shadow', 'path_tile', 'underline',
    'monochrome_sprite', 'subpixel_sprite', 'polychrome_sprite',
)
STAGES = (('vertex', 'vs'), ('fragment', 'ps'))
VERSION = '0.3.0'


def find_fxc():
    if override := os.getenv('GPUI_FXC_PATH'):
        return Path(override)
    roots = Path(os.environ['ProgramFiles(x86)']) / 'Windows Kits' / '10' / 'bin'
    candidates = [path for path in roots.glob('10.*/x64/fxc.exe') if path.is_file()]
    if not candidates:
        raise ValueError('No x64 fxc.exe found in the Windows SDK')
    return max(candidates, key=lambda path: tuple(map(int, path.parents[1].name.split('.'))))


def compile_shaders(product, output):
    manifest = json.loads((product / 'scripts/gpui-0.3.0/manifest.json').read_text())
    renderer = next(entry for entry in manifest['crates']
                    if entry['package'] == 'gpui_renderer_d3d11')
    if renderer['version'] != VERSION:
        raise ValueError('Recheck shader entry points and profiles for this GPUI release')
    fxc = find_fxc()
    source = product / renderer['generated_path'] / 'src/shaders.hlsl'
    output.mkdir(parents=True, exist_ok=True)
    for module in MODULES:
        for entry, stage in STAGES:
            subprocess.run([
                str(fxc), '/nologo', '/T', f'{stage}_4_1', '/E', f'{module}_{entry}',
                '/O3', '/Fo', str(output / f'{module}_{stage}.cso'), str(source),
            ], check=True)
    (output / 'hlsl.sha256').write_text(hashlib.sha256(source.read_bytes()).hexdigest() + '\n')
    verify(output, source)


def verify(directory, source, executable=None):
    actual = hashlib.sha256(source.read_bytes()).hexdigest()
    if (directory / 'hlsl.sha256').read_text().strip() != actual:
        raise ValueError('Compiled shaders do not match the product HLSL source')
    shaders = {}
    for module in MODULES:
        for _, stage in STAGES:
            name = f'{module}_{stage}.cso'
            bytecode = (directory / name).read_bytes()
            if len(bytecode) < 32 or bytecode[:4] != b'DXBC':
                raise ValueError(f'{name} is missing D3D11 bytecode')
            shaders[name] = bytecode
    if executable:
        with executable.open('rb') as fp, mmap.mmap(fp.fileno(), 0, access=mmap.ACCESS_READ) as data:
            for name, bytecode in shaders.items():
                if data.find(bytecode) < 0:
                    raise ValueError(f'{executable.name} does not embed {name}')
    print(f'Verified {len(shaders)} D3D11 shaders for HLSL sha256 {actual}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    compile_command = commands.add_parser('compile')
    compile_command.add_argument('product', type=Path)
    compile_command.add_argument('directory', type=Path)
    verify_command = commands.add_parser('verify')
    verify_command.add_argument('directory', type=Path)
    verify_command.add_argument('source', type=Path)
    verify_command.add_argument('--exe', type=Path)
    args = parser.parse_args()
    try:
        if args.command == 'compile':
            compile_shaders(args.product, args.directory)
        else:
            verify(args.directory, args.source, args.exe)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f'Windows shader validation failed: {error}')


if __name__ == '__main__':
    main()
