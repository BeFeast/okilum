#!/usr/bin/env python3
"""Write the committed Windows shortcut (`.lnk`) fixtures for #4164.

The files follow MS-SHLLINK as Explorer writes them: a 76-byte header, a
placeholder LinkTargetIDList (skipped by readers), a LinkInfo with a VolumeID
and a local base path (or a CommonNetworkRelativeLink for a share), and
Unicode StringData with the relative path and working directory. Output is
byte-for-byte deterministic: all times, sizes and serials are fixed.

    python3 scripts/fixtures/make-shell-links.py

rewrites every fixture; `git diff --exit-code` then proves the committed files
match this generator.
"""
from pathlib import Path
import struct

ROOT = Path(__file__).resolve().parents[2]
UNIT = ROOT / 'crates/okilum-core/tests/fixtures/shell_link'
VAULT = ROOT / 'tests/fixtures/verify-vault-shell-link'

CLSID = bytes.fromhex('0114020000000000c000000000000046')
HAS_ID_LIST, HAS_LINK_INFO, HAS_RELATIVE_PATH, HAS_WORKING_DIR, IS_UNICODE = 0x1, 0x2, 0x8, 0x10, 0x80
FILE_ATTRIBUTE_ARCHIVE = 0x20
FIXED_TIME = 0x01DB_5A1C_0000_0000  # 2024-12-21, any constant keeps output stable


def header(flags):
    return struct.pack('<I16sIIQQQIiIHHII', 0x4C, CLSID, flags, FILE_ATTRIBUTE_ARCHIVE,
                       FIXED_TIME, FIXED_TIME, FIXED_TIME, 0, 0, 1, 0, 0, 0, 0)


def id_list():
    # One opaque item; readers skip the whole list by its size.
    item = struct.pack('<H', 4 + 2) + b'\x1f\x50' + b'\x00\x00'
    body = item + b'\x00\x00'
    return struct.pack('<H', len(body)) + body


def string_data(text):
    units = text.encode('utf-16-le')
    return struct.pack('<H', len(units) // 2) + units


def link_info_local(base, suffix=''):
    volume = struct.pack('<IIII', 0x11, 3, 0x1234ABCD, 0x10) + b'\x00'  # DRIVE_FIXED, empty label
    header_size = 0x1C
    volume_offset = header_size
    base_offset = volume_offset + len(volume)
    base_bytes = base.encode('ascii') + b'\x00'
    suffix_offset = base_offset + len(base_bytes)
    suffix_bytes = suffix.encode('ascii') + b'\x00'
    size = suffix_offset + len(suffix_bytes)
    return struct.pack('<IIIIIII', size, header_size, 0x1, volume_offset, base_offset, 0,
                       suffix_offset) + volume + base_bytes + suffix_bytes


def link_info_network(net_name, suffix):
    net = net_name.encode('ascii') + b'\x00'
    common = struct.pack('<IIIII', 0x14 + len(net), 0x2, 0x14, 0, 0x00020000) + net  # WNNC_NET_LANMAN
    header_size = 0x1C
    common_offset = header_size
    suffix_offset = common_offset + len(common)
    suffix_bytes = suffix.encode('ascii') + b'\x00'
    size = suffix_offset + len(suffix_bytes)
    return struct.pack('<IIIIIII', size, header_size, 0x2, 0, 0, common_offset,
                       suffix_offset) + common + suffix_bytes


def shortcut(info=None, relative=None, working=None):
    flags = HAS_ID_LIST | IS_UNICODE
    flags |= HAS_LINK_INFO if info else 0
    flags |= HAS_RELATIVE_PATH if relative is not None else 0
    flags |= HAS_WORKING_DIR if working is not None else 0
    out = header(flags) + id_list() + (info or b'')
    if relative is not None:
        out += string_data(relative)
    if working is not None:
        out += string_data(working)
    return out + b'\x00\x00\x00\x00'  # TerminalBlock


FIXTURES = {
    # Explorer-style: absolute C:\ path plus relative path to a sibling folder.
    UNIT / 'local-and-relative.lnk': shortcut(
        link_info_local('C:\\Vault\\', 'notes\\Target.md'), '.\\notes\\Target.md', 'C:\\Vault\\notes'),
    # Relative path only (no LinkInfo), as after a vault was synced elsewhere.
    UNIT / 'relative-only.lnk': shortcut(None, '.\\notes\\Target.md'),
    # A relative path that names nothing.
    UNIT / 'broken.lnk': shortcut(link_info_local('C:\\Gone\\Missing.md'), '..\\Gone\\Missing.md'),
    # A program: must never be launched.
    UNIT / 'program.lnk': shortcut(link_info_local('C:\\Windows\\System32\\', 'calc.exe'),
                                   '.\\notes\\tool.exe'),
    # A folder.
    UNIT / 'folder.lnk': shortcut(None, '.\\notes'),
    # A network share: never touched.
    UNIT / 'unc.lnk': shortcut(link_info_network('\\\\fileserver\\team', 'Plan.md')),
    # Acceptance vault (#4164): a shortcut beside the note folder.
    VAULT / 'Plan shortcut.lnk': shortcut(
        link_info_local('C:\\Vault\\', 'archive\\Plan.md'), '.\\archive\\Plan.md', 'C:\\Vault\\archive'),
    VAULT / 'Broken shortcut.lnk': shortcut(link_info_local('C:\\Gone\\Missing.md'), '.\\gone\\Missing.md'),
    VAULT / 'Tool shortcut.lnk': shortcut(None, '.\\archive\\tool.exe'),
}


def main():
    for path, data in FIXTURES.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        print(f'{path.relative_to(ROOT)}: {len(data)} bytes')


if __name__ == '__main__':
    main()
