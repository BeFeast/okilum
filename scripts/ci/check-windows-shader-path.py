#!/usr/bin/env python3
"""Check GPUI's compile-time shader directory in the linked Windows executable."""
import mmap
from pathlib import Path
import re
import sys


# The DirectX renderer stores the manifest directory separately from "src/"
# and the shader filenames. Source locations ending in .rs are unrelated.
ABSOLUTE_SHADER_ROOT = re.compile(
    rb'(?:[a-z]:[\\/]|\\\\)(?:[^\x00-\x1f"<>:|?*]+[\\/])?'
    rb'(?:gpui_renderer_d3d11(?:-[\d.]+)?|gpui-shaders)(?=[\x00-\x1f]|$)',
    re.IGNORECASE,
)


def check(executable: Path) -> None:
    with executable.open('rb') as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as data:
        if ABSOLUTE_SHADER_ROOT.search(data):
            raise ValueError('executable embeds an absolute GPUI runtime shader directory')
        if data.find(b'gpui-shaders') == -1:
            raise ValueError('executable lacks the packaged GPUI runtime shader directory')


if __name__ == '__main__':
    try:
        check(Path(sys.argv[1]))
    except (OSError, ValueError) as error:
        sys.exit(f'Windows shader path check failed: {error}')
    print('Windows executable uses the packaged GPUI shader directory')
