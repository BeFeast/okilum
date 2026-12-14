#!/usr/bin/env python3
"""Generate synthetic fixtures for #3368 and #3430 (pikepdf 10.18.3)."""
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
import zipfile
from pathlib import Path


def run_with_pikepdf():
    uv_version = '0.10.12'
    pins = {
        ('Linux', 'x86_64'): ('x86_64-unknown-linux-gnu', 'ec72570c9d1f33021aa80b176d7baba390de2cfeb1abcbefca346d563bf17484'),
        ('Linux', 'aarch64'): ('aarch64-unknown-linux-gnu', '0ed7d20f49f6b9b60d45fdfcac28f3ac01a671a6ef08672401ed2833423fea2a'),
        ('Darwin', 'arm64'): ('aarch64-apple-darwin', 'ae738b5661a900579ec621d3918c0ef17bdec0da2a8a6d8b161137cd15f25414'),
        ('Darwin', 'x86_64'): ('x86_64-apple-darwin', '17443e293f2ae407bb2d8d34b875ebfe0ae01cf1296de5647e69e7b2e2b428f0'),
        ('Windows', 'AMD64'): ('x86_64-pc-windows-msvc', '4c1d55501869b3330d4aabf45ad6024ce2367e0f3af83344395702d272c22e88'),
    }
    with tempfile.TemporaryDirectory(prefix='okilum-pdf-fixture-') as scratch:
        uv = shutil.which('uv')
        if uv is None:
            host = (platform.system(), platform.machine())
            if host not in pins:
                raise SystemExit('Install uv or pikepdf 10.18.3 to generate PDF fixtures')
            platform_suffix, digest = pins[host]
            windows = host[0] == 'Windows'
            package = f'uv-{platform_suffix}'
            ext = 'zip' if windows else 'tar.gz'
            url = f'https://github.com/astral-sh/uv/releases/download/{uv_version}/{package}.{ext}'
            with urllib.request.urlopen(url, timeout=60) as response:
                data = response.read()
            if hashlib.sha256(data).hexdigest() != digest:
                raise SystemExit('Fixture runner checksum mismatch')
            uv = Path(scratch) / ('uv.exe' if windows else 'uv')
            if windows:
                with zipfile.ZipFile(io.BytesIO(data)) as archive:
                    uv.write_bytes(archive.read('uv.exe'))
            else:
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
from pikepdf import Array, Dictionary, Encryption, Name, Permissions, String

RESTRICTED = Permissions(
    print_lowres=False, print_highres=False, extract=False,
    modify_other=False, modify_annotation=False, modify_assembly=False, modify_form=False,
)


UNENCRYPTED = ('plain', 'plain-two-pages', 'images', 'outline', 'outline-large', 'form', 'signed', 'uncompressed', 'scan')

# #3430: a two-level outline whose entries use the three destination forms the
# viewer resolves: an explicit /Dest array (page index), a named destination
# looked up in the /Names /Dests tree, and a /GoTo action. "Part One" starts
# closed (negative /Count), as in a typical book.
OUTLINE = [
    ('Preface', 0, []),
    ('Part One Foundations', 1, [
        ('Chapter Alpha', ('goto', 1), []),
        ('Chapter Bravo', ('named', 'bravo', 2), []),
    ]),
    ('Appendix Zulu', 3, []),
]


def large_outline(pages):
    """30 closed parts of 20 chapters: 630 entries over `pages` pages."""
    parts, per_part = 30, 20
    step = pages // (parts * per_part)
    return [
        (f'Part {p + 1:02d}', p * per_part * step,
         [(f'Section {p + 1:02d}.{c + 1:02d}', (p * per_part + c) * step, []) for c in range(per_part)])
        for p in range(parts)
    ]


def add_outline(pdf, entries):
    pages = pdf.pages
    named = []

    def dest(index):
        return Array([pages[index].obj, Name.XYZ, 0, 792, 0])

    def build(parent, items):
        nodes = []
        for title, target, children in items:
            node = pdf.make_indirect(Dictionary(Title=String(title), Parent=parent))
            if isinstance(target, int):
                node.Dest = dest(target)
            elif target[0] == 'goto':
                node.A = Dictionary(S=Name.GoTo, D=dest(target[1]))
            else:
                named.append((target[1], target[2]))
                node.Dest = String(target[1])
            if children:
                kids = build(node, children)
                node.First, node.Last = kids[0], kids[-1]
                node.Count = -len(kids)
            nodes.append(node)
        for prev, nxt in zip(nodes, nodes[1:]):
            prev.Next, nxt.Prev = nxt, prev
        return nodes

    root = pdf.make_indirect(Dictionary(Type=Name.Outlines))
    top = build(root, entries)
    root.First, root.Last, root.Count = top[0], top[-1], len(top)
    pdf.Root.Outlines = root
    pdf.Root.PageMode = Name.UseOutlines
    if named:
        flat = Array()
        for name, index in sorted(named):
            flat.append(String(name))
            flat.append(dest(index))
        pdf.Root.Names = Dictionary(Dests=Dictionary(Names=flat))


def add_form(pdf, font):
    page = pdf.pages[0]
    appearance = pdf.make_stream(
        b'BT /Helv 24 Tf 4 12 Td (Initial) Tj ET',
        Type=Name.XObject, Subtype=Name.Form, BBox=Array([0, 0, 300, 50]),
        Resources=Dictionary(Font=Dictionary(Helv=font)),
    )
    widget = pdf.make_indirect(Dictionary(
        Type=Name.Annot, Subtype=Name.Widget, FT=Name.Tx,
        T=String('Full Name'), V=String('Initial'), DA=String('/Helv 24 Tf 0 g'),
        Rect=Array([72, 600, 372, 650]), F=4, P=page.obj,
        AP=Dictionary(N=appearance),
    ))
    page.Annots = Array([widget])
    pdf.Root.AcroForm = Dictionary(
        Fields=Array([widget]), DA=String('/Helv 24 Tf 0 g'),
        DR=Dictionary(Font=Dictionary(Helv=font)),
    )


def write_fixture(target, variant):
    with pikepdf.Pdf.new() as pdf:
        font = pdf.make_indirect(Dictionary(Type=Name.Font, Subtype=Name.Type1, BaseFont=Name.Helvetica))
        page_total = {'outline-large': 600, 'outline': 4, 'plain-two-pages': 2, 'uncompressed': 2, 'scan': 2}.get(variant, 3)
        for page_no in range(1, page_total + 1):
            resources = Dictionary(Font=Dictionary(F1=font))
            image_draw = b''
            ocr_layer = b''
            if variant == 'images' and page_no == 1:
                image = pdf.make_stream(bytes([255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]),
                                        Type=Name.XObject, Subtype=Name.Image, Width=2, Height=2,
                                        ColorSpace=Name.DeviceRGB, BitsPerComponent=8)
                resources.XObject = Dictionary(Im1=image)
                image_draw = b'\nq 80 0 0 80 72 580 cm /Im1 Do Q'
            elif variant == 'uncompressed' and page_no == 1:
                # 256x256 uncompressed RGB image (196,608 bytes) that compresses losslessly with FlateDecode.
                row = bytes([40, 90, 180] * 128 + [220, 230, 240] * 128)
                image = pdf.make_stream(row * 256,
                                        Type=Name.XObject, Subtype=Name.Image, Width=256, Height=256,
                                        ColorSpace=Name.DeviceRGB, BitsPerComponent=8)
                resources.XObject = Dictionary(Im1=image)
                image_draw = b'\nq 120 0 0 120 72 540 cm /Im1 Do Q'
            elif variant == 'scan':
                # High-resolution (~200 dpi) Flate-compressed opaque RGB scan image with
                # per-pixel paper grain (incompressible by Flate, highly compressible by
                # 150 dpi JPEG 75), paired with an invisible (3 Tr) OCR text layer.
                import random
                width, height = 600, 800
                rng = random.Random(3884 + page_no)
                paper_table = bytes(208 + (i & 0x1F) for i in range(256))
                ink_table = bytes(32 + (i & 0x0F) for i in range(256))
                raw = bytearray(rng.randbytes(width * height * 3).translate(paper_table))
                # Overlay horizontal dark bands resembling scanned lines of text.
                for y in range(60, height - 60):
                    if (y % 48) in (10, 11, 12, 13, 14):
                        start = (y * width + 80) * 3
                        end = (y * width + width - 80) * 3
                        raw[start:end] = bytes(raw[start:end]).translate(ink_table)
                image = pdf.make_stream(bytes(raw),
                                        Type=Name.XObject, Subtype=Name.Image, Width=width, Height=height,
                                        ColorSpace=Name.DeviceRGB, BitsPerComponent=8)
                resources.XObject = Dictionary(Im1=image)
                # Displayed at 216x288 pt (3x4 in => 200 dpi).
                image_draw = b'\nq 216 0 0 288 198 280 cm /Im1 Do Q'
                ocr_layer = f'\nBT /F1 14 Tf 3 Tr 198 540 Td (Invisible OCR text page {page_no}) Tj ET'.encode()
            padding = (b'\n% ' + b'X' * 72) * 400 if variant == 'uncompressed' else b''
            content = pdf.make_stream(
                f'BT /F1 24 Tf 72 700 Td (Okilum sample page {page_no}) Tj ET'.encode() + image_draw + ocr_layer + padding
            )
            pdf.pages.append(pikepdf.Page(Dictionary(
                Type=Name.Page, MediaBox=Array([0, 0, 612, 792]),
                Resources=resources, Contents=content,
            )))
        settings = {
            'a': dict(R=6),
            'b': dict(R=3, user='', aes=False, metadata=False, allow=RESTRICTED),
            'c': dict(R=4),
            'd': dict(R=6, owner=''),
            'e': dict(R=3, aes=False, metadata=False),
            'f': dict(R=4),
        }
        if variant == 'outline':
            add_outline(pdf, OUTLINE)
        elif variant == 'outline-large':
            add_outline(pdf, large_outline(page_total))
        elif variant == 'form':
            add_form(pdf, font)
        elif variant == 'signed':
            # A synthetic signature marker, matching the core refusal fixture.
            # Keep it outside AcroForm so the signature refusal can be reached.
            pdf.Root.Perms = Dictionary(DocMDP=pdf.make_indirect(Dictionary(
                Type=Name.Sig, ByteRange=Array([0, 1, 2, 3]), Contents=String('synthetic'),
            )))
        options = dict(user='user123', owner='owner123')
        options.update(settings.get(variant, {}))
        pdf.save(
            target, encryption=False if variant in UNENCRYPTED else Encryption(**options),
            object_stream_mode=pikepdf.ObjectStreamMode.disable,
            compress_streams=(variant != 'uncompressed'),
        )
    if variant == 'e':
        content = target.read_bytes()
        trailer = content.rindex(b'trailer <<') + len(b'trailer <<')
        target.write_bytes(content[:trailer] + b' /XRefStm 40' + content[trailer:])
    if variant == 'f':
        target.write_bytes(b'$BOP$' + target.read_bytes())


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('variant', choices=[*UNENCRYPTED, *'abcdef', 'matrix'])
    cli.add_argument('target', type=Path)
    args = cli.parse_args()
    if args.variant == 'matrix':
        args.target.mkdir(parents=True, exist_ok=True)
        for variant in ['plain', *'abcdef']:
            write_fixture(args.target / f'{variant}.pdf', variant)
    else:
        write_fixture(args.target, args.variant)
