#!/usr/bin/env python3
"""Stage the pinned PDFium library and the licenses shipped with its binary."""
import argparse
import shutil
import tarfile
import tempfile
from pathlib import Path, PurePosixPath

from pinned_download import fetch

VERSION = '8125'
ARCHIVES = {
    'linux-x64': ('lib/libpdfium.so', 'e1c3ce6e270cb5e0c20816b379ad9f2c1309972697c505f508de92bf5e7d6659', 678551415),
    'linux-arm64': ('lib/libpdfium.so', '8b8818f2ec57d1b213d952ca6d7f0ffeca9d0110487d0e20ad83ba918bc92efa', 678551284),
    'mac-arm64': ('lib/libpdfium.dylib', '4939bd935ac83ddc09a3a4f038bc43a19cea1660316a3667f26cb07a070e139d', 678551432),
    'mac-x64': ('lib/libpdfium.dylib', '8a5193535b80c7215d8932f6647ae5097465b6dba2811602c21e120c2af112b0', 678551464),
    'win-x64': ('bin/pdfium.dll', '9a964261760cff52570aabf038ab346d3a5034dd8b30d0d5fe8861235d356b8b', 678551894),
}


def stage(platform, lib_dir, notices):
    library, expected, asset = ARCHIVES[platform]
    url = f'https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F{VERSION}/pdfium-{platform}.tgz'
    with tempfile.TemporaryDirectory(prefix='okilum-pdfium-') as scratch:
        archive = Path(scratch) / 'pdfium.tgz'
        fetch(url, expected, archive,
              fallback=f'https://api.github.com/repos/bblanchon/pdfium-binaries/releases/assets/{asset}')
        with tarfile.open(archive, 'r:gz') as bundle:
            lib_dir.mkdir(parents=True, exist_ok=True)
            notices.mkdir(parents=True, exist_ok=True)
            copied = set()
            for entry in bundle:
                path = PurePosixPath(entry.name)
                if not entry.isfile():
                    continue
                if entry.name == library:
                    destination = lib_dir / path.name
                elif path.parts == ('LICENSE',) or (len(path.parts) == 2 and path.parts[0] == 'licenses'):
                    destination = notices / path.name
                else:
                    continue
                # Write a fresh inode before replacement so a running app can
                # continue using the old mapped library.
                with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as output:
                    pending = Path(output.name)
                    try:
                        shutil.copyfileobj(bundle.extractfile(entry), output)
                        output.close()
                        pending.chmod(0o644)
                        pending.replace(destination)
                        copied.add(entry.name)
                    finally:
                        pending.unlink(missing_ok=True)
            if not {library, 'LICENSE', 'licenses/pdfium.txt'} <= copied:
                raise SystemExit('Incomplete PDFium archive')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('platform', choices=ARCHIVES)
    parser.add_argument('library_dir', type=Path)
    parser.add_argument('notices_dir', type=Path)
    args = parser.parse_args()
    stage(args.platform, args.library_dir, args.notices_dir)
