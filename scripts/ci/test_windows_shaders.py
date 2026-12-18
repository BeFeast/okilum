"""Reject the empty cross-build placeholders before shipping the executable."""
import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name('windows-shaders.py')


class WindowsShaderTests(unittest.TestCase):
    def test_only_complete_matching_bytecode_passes(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            source = root / 'shaders.hlsl'
            source.write_bytes(b'test shader source')
            (root / 'hlsl.sha256').write_text(hashlib.sha256(source.read_bytes()).hexdigest())
            shaders = {}
            for name in ('quad', 'opaque_quad', 'shadow', 'path_tile', 'underline',
                         'monochrome_sprite', 'subpixel_sprite', 'polychrome_sprite'):
                for stage in ('vs', 'ps'):
                    path = root / f'{name}_{stage}.cso'
                    shaders[path] = b'DXBC' + path.name.encode().ljust(64, b'\0')
                    path.write_bytes(shaders[path])
            executable = root / 'okilum.exe'
            executable.write_bytes(b'MZ' + b''.join(shaders.values()))
            command = [sys.executable, str(SCRIPT), 'verify', str(root), str(source),
                       '--exe', str(executable)]

            def check(error=None):
                result = subprocess.run(command, capture_output=True, text=True)
                if error is None:
                    self.assertEqual(0, result.returncode, result.stderr)
                else:
                    self.assertEqual(1, result.returncode)
                    self.assertIn(error, result.stderr)

            check()
            quad = root / 'quad_vs.cso'
            quad.write_bytes(b'')
            check('quad_vs.cso is missing D3D11 bytecode')
            quad.write_bytes(shaders[quad])
            executable.write_bytes(executable.read_bytes().replace(shaders[quad], b''))
            check('does not embed quad_vs.cso')
            source.write_bytes(b'different shader source')
            check('do not match the product HLSL source')
