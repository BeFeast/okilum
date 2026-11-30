#!/usr/bin/env python3
"""Generate synthetic fixtures for #3368 (pikepdf 10.18.3)."""
import argparse
import hashlib
import io
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path


def run_with_pikepdf():
    uv_version = '0.10.12'
    pins = {
        'x86_64': 'ec72570c9d1f33021aa80b176d7baba390de2cfeb1abcbefca346d563bf17484',
        'aarch64': '0ed7d20f49f6b9b60d45fdfcac28f3ac01a671a6ef08672401ed2833423fea2a',
    }
    with tempfile.TemporaryDirectory(prefix='okilum-pdf-fixture-') as scratch:
        uv = shutil.which('uv')
        if uv is None:
            arch = platform.machine()
            if platform.system() != 'Linux' or arch not in pins:
                raise SystemExit('Install uv or pikepdf 10.18.3 to generate PDF fixtures')
            package = f'uv-{arch}-unknown-linux-gnu'
            url = f'https://github.com/astral-sh/uv/releases/download/{uv_version}/{package}.tar.gz'
            with urllib.request.urlopen(url, timeout=60) as response:
                data = response.read()
            if hashlib.sha256(data).hexdigest() != pins[arch]:
                raise SystemExit('Fixture runner checksum mismatch')
            uv = Path(scratch) / 'uv'
            with tarfile.open(fileobj=io.BytesIO(data)) as archive:
                uv.write_bytes(archive.extractfile(f'{package}/uv').read())
            uv.chmod(0o700)
        subprocess.run([uv, 'run', '--no-project', '--with', 'pikepdf==10.18.3',
                        'python', *sys.argv], check=True)


try:
    import pikepdf
except ModuleNotFoundError:
    if __name__ != '__main__':
        raise
    run_with_pikepdf()
    sys.exit(0)
from pikepdf import Array, Dictionary, Encryption, Name, Permissions

RESTRICTED = Permissions(
    print_lowres=False, print_highres=False, extract=False,
    modify_other=False, modify_annotation=False, modify_assembly=False, modify_form=False,
)


def write_fixture(target, variant):
    with pikepdf.Pdf.new() as pdf:
        font = pdf.make_indirect(Dictionary(Type=Name.Font, Subtype=Name.Type1, BaseFont=Name.Helvetica))
        for page_no in range(1, 4):
            content = pdf.make_stream(
                f'BT /F1 24 Tf 72 700 Td (Okilum sample page {page_no}) Tj ET'.encode()
            )
            pdf.pages.append(pikepdf.Page(Dictionary(
                Type=Name.Page, MediaBox=Array([0, 0, 612, 792]),
                Resources=Dictionary(Font=Dictionary(F1=font)), Contents=content,
            )))
        settings = {
            'a': dict(R=6),
            'b': dict(R=3, user='', aes=False, metadata=False, allow=RESTRICTED),
            'c': dict(R=4),
            'd': dict(R=6, owner=''),
            'e': dict(R=3, aes=False, metadata=False),
            'f': dict(R=4),
        }
        options = dict(user='user123', owner='owner123')
        options.update(settings.get(variant, {}))
        pdf.save(
            target, encryption=False if variant == 'plain' else Encryption(**options),
            object_stream_mode=pikepdf.ObjectStreamMode.disable,
        )
    if variant == 'e':
        content = target.read_bytes()
        trailer = content.rindex(b'trailer <<') + len(b'trailer <<')
        target.write_bytes(content[:trailer] + b' /XRefStm 40' + content[trailer:])
    if variant == 'f':
        target.write_bytes(b'$BOP$' + target.read_bytes())


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('variant', choices=['plain', *'abcdef', 'matrix'])
    cli.add_argument('target', type=Path)
    args = cli.parse_args()
    if args.variant == 'matrix':
        args.target.mkdir(parents=True, exist_ok=True)
        for variant in ['plain', *'abcdef']:
            write_fixture(args.target / f'{variant}.pdf', variant)
    else:
        write_fixture(args.target, args.variant)
