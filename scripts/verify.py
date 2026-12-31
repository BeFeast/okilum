#!/usr/bin/env python3
"""Small data-driven Linux acceptance runner, using the existing Wayland rig."""
import argparse
import base64
from contextlib import ExitStack, contextmanager
from datetime import datetime, timedelta, timezone
import errno
import hashlib
import io
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unicodedata
from urllib.parse import quote
from urllib.request import urlopen
from zoneinfo import ZoneInfo

ROOT = Path(__file__).resolve().parent.parent
MAX_STDOUT_BYTES = 4096
# `kind: local` fixtures travel to the rig inside the evidence directory under
# this name and are removed after the run; main() sets the in-run location.
LOCAL_MEDIA_DIRNAME = 'local-media'
LOCAL_MEDIA_ROOT = None


def _utf8_tail(text, max_bytes):
    if max_bytes <= 0 or not text:
        return ''
    raw = text.encode('utf-8')
    if len(raw) <= max_bytes:
        return text
    sliced = raw[-max_bytes:]
    idx = 0
    while idx < len(sliced) and (sliced[idx] & 0xC0) == 0x80:
        idx += 1
    decoded = sliced[idx:].decode('utf-8', 'replace')
    nl = decoded.find('\n')
    if 0 <= nl < len(decoded) - 1:
        return decoded[nl + 1:]
    return decoded


def _read_tail_text(path, tail_bytes=65536):
    if not path.is_file():
        return ''
    size = path.stat().st_size
    with path.open('rb') as fh:
        if size > tail_bytes:
            fh.seek(-tail_bytes, os.SEEK_END)
        data = fh.read()
    idx = 0
    while idx < len(data) and (data[idx] & 0xC0) == 0x80:
        idx += 1
    return data[idx:].decode('utf-8', 'replace')


def format_verify_summary(scenario, exit_code, wall_seconds, output_dir, log_path, max_bytes=MAX_STDOUT_BYTES):
    status = 'PASS' if exit_code == 0 else 'FAIL'
    lines = [
        f'verify: scenario={scenario} status={status} exit_code={exit_code} wall_seconds={wall_seconds}',
        f'log={log_path}',
        f'Evidence: {output_dir}',
    ]
    result_path = output_dir / 'result.json'
    if result_path.is_file():
        try:
            res = json.loads(result_path.read_text(encoding='utf-8'))
            summary_parts = [
                f'passed={res.get("passed")}',
                f'host={res.get("host", "-")}',
                f'verify_seconds={res.get("verify_seconds", "-")}',
            ]
            if res.get('error'):
                summary_parts.append(f'error={res["error"]}')
            lines.append('result: ' + ' '.join(summary_parts))
        except (OSError, json.JSONDecodeError):
            pass
    header = '\n'.join(lines) + '\n'
    header_bytes = len(header.encode('utf-8'))
    if header_bytes >= max_bytes:
        raw = header.encode('utf-8')[:max_bytes]
        while raw and (raw[-1] & 0xC0) == 0x80:
            raw = raw[:-1]
        return raw.decode('utf-8', 'ignore')
    if exit_code == 0:
        return header
    tail_raw = _read_tail_text(log_path)
    if not tail_raw:
        return header
    marker = '... [tail of verify.log]\n'
    budget = max_bytes - header_bytes - len(marker.encode('utf-8'))
    if budget <= 0:
        return header
    tail = _utf8_tail(tail_raw, budget)
    return header + marker + tail


def command(*args, **kwargs):
    return subprocess.run(list(map(str, args)), check=True, **kwargs)


def capture(*args):
    return command(*args, capture_output=True, text=True).stdout


def require(condition, details):
    if not condition:
        raise AssertionError(details)


@contextmanager
def check_gate(step, check, result):
    """A named gate can fail while other rehearsal gates still produce evidence."""
    gate = step.get('gate')
    if gate:
        result.setdefault('gates', {}).setdefault(gate, True)
    try:
        yield
    except AssertionError as error:
        if not gate:
            raise
        check['error'] = str(error)
        result['gates'][gate] = False



def file_tree(*roots):
    """Path -> (kind, sha256, mtime_ns) for every entry under the roots."""
    tree = {}
    for top in roots:
        top = Path(top)
        if not top.exists():
            continue
        for directory, dirs, files in os.walk(top):
            for name in dirs + files:
                path = Path(directory) / name
                info = path.lstat()
                digest = ''
                if path.is_file() and not path.is_symlink():
                    digest = hashlib.sha256(path.read_bytes()).hexdigest()
                tree[str(path)] = ('dir' if name in dirs else 'file', digest, info.st_mtime_ns)
    return tree


def may_change(path, allowed, before):
    """The allowed folder, what is in it, and a parent that is new or got a new
    folder on the way to it (only its mtime: other entries are listed too)."""
    if path.is_relative_to(allowed):
        return True
    if not allowed.is_relative_to(path):
        return False
    step = path / allowed.relative_to(path).parts[0]
    return str(path) not in before or str(step) not in before


def run_cli_probes(rig, binary, specs, vault, root, output, result):
    """Headless CLI checks before the app starts (#3771): exit code, the JSON
    line on stdout, no window, and no file created or changed in the isolated
    home (state, recent history, caches) or in the vault, except below the
    folder a spec names in `may_change`."""
    result['cli'] = []
    for spec in specs:
        unknown = set(spec) - {'id', 'args', 'exit', 'json', 'max_seconds', 'may_change'}
        require(not unknown, f'Unknown cli keys: {unknown}')
        argv = [str(a).replace('{vault}', str(vault)).replace('{scratch}', str(root))
                for a in spec['args']]
        before = file_tree(root / 'home', vault)
        start = time.monotonic()
        try:
            completed = subprocess.run([binary, *argv], env=rig.env, capture_output=True,
                                       text=True, timeout=spec.get('max_seconds', 60))
        except subprocess.TimeoutExpired:
            raise AssertionError(f'{spec["id"]}: no exit within {spec.get("max_seconds", 60)} s')
        seconds = round(time.monotonic() - start, 3)
        (output / f'cli-{spec["id"]}.out').write_text(completed.stdout)
        (output / f'cli-{spec["id"]}.err').write_text(completed.stderr)
        lines = completed.stdout.strip().splitlines()
        try:
            report = json.loads(lines[-1]) if lines else None
        except json.JSONDecodeError:
            report = None
        after = file_tree(root / 'home', vault)
        changed = sorted(p for p in set(before) | set(after) if before.get(p) != after.get(p))
        if 'may_change' in spec:
            allowed = root / spec['may_change']
            changed = [p for p in changed if not may_change(Path(p), allowed, before)]
        for attempt in range(10):
            # A just-started headless sway can refuse its first IPC request.
            try:
                window = rig.window()
                break
            except subprocess.CalledProcessError:
                require(attempt < 9, f'{spec["id"]}: sway IPC is unavailable')
                time.sleep(.5)
        result['cli'].append({'id': spec['id'], 'args': argv, 'exit': completed.returncode,
                              'seconds': seconds, 'report': report, 'changed': changed,
                              'window': window})
        print(f'verify: cli {spec["id"]} exit={completed.returncode} seconds={seconds} '
              f'report={json.dumps(report)}', flush=True)
        require(completed.returncode == spec['exit'],
                f'{spec["id"]}: exit {completed.returncode}, expected {spec["exit"]}; '
                f'stdout={completed.stdout[-400:]!r} stderr={completed.stderr[-400:]!r}')
        for key, expected in spec.get('json', {}).items():
            require(isinstance(report, dict) and report.get(key) == expected,
                    f'{spec["id"]}: JSON {key}={None if report is None else report.get(key)!r}, '
                    f'expected {expected!r}')
        require(window is None, f'{spec["id"]}: a window appeared: {window}')
        require(not changed, f'{spec["id"]}: files changed: {changed[:10]}')


def trace_events(root):
    events = []
    for path in (root / 'home').rglob('reader-diagnostic.log'):
        for line in path.read_text().splitlines():
            try:
                events.append(json.loads(line))
            except json.JSONDecodeError:
                pass  # The diagnostic writer may be between writes.
    return events


# `FORCED_EXIT` in crates/okilum-shell-kit/src/quit_watchdog.rs.
FORCED_EXIT = 124


def quit_stalls(events):
    """Quits the app's own watchdog had to report (#4193)."""
    return [event for event in events if event.get('phase') == 'quit_stalled']


def check_quit(code, events, check):
    """Record any stall first, so that a failed quit keeps its diagnosis."""
    stalls = quit_stalls(events)
    if stalls:
        check['quit_stalled'] = stalls
        print(f'verify: quit stalled: {json.dumps(stalls)}', flush=True)
    require(code != FORCED_EXIT, 'App hung while quitting and its watchdog ended it')
    require(code == 0, f'App did not exit cleanly: {code}')


def pixels(path, region, expression):
    x, y, width, height = region
    # ImageMagick 7.1.1 also emits "list" before the numeric -fx readout.
    return float(capture('convert', path, '-crop', f'{width}x{height}+{x}+{y}',
                         '+repage', '-fx', expression, '-format', '%[fx:mean*w*h]', 'info:').splitlines()[-1])


def distinct_pixel_regions(path, rule):
    """Pairwise differing pixels between equally sized regions' `expression` masks."""
    masks = []
    for x, y, width, height in rule['regions']:
        mask = command('convert', path, '-crop', f'{width}x{height}+{x}+{y}',
                       '+repage', '-fx', rule['expression'], '-colorspace', 'Gray',
                       '-depth', '8', 'gray:-', capture_output=True).stdout
        # ImageMagick 7.1.1 also emits this diagnostic on stdout.
        mask = mask.removeprefix(b'list\n')
        require(any(mask) and len(mask) == width * height, {'empty_region': [x, y, width, height]})
        masks.append(mask)
    require(len({len(mask) for mask in masks}) == 1, 'Expected equally sized pixel regions')
    return [sum(a != b for a, b in zip(left, right))
            for i, left in enumerate(masks) for right in masks[i + 1:]]


def analyze_audio_pcm(raw_bytes, sample_rate=48000, channels=2, target_hz=None):
    """Analyze signed 16-bit LE interleaved PCM captured by the rig audio sink."""
    frame_bytes = 2 * channels
    frames = len(raw_bytes) // frame_bytes
    if frames == 0:
        metrics = {'bytes': len(raw_bytes), 'frames': 0, 'rms': 0.0, 'peak': 0.0}
        if target_hz is not None:
            metrics['tone_hz'] = float(target_hz)
            metrics['tone_ratio'] = 0.0
        return metrics
    trimmed = raw_bytes[:frames * frame_bytes]
    samples = struct.unpack(f'<{frames * channels}h', trimmed)
    mono = [
        sum(samples[i:i + channels]) / (channels * 32768.0)
        for i in range(0, len(samples), channels)
    ]
    power = sum(s * s for s in mono)
    rms = math.sqrt(power / frames)
    peak = max(abs(s) for s in mono)
    metrics = {
        'bytes': len(raw_bytes),
        'frames': frames,
        'rms': round(rms, 6),
        'peak': round(peak, 6),
    }
    if target_hz is not None:
        def goertzel_ratio(hz):
            omega = 2.0 * math.pi * float(hz) / sample_rate
            coeff = 2.0 * math.cos(omega)
            s1 = 0.0
            s2 = 0.0
            for sample in mono:
                s0 = sample + coeff * s1 - s2
                s2 = s1
                s1 = s0
            tone_power = (s1 * s1 + s2 * s2 - coeff * s1 * s2) * 2.0 / frames
            return round(min(1.0, max(0.0, (tone_power / power) if power > 1e-12 else 0.0)), 4)

        ratio = goertzel_ratio(target_hz)
        metrics['tone_hz'] = float(target_hz)
        metrics['tone_ratio'] = ratio
        if ratio < 0.5 and power > 1e-12:
            # Coarse zero-crossing estimate to help diagnose frequency mismatches.
            crossings = sum(1 for i in range(1, len(mono)) if mono[i - 1] <= 0.0 < mono[i])
            metrics['est_hz'] = round(crossings * sample_rate / len(mono), 1)
    return metrics


def text(path, region):
    x, y, width, height = region
    image = command('convert', path, '-crop', f'{width}x{height}+{x}+{y}',
                    '+repage', '-resize', '200%', 'png:-', capture_output=True).stdout
    return command('tesseract', 'stdin', 'stdout', '--psm', '6', input=image,
                   capture_output=True).stdout.decode()



def words(path, region):
    """OCR words with their boxes in screenshot pixels: [{text, left, top, right, bottom}]."""
    x, y, width, height = region
    image = command('convert', path, '-crop', f'{width}x{height}+{x}+{y}',
                    '+repage', '-resize', '200%', 'png:-', capture_output=True).stdout
    tsv = command('tesseract', 'stdin', 'stdout', '--psm', '6', 'tsv', input=image,
                  capture_output=True).stdout.decode()
    found = []
    for row in tsv.splitlines()[1:]:
        cols = row.split('\t')
        if len(cols) < 12 or not cols[11].strip():
            continue
        left, top, w, h = (int(v) // 2 for v in cols[6:10])
        found.append({'text': cols[11].strip(), 'left': x + left, 'top': y + top,
                      'right': x + left + w, 'bottom': y + top + h})
    return found


def word_gap(found, rule):
    """Distance from word `a` to word `b` (first exact OCR match each): on `axis: y`
    (default) top(b) - top(a), on `axis: x` left(b) - right(a). The name `@origin`
    is the top left corner of the screenshot, so that `b` has its place on screen."""
    def box(name):
        if name == '@origin':
            return {'left': 0, 'top': 0, 'right': 0, 'bottom': 0}
        match = next((w for w in found if w['text'].strip('.,:;') == name), None)
        require(match is not None, {'layout_missing_word': name, 'words': [w['text'] for w in found]})
        return match
    a, b = box(rule['a']), box(rule['b'])
    return b['left'] - a['right'] if rule.get('axis', 'y') == 'x' else b['top'] - a['top']


def check_word_pixels(path, found, rules, check):
    """`word_pixels:` colour counts over named words: {word, expression, min, max, below}.
    The region is the word's OCR box (first exact match after trimming punctuation),
    extended `below` pixels (default 8) to take in an underline. Every count is
    recorded, so a check under a word can be paired with a control word."""
    check['word_pixels'] = []
    for rule in rules:
        box = next((w for w in found if w['text'].strip('.,:;') == rule['word']), None)
        require(box is not None, {'word_pixels_missing': rule['word'],
                                  'words': [w['text'] for w in found]})
        below = int(rule.get('below', 8))
        region = [box['left'], box['top'], box['right'] - box['left'],
                  box['bottom'] - box['top'] + below]
        count = pixels(path, region, rule['expression'])
        check['word_pixels'].append({'word': rule['word'], 'region': region, 'pixels': count})
    for rule, entry in zip(rules, check['word_pixels']):
        require(rule.get('min', 0) <= entry['pixels'] <= rule.get('max', float('inf')), check)


def check_layout(found, rules, check, prior_words):
    """`layout:` rules over OCR boxes: {a, b, axis, min, max, more_than, less_than}.
    `more_than`/`less_than` compare with control * ratio + by. A comparison
    can name a prior layout step; otherwise it uses the current frame.
    Ratio defaults to 1, and by to 1 for an absolute lower bound or 0 otherwise.
    """
    check['layout'] = []
    for rule in rules:
        gap = word_gap(found, rule)
        entry = {'a': rule['a'], 'b': rule['b'], 'axis': rule.get('axis', 'y'), 'gap': gap}
        check['layout'].append(entry)
        if 'min' in rule:
            require(gap >= rule['min'], check)
        if 'max' in rule:
            require(gap <= rule['max'], check)
        if 'more_than' in rule:
            comparison = rule['more_than']
            base = word_gap(prior_words[comparison['step']] if 'step' in comparison else found,
                            comparison)
            entry['control_gap'] = base
            require(gap >= base * comparison.get('ratio', 1)
                    + comparison.get('by', 0 if 'ratio' in comparison else 1), check)
        if 'less_than' in rule:
            comparison = rule['less_than']
            base = word_gap(prior_words[comparison['step']] if 'step' in comparison else found,
                            comparison)
            entry['control_gap_less'] = base
            require(gap < base * comparison.get('ratio', 1) + comparison.get('by', 0), check)

SENTENCES = (
    'The river carried the morning light past the old stone bridge and into the quiet harbor.',
    'Mara opened her notebook and recorded the small changes that another traveler might overlook.',
    'Beyond the garden wall, a narrow path followed the fields toward a village among the hills.',
    'The keeper set a lantern beside the window while the last boat returned from the eastern shore.',
)
MIB = 1024 * 1024


def fixture_size(spec):
    return int(spec['bytes']) if 'bytes' in spec else int(float(spec['mib']) * MIB)


def _generate_markdown_lists_tables(spec, size, head, tail):
    """Exact-size Markdown stress fixture with thousands of list items and GFM tables."""
    chunks, used, section = [head], len(head), 1
    while True:
        remaining = size - used - len(tail)
        require(remaining >= 0, f'Fixture {spec["path"]} is smaller than its markers')
        if remaining == 0:
            break
        block = (
            f'## Section {section:05d}\n\n'
            f'- Bullet {section:05d}-01: **alpha** status with `token_{section:05d}`\n'
            f'  - Nested {section:05d}-02: river harbor light note\n'
            f'    - Deep {section:05d}-03: sub-item detail\n'
            f'- [x] Task {section:05d}-04: verified list item\n'
            f'- [ ] Task {section:05d}-05: pending list item\n'
            f'1. Ordered {section:05d}-06: first step in sequence\n'
            f'2. Ordered {section:05d}-07: second step in sequence\n'
            f'3. Ordered {section:05d}-08: third step in sequence\n\n'
            f'| Metric | Value | Status | Reference |\n'
            f'| --- | ---: | --- | --- |\n'
            f'| row-{section:05d}-1 | {section * 10 + 1} | ok | `ref_{section:05d}_a` |\n'
            f'| row-{section:05d}-2 | {section * 10 + 2} | ok | `ref_{section:05d}_b` |\n'
            f'| row-{section:05d}-3 | {section * 10 + 3} | warn | `ref_{section:05d}_c` |\n'
            f'| row-{section:05d}-4 | {section * 10 + 4} | ok | `ref_{section:05d}_d` |\n'
            f'| row-{section:05d}-5 | {section * 10 + 5} | ok | `ref_{section:05d}_e` |\n'
            f'| row-{section:05d}-6 | {section * 10 + 6} | ok | `ref_{section:05d}_f` |\n\n'
        )
        if remaining >= len(block):
            chunks.append(block)
            used += len(block)
            section += 1
            continue
        if remaining >= 4:
            filler_len = remaining - 3
            chunks.append('- ' + ('pad ' * (filler_len // 4 + 1))[:filler_len] + '\n')
        else:
            chunks.append('\n' * remaining)
        used += remaining
        break
    data = ''.join(chunks) + tail
    require(len(data) == size, f'Generated {len(data)} bytes, wanted {size}')
    return data.encode('ascii')


def _generate_markdown_paragraphs(spec, size, head, tail):
    """Exact-size headingless Markdown fixture: one short paragraph per block."""
    chunks, used, index = [head], len(head), 0
    while True:
        remaining = size - used - len(tail)
        require(remaining >= 0, f'Fixture {spec["path"]} is smaller than its markers')
        if remaining == 0:
            break
        length = remaining if remaining < 100 else 72
        if length < 4:
            chunks.append('\n' * length)
            used += length
            continue
        prefix = f'Paragraph {index:05d}: '
        body = ' '.join(SENTENCES[index % 4:] + SENTENCES[:index % 4])
        line = (prefix + body)[:length - 3] + '.\n\n'
        chunks.append(line)
        used += len(line)
        index += 1
    data = ''.join(chunks) + tail
    require(len(data) == size, f'Generated {len(data)} bytes, wanted {size}')
    return data.encode('ascii')


def generate_markdown(spec):
    """Exactly N ASCII bytes: `# first_line` opens it, `last_line` is the final line."""
    size = fixture_size(spec)
    head = f"# {spec.get('first_line', 'Generated note')}\n\n"
    tail = f"{spec['last_line']}\n" if 'last_line' in spec else ''
    style = spec.get('style', 'prose')
    if style == 'lists_tables':
        return _generate_markdown_lists_tables(spec, size, head, tail)
    if style == 'paragraphs':
        return _generate_markdown_paragraphs(spec, size, head, tail)
    require(style == 'prose', f'Unknown markdown fixture style: {style}')
    chunks, used, index = [head], len(head), 0
    while True:
        remaining = size - used - len(tail)
        require(remaining >= 0, f'Fixture {spec["path"]} is smaller than its markers')
        if remaining == 0:
            break
        if index % 40 == 0:
            heading = f'## Passage {index // 40 + 1:05d}\n\n'
            if remaining >= len(heading) + 12:
                chunks.append(heading)
                used += len(heading)
                remaining -= len(heading)
        # Whole paragraphs while room remains; the last one absorbs the exact remainder.
        length = remaining if remaining < 300 else 240
        if length < 4:  # too small for a paragraph: pad with blank lines
            chunks.append('\n' * length)
            used += length
            continue
        text = ' '.join(SENTENCES[index % 4:] + SENTENCES[:index % 4])
        text = (text * (length // len(text) + 1))[:length - 3] + '.\n\n'
        chunks.append(text)
        used += len(text)
        index += 1
    data = ''.join(chunks) + tail
    require(len(data) == size, f'Generated {len(data)} bytes, wanted {size}')
    return data.encode('ascii')


def generate_json(spec):
    """Exactly N ASCII bytes of a JSON array. The default uses one record per
    line. `numeric_line` makes a valid, space-free row. For record fixtures,
    `valid: false` inserts a trailing comma or a bare word (`error_at: middle`)."""
    size = fixture_size(spec)
    if spec.get('numeric_line'):
        # A long row with no whitespace boundaries for incremental shaping.
        opener = b'["latencyprobe",'
        remaining = size - len(opener) - len(b']\n')
        require(remaining > 0, f'Fixture {spec["path"]} too small')
        pairs, odd = divmod(remaining - 1, 2)
        return opener + b'1,' * pairs + (b'10' if odd else b'1') + b']\n'
    valid = spec.get('valid', True)
    if spec.get('single_line'):
        sep, opener = ',', '['
    else:
        sep, opener = ',\n', '[\n'
    closer = '\n]\n' if not spec.get('single_line') else ']\n'
    records, used, index = [], len(opener) + len(closer), 0
    while True:
        record = json.dumps({'id': index, 'name': f'record-{index:07d}', 'tags': ['alpha', 'beta', index % 7],
                             'note': SENTENCES[index % 4], 'nested': {'ok': True, 'ratio': index / 8}})
        if used + len(record) + len(sep) + 40 > size:
            break
        records.append(record)
        used += len(record) + len(sep)
        index += 1
    # The last record is padded to land on the exact size.
    pad = size - used - len('{"id": -1, "pad": ""}')
    require(pad >= 0, f'Fixture {spec["path"]} too small')
    records.append(json.dumps({'id': -1, 'pad': 'x' * pad}))
    body = sep.join(records)
    if not valid:
        if spec.get('error_at', 'end') == 'middle':
            at = body.find(sep, len(body) // 2)
            body = body[:at] + sep + 'broken' + body[at:]
            # keep the size exact by trimming the final record's padding
            body = body.replace('x' * (len('broken') + len(sep)), '', 1)
        else:
            body += ','
            body = body.replace('x', '', 1)
    data = (opener + body + closer).encode('ascii')
    require(len(data) == size, f'Generated {len(data)} bytes, wanted {size}')
    return data


def generate_tar_gz(spec):
    """Small synthetic `.tar.gz` archive built from `{path, text}` entries."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode='w:gz') as archive:
        for entry in spec.get('entries', ()):
            data = entry.get('text', '').encode('utf-8')
            info = tarfile.TarInfo(name=entry['path'])
            info.size = len(data)
            info.mtime = int(entry.get('mtime', 1730000000))
            archive.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def measure_video_fps(rig, rule):
    """Count distinct compositor samples in a changing video patch (logical pixels)."""
    x, y, w, h = rule['region']
    seen = set()
    samples = 0
    start = time.monotonic()
    while time.monotonic() - start < rule['seconds']:
        data = subprocess.check_output(
            ['grim', '-g', f'{x},{y} {w}x{h}', '-t', 'ppm', '-'], env=rig.env)
        seen.add(hashlib.sha256(data).digest())
        samples += 1
    elapsed = time.monotonic() - start
    return {'samples': samples, 'distinct': len(seen), 'seconds': elapsed,
            'fps': (len(seen) - 1) / elapsed}


def generate_video(spec, target):
    """Generate a small synthetic two-color video (red -> green) with optional tone."""
    seg_secs = float(spec.get('segment_seconds', 3))
    total_secs = seg_secs * 2
    width = int(spec.get('width', 320))
    height = int(spec.get('height', 180))
    fps = int(spec.get('fps', 12))
    colors = spec.get('colors', ['red', 'lime'])
    require(len(colors) == 2, f'Video fixture requires two colors: {spec}')
    ext = target.suffix.lower().lstrip('.')
    container = spec.get('container') or {
        'avi': 'avi',
        'mkv': 'matroska',
        'mp4': 'mp4',
        'mov': 'mov',
        'm4v': 'mp4',
        'webm': 'webm',
    }.get(ext)
    require(container is not None, f'Unsupported video fixture extension: {target.name}')
    vcodec = spec.get('vcodec') or ('mpeg4' if container == 'avi' else 'libx264')
    args = [
        'ffmpeg', '-y', '-nostdin', '-loglevel', 'error',
        '-f', 'lavfi', '-i', f'color=c={colors[0]}:s={width}x{height}:r={fps}:d={seg_secs}',
        '-f', 'lavfi', '-i', f'color=c={colors[1]}:s={width}x{height}:r={fps}:d={seg_secs}',
    ]
    audio_hz = spec.get('audio_hz')
    if audio_hz is not None:
        args += [
            '-f', 'lavfi', '-i',
            f'sine=frequency={float(audio_hz)}:sample_rate=48000:duration={total_secs}',
        ]
    # `noise: N` adds temporal grain, so the clip costs the decoder as much as
    # real camera footage; the frame still averages to its flat color.
    noise = spec.get('noise')
    grain = f',noise=alls={int(noise)}:allf=t' if noise else ''
    args += [
        '-filter_complex', f'[0:v][1:v]concat=n=2:v=1:a=0{grain}[v]',
        '-map', '[v]',
    ]
    if audio_hz is not None:
        acodec = spec.get('acodec') or ('pcm_s16le' if container == 'avi' else 'aac')
        args += ['-map', '2:a:0', '-c:a', acodec, '-ac', '2', '-ar', '48000']
    else:
        args += ['-an']
    args += ['-c:v', vcodec, '-pix_fmt', 'yuv420p']
    if 'preset' in spec:
        args += ['-preset', str(spec['preset'])]
    bitrate = spec.get('bitrate')
    if bitrate is not None:
        require(vcodec in ('libx264', 'libx265'), f'Fixture bitrate requires libx264/libx265: {spec}')
        args += ['-b:v', str(bitrate)]
        if vcodec == 'libx264':
            # Constant bitrate with HRD filler NAL units, so a flat test pattern still
            # produces a camera-sized file whose bytes all pass through the decoder.
            args += ['-minrate', str(bitrate), '-maxrate', str(bitrate), '-bufsize', str(bitrate),
                     '-x264-params', 'nal-hrd=cbr:force-cfr=1']
    if 'vtag' in spec:
        args += ['-tag:v', str(spec['vtag'])]
    args += ['-f', container]
    rotation = spec.get('rotation')
    if rotation is None:
        command(*args, str(target))
    else:
        # Remux the display matrix without rotating or re-encoding the pixels.
        with tempfile.TemporaryDirectory(prefix='okilum-verify-video-', dir=target.parent) as scratch:
            unrotated = Path(scratch) / target.name
            command(*args, str(unrotated))
            command('ffmpeg', '-y', '-nostdin', '-loglevel', 'error', '-display_rotation',
                    str(rotation), '-i', str(unrotated), '-map', '0', '-c', 'copy',
                    '-f', container, str(target))
    min_mib = spec.get('min_mib')
    if min_mib is not None:
        size = target.stat().st_size
        require(size >= float(min_mib) * 1024 * 1024,
                f'Video fixture is {size} bytes, below min_mib {min_mib}: {target.name}')


def file_sha256(path):
    digest = hashlib.sha256()
    with Path(path).open('rb') as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b''):
            digest.update(chunk)
    return digest.hexdigest()


def local_fixture_specs(node):
    """Every `kind: local` fixture anywhere in the scenario."""
    if isinstance(node, dict):
        if node.get('kind') == 'local':
            yield node
        for value in node.values():
            yield from local_fixture_specs(value)
    elif isinstance(node, list):
        for value in node:
            yield from local_fixture_specs(value)


def stage_local_media(scenario, output):
    """Copy `kind: local` fixtures from $OKILUM_VERIFY_MEDIA into the evidence dir.

    Real media (a reporter's clip) cannot live in this public repository. The
    scenario pins it by size and SHA-256; the file is looked up in the
    colon-separated directories of OKILUM_VERIFY_MEDIA on the machine that
    starts the run and travels with the evidence directory. Returns the staged
    directory (the caller removes it) or None when the scenario needs none.
    """
    wanted = {}
    for spec in local_fixture_specs(scenario):
        require(re.fullmatch(r'[0-9a-f]{64}', str(spec.get('sha256', ''))) is not None
                and isinstance(spec.get('bytes'), int) and spec['bytes'] > 0,
                f'Local fixture needs sha256 and bytes: {spec}')
        wanted[spec['sha256']] = spec['bytes']
    if not wanted:
        return None
    staged = output / LOCAL_MEDIA_DIRNAME
    staged.mkdir(parents=True, exist_ok=True)
    directories = [Path(d).expanduser() for d in os.environ.get('OKILUM_VERIFY_MEDIA', '').split(os.pathsep) if d]
    sizes = set(wanted.values())
    for directory in directories:
        if not directory.is_dir():
            continue
        for path in sorted(directory.rglob('*')):
            if (len(list(staged.iterdir())) == len(wanted) or not path.is_file()
                    or path.stat().st_size not in sizes):
                continue
            digest = file_sha256(path)
            if digest in wanted and not (staged / digest).exists():
                shutil.copyfile(path, staged / digest)
    missing = [f'{sha} ({size} bytes)' for sha, size in wanted.items() if not (staged / sha).is_file()]
    if missing:
        shutil.rmtree(staged)
        require(False, f'Local fixture not found in OKILUM_VERIFY_MEDIA: {", ".join(missing)}')
    return staged


def write_fixtures(vault, specs):
    for spec in specs:
        path = spec['path']
        # `path_form: nfd` stores the name decomposed, as macOS and Syncthing
        # copies do (`й` as `и` + U+0306), while note text stays composed.
        form = spec.get('path_form')
        if form is not None:
            require(form in ('nfc', 'nfd'), f'Unknown path_form: {form}')
            path = unicodedata.normalize(form.upper(), path)
            require(form == 'nfc' or path != unicodedata.normalize('NFC', path),
                    f'path_form nfd leaves this path unchanged: {spec["path"]}')
        target = vault / path
        require(not Path(path).is_absolute() and '..' not in Path(path).parts,
                f'Fixture path must stay inside the vault: {spec["path"]}')
        target.parent.mkdir(parents=True, exist_ok=True)
        kind = spec['kind']
        if kind == 'symlink':
            # `outside: true` is linked after the beside-vault file exists.
            if spec.get('outside'):
                continue
            destination = vault / spec['target']
            require(destination.resolve().is_relative_to(vault.resolve()) and destination.is_file(),
                    f'Fixture symlink must point to an existing file inside the vault: {spec}')
            target.symlink_to(os.path.relpath(destination, target.parent))
            continue
        if kind == 'text':
            target.write_text(expand_now(spec['text']), encoding='utf-8')
            continue
        if kind == 'download':
            size = spec['bytes']
            require(0 < size <= 10 * 1024 * 1024, f'Invalid download size: {size}')
            require(spec['url'].startswith('https://'), 'Fixture downloads require HTTPS')
            with urlopen(spec['url'], timeout=15) as response:
                data = response.read(size + 1)
            require(len(data) == size and hashlib.sha256(data).hexdigest() == spec['sha256'],
                    f'Fixture size or SHA-256 mismatch: {path}')
            target.write_bytes(data)
            continue
        if kind == 'png':
            command('convert', '-size', spec.get('size', '400x500'), f'xc:{spec["color"]}', str(target))
            continue
        if kind == 'pdf':
            command(sys.executable, str(ROOT / 'scripts/qa/make-pdf-fixture.py'),
                    spec['variant'], str(target))
            continue
        if kind == 'tar_gz':
            target.write_bytes(generate_tar_gz(spec))
            continue
        if kind == 'video':
            generate_video(spec, target)
            continue
        if kind == 'local':
            source = LOCAL_MEDIA_ROOT / spec['sha256'] if LOCAL_MEDIA_ROOT is not None else None
            require(source is not None and source.is_file(),
                    f'Local fixture {spec["sha256"]} was not staged (set OKILUM_VERIFY_MEDIA): {path}')
            require(source.stat().st_size == spec['bytes'] and file_sha256(source) == spec['sha256'],
                    f'Local fixture size or SHA-256 mismatch: {path}')
            shutil.copyfile(source, target)
            continue
        if kind == 'wav':
            # Opposite envelopes keep the stereo lanes visually distinguishable.
            command('ffmpeg', '-y', '-nostdin', '-loglevel', 'error',
                    '-f', 'lavfi', '-i',
                    'aevalsrc=(0.08+0.65*lt(t\\,24))*sin(2*PI*220*t)|'
                    '(0.08+0.65*gte(t\\,24))*sin(2*PI*440*t):s=44100:d=49.1',
                    '-c:a', 'pcm_s16le', str(target))
            continue
        require(kind in ('markdown', 'json'), f'Unknown fixture kind: {kind}')
        target.write_bytes(generate_markdown(spec) if kind == 'markdown' else generate_json(spec))


def numbered_paths(spec):
    return [spec['path'].format(i=i) for i in range(spec['count'])]


def move_vault_fixture(vault, spec, directories=None):
    """Move files and apply the caller's fixture link rewrites."""
    moves = dict(spec.get('paths', {}))
    for batch in spec.get('numbered', ()):
        sources = numbered_paths({'path': batch['from'], 'count': batch['count']})
        targets = numbered_paths({'path': batch['to'], 'count': batch['count']})
        moves.update(zip(sources, targets, strict=True))
    directories = directories or {}
    moves.update(directories)
    for source, target in moves.items():
        before, after = (vault / source).resolve(), (vault / target).resolve()
        require(before.is_relative_to(vault) and after.is_relative_to(vault)
                and (before.is_dir() if source in directories else before.is_file())
                and not after.exists(), f'Invalid move: {source} → {target}')
        after.parent.mkdir(parents=True, exist_ok=True)
        before.rename(after)
    for rewrite in spec.get('rewrite', ()):
        replace_vault_text(vault, rewrite)
    return moves


def cutover_fixture(archive, spec):
    """Publish a synthetic Grove copy and mark the retained Brain archive."""
    grove = archive.parent / 'grove'
    shutil.copytree(archive, grove)
    opaque = {
        old: (action, new)
        for action in ('keep-nested', 'keep-unit')
        for old, new in spec.get(action, {}).items()
    }
    moves = move_vault_fixture(grove, spec, {old: new for old, (_, new) in opaque.items()})
    grove_id = '550e8400-e29b-41d4-a716-446655440000'
    archive_id = 'cc480ea3-0b98-4783-960f-3a64fa4c274c'
    for vault, identity, lifecycle in (
        (grove, grove_id, {'state': 'active'}),
        (archive, archive_id, {
            'state': 'archive', 'read_only': True,
            'successor': {'vault_id': grove_id, 'name': 'grove'},
            'path_map': {'command': 'brain where', 'note': '@views/path-map.md'},
        }),
    ):
        create_vault_text(vault, {
            'path': '.okilum/link-identity.json',
            'source': json.dumps({'version': 1, 'id': identity}),
        })
        create_vault_text(vault, {
            'path': '.okilum/vault.json',
            'source': json.dumps({'version': 1, 'lifecycle': lifecycle}),
        })
    for old in spec.get('retired', ()):
        (grove / old).unlink()
        moves[old] = None
    for directory, _, _ in os.walk(grove, topdown=False):
        folder = Path(directory)
        if folder != grove and not any(folder.iterdir()):
            folder.rmdir()
    create_vault_text(grove, {
        'path': '@views/path-map.jsonl',
        'source': ''.join(json.dumps({
            'old_path': old, 'new_path': new,
            'action': opaque[old][0] if old in opaque else ('move' if new else 'retire'),
            'rule': 'fixture', 'reason': '', 'aliases': [],
        }) + '\n' for old, new in moves.items()),
    })
    create_vault_text(grove, {
        'path': '@views/path-map.md',
        'source': '# Migration map\n\n[Path map](path-map.jsonl)\n',
    })
    create_vault_text(archive, {'path': '.brain-read-only', 'source': 'Archived'})
    for directory, _, files in os.walk(archive, topdown=False):
        for name in files:
            (Path(directory) / name).chmod(0o444)
        Path(directory).chmod(0o555)
    require(not os.access(archive, os.W_OK), 'The fixture Brain archive is writable')
    return grove


def copy_vault_fixture(vault, fixture):
    """`vault: <repo-relative dir>`: copy that fixture tree into the isolated vault."""
    if fixture is None:
        return
    relative = Path(fixture)
    require(not relative.is_absolute() and '..' not in relative.parts,
            f'Vault fixture must be a repo-relative path: {fixture}')
    source = (ROOT / relative).resolve()
    require(source.is_dir() and source.is_relative_to(ROOT), f'Vault fixture is not a repo directory: {fixture}')
    shutil.copytree(source, vault, dirs_exist_ok=True)


def apply_mtimes(vault, specs, result, result_key="vault_mtimes"):
    """`mtime: {vault-relative path: days_ago}`: set file mtimes after the vault is built."""
    now = time.time()
    applied = {}
    for name, days in specs.items():
        relative = Path(name)
        require(not relative.is_absolute() and '..' not in relative.parts,
                f'mtime path must stay inside the vault: {name}')
        target = vault / relative
        require(target.is_file(), f'mtime path is not a file in the vault: {name}')
        stamp = now - float(days) * 86400
        os.utime(target, (stamp, stamp))
        actual = target.stat().st_mtime
        require(abs(actual - stamp) < 2, f'mtime not applied to {name}: {actual} != {stamp}')
        day = datetime.fromtimestamp(actual, ZoneInfo('Asia/Jerusalem')).date().isoformat()
        applied[name] = {'days_ago': days, 'age_days_observed': round((now - actual) / 86400, 3),
                         'jerusalem_day': day}
        print(f'verify: mtime {name} = {days} days ago (observed {applied[name]["age_days_observed"]})', flush=True)
    if applied:
        result[result_key] = applied


def rebase_jsonl_dates(vault, specs):
    """Move fixture timestamps together so their latest row is the given age."""
    for name, days in specs.items():
        target = (vault / name).resolve()
        require(target.is_relative_to(vault), f'JSONL path must stay inside the vault: {name}')
        rows = [json.loads(line) for line in target.read_text().splitlines() if line.strip()]
        stamps = [datetime.fromisoformat(row['ts']) for row in rows]
        latest = max(stamps)
        shift = datetime.now(latest.tzinfo) - timedelta(days=days) - latest
        for row, stamp in zip(rows, stamps):
            row['ts'] = (stamp + shift).isoformat(timespec='seconds')
        target.write_text(''.join(json.dumps(row) + '\n' for row in rows))


class NetworkCanary:
    """Loopback listener for `network_canary: true`; fixtures point URLs at it
    via `{canary_url}`, and every accepted TCP connection counts as a fetch."""

    def __init__(self, favicon=False):
        self.favicon = favicon
        self.sock = socket.create_server(('127.0.0.1', 0))
        self.url = f'http://127.0.0.1:{self.sock.getsockname()[1]}'
        self.lock = threading.Lock()
        self.count = 0
        threading.Thread(target=self._serve, daemon=True).start()
        # Control: the listener must observe a real connection before it may
        # vouch for an app that made none.
        socket.create_connection(self.sock.getsockname(), timeout=2).close()
        deadline = time.monotonic() + 2
        while self.connections() == 0 and time.monotonic() < deadline:
            time.sleep(.02)
        require(self.connections() == 1, 'Network canary missed its control connection')
        with self.lock:
            self.count = 0

    def _serve(self):
        while True:
            try:
                connection, _ = self.sock.accept()
            except OSError:
                return
            with self.lock:
                self.count += 1
            with connection:
                if self.favicon:
                    try:
                        connection.settimeout(1)
                        with connection.makefile('rb') as request:
                            if request.readline(4096).startswith(b'GET /favicon.ico '):
                                while request.readline(4096).strip():
                                    pass
                                # A solid green square makes the actual icon easy to assert.
                                pixels = bytes((0, 224, 0)) * (16 * 16)
                                bmp = struct.pack('<2sIHHI', b'BM', 54 + len(pixels), 0, 0, 54)
                                bmp += struct.pack('<IiiHHIIIIII', 40, 16, 16, 1, 24, 0,
                                                   len(pixels), 0, 0, 0, 0) + pixels
                                headers = (f'HTTP/1.1 200 OK\r\nContent-Type: image/bmp\r\n'
                                           f'Content-Length: {len(bmp)}\r\nConnection: close\r\n\r\n')
                                connection.sendall(headers.encode('ascii') + bmp)
                    except OSError:
                        pass

    def connections(self):
        with self.lock:
            return self.count

    def close(self):
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.sock.close()


NOW_OFFSET = re.compile(r'\{now(?:-(\d+)([dhm]))?\}')


def expand_now(text, now=None):
    """`{now}`, and `{now-5d}` / `{now-3h}` / `{now-20m}` for fixtures whose
    ages matter (the Пульт splits fresh work from old by age)."""
    if '{now' not in text:
        return text
    now = now or datetime.now(timezone.utc)
    unit = {'d': 'days', 'h': 'hours', 'm': 'minutes'}

    def stamp(match):
        at = now
        if match.group(1):
            at = now - timedelta(**{unit[match.group(2)]: int(match.group(1))})
        return at.isoformat(timespec='seconds').replace('+00:00', 'Z')
    return NOW_OFFSET.sub(stamp, text)


def replace_vault_text(vault, spec):
    target = (vault / spec['path']).resolve()
    require(target.is_relative_to(vault), f'Path must stay inside the vault: {spec["path"]}')
    source = target.read_text()
    before = spec['before']
    count = source.count(before)
    replace_all = spec.get('all', False)
    require(before and (count > 0 if replace_all else count == 1),
            f'Unexpected match count ({count}) in {spec["path"]}: {before!r}')
    updated = source.replace(before, expand_now(spec['after']), count if replace_all else 1)
    if spec.get('atomic'):
        with tempfile.TemporaryDirectory(dir=target.parent) as staging:
            replacement = Path(staging) / target.name
            replacement.write_text(updated, encoding='utf-8')
            replacement.replace(target)
    else:
        target.write_text(updated)


def create_vault_text(vault, spec):
    target = (vault / spec['path']).resolve()
    require(target.is_relative_to(vault), f'Path must stay inside the vault: {spec["path"]}')
    target.parent.mkdir(parents=True, exist_ok=True)
    with target.open('x', encoding='utf-8') as stream:
        stream.write(expand_now(spec['source']))


def expand_rest_sha256(text):
    """`{rest_sha256}` on the first line: the SHA-256 of the lines after it,
    as in Okilum's managed Hyprland binding file."""
    first, newline, rest = text.partition('\n')
    if '{rest_sha256}' not in first:
        return text
    return first.replace('{rest_sha256}', hashlib.sha256(rest.encode('utf-8')).hexdigest()) + newline + rest


def check_file_text(root, expected):
    checked = []
    for pattern, source in expected.items():
        path = Path(pattern)
        require(not path.is_absolute() and '..' not in path.parts,
                f'File pattern must stay inside the fixture: {pattern}')
        matches = [target for target in root.glob(pattern) if target.is_file()]
        require(len(matches) == 1, f'Expected one fixture file matching: {pattern}')
        target = matches[0]
        require(target.resolve().is_relative_to(root), f'File leaves the fixture: {pattern}')
        actual = target.read_bytes()
        # The actual text goes into result.json, so a leaked key shows what reached disk.
        require(actual == source.encode('utf-8'),
                {'file_differs': str(target.relative_to(root)),
                 'expected': source, 'actual': actual.decode('utf-8', 'replace')[:2000]})
        checked.append(str(target.relative_to(root)))
    return sorted(checked)


def wait_file_text(root, expected, seconds):
    """`check_file_text`, tried again for `seconds`: a loaded disk may take that long to save."""
    require(type(seconds) in (int, float) and 0 <= seconds <= 60,
            'vault_text_within must be 0 to 60 seconds')
    start = time.monotonic()
    while True:
        try:
            checked = check_file_text(root, expected)
            return checked, round((time.monotonic() - start) * 1000)
        except AssertionError:
            if time.monotonic() - start >= seconds:
                raise
            time.sleep(0.05)


def check_feedback_export(path, rule, previous_report_dir=None, previous_diagnostics_log=None):
    """Local Feedback report bundle (#3803): manifest lists report.md, diagnostics.json,
    and any attachments written beside them in the per-report folder."""
    require(set(rule) <= {'files', 'report_contains', 'diagnostics_log',
                          'diagnostics_log_contains', 'report_description_equals_previous_log',
                          'wait'},
            f'Unknown feedback_export keys: {rule}')
    deadline = time.monotonic() + float(rule.get('wait', 10))
    manifest = None
    while True:
        if path.is_file():
            try:
                candidate = json.loads(path.read_text(encoding='utf-8'))
            except json.JSONDecodeError:
                candidate = None
            if candidate and candidate.get('report_dir') != previous_report_dir:
                manifest = candidate
                break
        require(time.monotonic() < deadline, f'No new feedback export manifest at {path}')
        time.sleep(.2)
    report_dir = Path(manifest['report_dir'])
    files = manifest.get('files', {})
    check = {'manifest': str(path), 'report_dir': str(report_dir), 'files': sorted(files)}
    for name in rule.get('files', ()):
        require(name in files, {**check, 'missing_file': name})
    diagnostics_text = None
    diagnostics_path = report_dir / 'diagnostics.json'
    if diagnostics_path.is_file():
        diagnostics_text = json.loads(diagnostics_path.read_text(encoding='utf-8')).get('log', '')
    if 'report_contains' in rule:
        body = (report_dir / 'report.md').read_text(encoding='utf-8')
        needle = rule['report_contains']
        check['report_contains'] = needle in body
        require(needle in body, check)
    if 'diagnostics_log' in rule:
        expected = rule['diagnostics_log']
        check['diagnostics_log'] = diagnostics_text
        require(diagnostics_text == expected, check)
    if 'diagnostics_log_contains' in rule:
        needle = rule['diagnostics_log_contains']
        body = diagnostics_text or ''
        check['diagnostics_log_contains'] = needle in body
        require(needle in body, {**check, 'missing': needle})
    if rule.get('report_description_equals_previous_log'):
        require(previous_diagnostics_log is not None,
                'report_description_equals_previous_log needs an earlier feedback_export step')
        body = (report_dir / 'report.md').read_text(encoding='utf-8')
        prefix = '## Description\n\n'
        suffix = '\n\n## Kind'
        start = body.find(prefix)
        end = body.find(suffix, start + len(prefix)) if start != -1 else -1
        require(start != -1 and end != -1, {**check, 'error': 'Description section missing'})
        description = body[start + len(prefix):end]
        check['description_len'] = len(description)
        check['previous_diagnostics_log_len'] = len(previous_diagnostics_log)
        check['report_description_equals_previous_log'] = description == previous_diagnostics_log
        require(description == previous_diagnostics_log, check)
    return check, str(report_dir), diagnostics_text


def start_feedback_intake(output, config):
    """Local multipart feedback intake server for acceptance scenarios (#3801)."""
    from email.parser import BytesParser
    from email.policy import default as email_policy
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

    request_file = output / 'intake-request.json'
    screenshot_file = output / 'intake-screenshot.png'
    retry_after = config.get('retry_after') if isinstance(config, dict) else None
    # #4135: file the first N reports but close the connection instead of answering.
    lose_answers = config.get('lose_answers', 0) if isinstance(config, dict) else 0
    issues = []
    count = 0

    def read_chunked(rfile):
        chunks = []
        while True:
            line = rfile.readline()
            if not line:
                break
            size = int(line.split(b';', 1)[0].strip(), 16)
            if size == 0:
                while True:
                    trailer = rfile.readline()
                    if not trailer or trailer in (b'\r\n', b'\n'):
                        break
                break
            chunks.append(rfile.read(size))
            rfile.readline()
        return b''.join(chunks)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format, *args):
            pass

        def do_POST(self):
            ctype = self.headers.get('Content-Type', '')
            if self.headers.get('Transfer-Encoding', '').lower() == 'chunked':
                body = read_chunked(self.rfile)
            else:
                length = int(self.headers.get('Content-Length', '0'))
                body = self.rfile.read(length)
            msg = BytesParser(policy=email_policy).parsebytes(
                f'Content-Type: {ctype}\r\nMIME-Version: 1.0\r\n\r\n'.encode('latin-1') + body
            )
            fields = {}
            screenshot_bytes = None
            if msg.is_multipart():
                for part in msg.iter_parts():
                    name = part.get_param('name', header='content-disposition')
                    if not name:
                        continue
                    payload = part.get_payload(decode=True) or b''
                    if name == 'screenshot':
                        screenshot_bytes = payload
                    else:
                        fields[name] = payload.decode('utf-8', 'replace')
            if screenshot_bytes is not None:
                screenshot_file.write_bytes(screenshot_bytes)
            nonlocal count, lose_answers
            count += 1
            limited = count == 1 and retry_after is not None
            # Like pomoi: a known ID with the same contents gets its first issue
            # again, with other contents HTTP 409.
            report_id = fields.pop('report_id', None)
            contents = (fields, screenshot_bytes)
            known = next((issue for issue in issues if report_id and issue[0] == report_id), None)
            if known is None and not limited:
                issues.append((report_id, contents))
            record = {
                'count': count,
                'issues': len(issues),
                'path': self.path,
                'fields': sorted(fields.keys()) + (['screenshot'] if screenshot_bytes is not None else []),
                'text': fields.get('text', ''),
                'kind': fields.get('kind', ''),
                'screenshot_bytes': len(screenshot_bytes) if screenshot_bytes is not None else 0,
                'screenshot_path': str(screenshot_file) if screenshot_bytes is not None else None,
            }
            tmp = request_file.with_suffix('.json.tmp')
            tmp.write_text(json.dumps(record, indent=2), encoding='utf-8')
            os.replace(tmp, request_file)
            if known is not None and known[1] != contents:
                refusal = b'{"error":"report id already used with different content"}'
                self.send_response(409)
                self.send_header('Content-Length', str(len(refusal)))
                self.end_headers()
                self.wfile.write(refusal)
                return
            if lose_answers > 0 and not limited:
                lose_answers -= 1
                self.close_connection = True
                return
            if limited:
                self.send_response(429)
                self.send_header('Retry-After', str(retry_after))
                self.send_header('Content-Length', '0')
                self.end_headers()
                return
            response = json.dumps({
                'issue_number': 3801,
                'issue_url': 'https://git.oklabs.uk/BeFeast/okilum/issues/3801',
            }).encode('utf-8')
            self.send_response(201)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(response)))
            self.end_headers()
            self.wfile.write(response)

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    endpoint = f'http://127.0.0.1:{server.server_address[1]}/api/feedback/okilum'
    return server, endpoint


LANGUAGETOOL_MISSPELLINGS = {'sentense': 'sentence', 'speling': 'spelling', 'teh': 'the', 'biuld': 'build'}
# Russian ones (#3945). Like LanguageTool, the mock checks a request in one
# language: the one set, or with `auto` the one most of its checked letters are in.
LANGUAGETOOL_MISSPELLINGS_RU = {'праверка': 'проверка', 'ашибка': 'ошибка'}
LANGUAGETOOL_AUTH_REFUSED = ("Error: org.languagetool.server.AuthException: No user found for given "
                             "username and given api key")


def start_languagetool_mock(output, spec):
    """Loopback LanguageTool `/v2/check` (#3927). Flags a few fixed misspellings in
    the request's checked text only, with UTF-16 offsets over text plus markup as
    LanguageTool counts them, and records every request's form in
    `languagetool-requests.jsonl`. `{username, api_key}` makes other credentials
    a 403 like Premium's."""
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from urllib.parse import parse_qs

    spec = spec if isinstance(spec, dict) else {}
    require(set(spec) <= {'username', 'api_key'}, f'Unknown languagetool_mock keys: {spec}')
    log = output / 'languagetool-requests.jsonl'
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format, *args):
            pass

        def reply(self, status, body, ctype='application/json'):
            data = body.encode('utf-8')
            self.send_response(status)
            self.send_header('Content-Type', ctype)
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_POST(self):
            length = int(self.headers.get('Content-Length', '0'))
            form = {k: v[0] for k, v in parse_qs(self.rfile.read(length).decode('utf-8'),
                                                 keep_blank_values=True).items()}
            parts = json.loads(form['data'])['annotation'] if 'data' in form else [{'text': form.get('text', '')}]
            record = {'path': self.path, 'fields': sorted(form), 'form': form,
                      'checked_text': ''.join(p.get('text', '') for p in parts),
                      'markup': [p['markup'] for p in parts if 'markup' in p]}
            with lock, log.open('a', encoding='utf-8') as stream:
                stream.write(json.dumps(record, ensure_ascii=False) + '\n')
            if 'username' in form or 'apiKey' in form:
                if (form.get('username'), form.get('apiKey')) != (spec.get('username'), spec.get('api_key')):
                    return self.reply(403, LANGUAGETOOL_AUTH_REFUSED, 'text/plain')
            checked = record['checked_text']
            language = form.get('language', 'auto').lower()
            if language == 'auto':
                cyrillic = len(re.findall(r'[А-Яа-яЁё]', checked))
                language = 'ru-ru' if cyrillic > len(re.findall(r'[A-Za-z]', checked)) else 'en-us'
            russian = language.startswith('ru')
            words = r'[А-Яа-яЁё]+' if russian else r'[A-Za-z]+'
            known = LANGUAGETOOL_MISSPELLINGS_RU if russian else LANGUAGETOOL_MISSPELLINGS
            matches, offset = [], 0
            for part in parts:
                piece = part.get('text', part.get('markup', ''))
                if 'text' in part:
                    for found in re.finditer(words, piece):
                        fix = known.get(found.group(0).lower())
                        if fix:
                            matches.append({
                                'message': 'Possible spelling mistake found.',
                                'shortMessage': 'Spelling mistake',
                                'replacements': [{'value': fix}],
                                'offset': offset + len(piece[:found.start()].encode('utf-16-le')) // 2,
                                'length': len(found.group(0).encode('utf-16-le')) // 2,
                                # Category as api.languagetool.org sends it for en-US (#3947).
                                'rule': {'id': 'MORFOLOGIK_RULE_RU_RU' if russian else 'MORFOLOGIK_RULE_EN_US',
                                         'description': 'Possible spelling mistake',
                                         'issueType': 'misspelling',
                                         'category': {'id': 'TYPOS', 'name': 'Possible Typo'}},
                            })
                offset += len(piece.encode('utf-16-le')) // 2
            code = 'ru-RU' if russian else 'en-US'
            self.reply(200, json.dumps({'language': {'code': code}, 'matches': matches}))

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f'http://127.0.0.1:{server.server_address[1]}/v2/check', log


def check_languagetool_requests(log, rule):
    """{count, last: {form field: value}, markup_contains: [...], checked_absent: [...]}."""
    require(set(rule) <= {'count', 'last', 'markup_contains', 'checked_absent'},
            f'Unknown languagetool_requests keys: {rule}')
    records = [json.loads(line) for line in log.read_text(encoding='utf-8').splitlines()] if log.exists() else []
    check = {'count': len(records)}
    if 'count' in rule:
        require(len(records) == rule['count'], check)
    if records:
        last = records[-1]
        check['last_fields'] = last['fields']
        check['last_markup'] = last['markup']
        check['last_checked_text'] = last['checked_text']
        for key, value in rule.get('last', {}).items():
            require(last['form'].get(key) == value, {**check, 'expected_field': key,
                                                      'found': last['form'].get(key)})
        for markup in rule.get('markup_contains', ()):
            require(any(markup in m for m in last['markup']), {**check, 'expected_markup': markup})
        for word in rule.get('checked_absent', ()):
            require(word not in last['checked_text'], {**check, 'checked_word': word})
    else:
        require(not ({'last', 'markup_contains', 'checked_absent'} & set(rule)), check)
    return check


def click_word(rig, spec, shot, default_region, right=False):
    """`click_word` as a mapping {word, below, region, offset} (#3927): click the centre of
    the first OCR word box (plus `offset`) that matches after trimming border noise.
    `below` picks the first match under that word, for repeated labels. The string form
    (one exact, unique match) is unchanged. `hold` keeps a modifier (`ctrl`) pressed
    during a left click, as for Ctrl+click on a link in the source editor (#3950).
    `count: 2|3` makes it a double/triple left click on the same pixel (#4162)."""
    require(set(spec) <= {'word', 'below', 'region', 'offset', 'hold', 'count'}, f'Unknown click_word keys: {spec}')
    require(not (right and ('hold' in spec or 'count' in spec)), 'hold and count are only for left clicks')
    require(spec.get('count', 1) in (1, 2, 3), f'click_word count must be 1, 2 or 3: {spec}')
    subprocess.run(['grim', str(shot)], env=rig.env, check=True)
    found = words(shot, spec.get('region', default_region or [0, 0, 1366, 768]))
    def clean(text):
        # Button and input borders often OCR as `_\\` or `|` glued to the word.
        return re.sub(r'^[^0-9A-Za-z]+|[^0-9A-Za-z]+$', '', text)
    floor = -1
    if 'below' in spec:
        anchor = next((w for w in found if clean(w['text']) == spec['below']), None)
        require(anchor is not None, {'click_word_missing': spec['below'], 'words': [w['text'] for w in found]})
        floor = anchor['bottom']
    match = next((w for w in found if clean(w['text']) == spec['word'] and w['top'] > floor), None)
    require(match is not None, {'click_word_missing': spec['word'], 'words': [w['text'] for w in found]})
    dx, dy = spec.get('offset', (0, 0))
    point = ((match['left'] + match['right']) // 2 + dx, (match['top'] + match['bottom']) // 2 + dy)
    if right:
        rig.right_click(*point)
    else:
        rig.click(*point, hold=spec.get('hold'), count=spec.get('count', 1))
    return point


def _count_color_pixels(image_path, rgb):
    r, g, b = rgb
    raw = capture(
        'convert', str(image_path),
        '-alpha', 'off',
        '-fuzz', '8%',
        '-fill', 'black', '+opaque', f'rgb({r},{g},{b})',
        '-fill', 'white', '-opaque', f'rgb({r},{g},{b})',
        '-format', '%[fx:round(mean*w*h)]',
        'info:',
    ).strip().splitlines()[-1]
    return int(round(float(raw)))


def check_feedback_intake(output, rule):
    """Verify a Feedback submission received by the local fake intake server (#3801)."""
    require(set(rule) <= {'text_contains', 'screenshot_present', 'screenshot_has_colors',
                          'screenshot_absent_colors', 'count', 'issues', 'wait'},
            f'Unknown feedback_intake_check keys: {rule}')
    request_file = output / 'intake-request.json'
    deadline = time.monotonic() + float(rule.get('wait', 15))
    while not request_file.is_file():
        require(time.monotonic() < deadline, f'No feedback intake request recorded at {request_file}')
        time.sleep(.2)
    record = json.loads(request_file.read_text(encoding='utf-8'))
    check = {
        'fields': record.get('fields', []),
        'text': record.get('text', ''),
        'screenshot_bytes': record.get('screenshot_bytes', 0),
    }
    if 'count' in rule:
        check['count'] = record['count']
        require(record['count'] == rule['count'], check)
    if 'issues' in rule:
        check['issues'] = record['issues']
        require(record['issues'] == rule['issues'], check)
    if 'text_contains' in rule:
        needle = rule['text_contains']
        check['text_contains'] = needle in record.get('text', '')
        require(check['text_contains'], check)
    if rule.get('screenshot_present'):
        screenshot_path = Path(record['screenshot_path']) if record.get('screenshot_path') else None
        require(screenshot_path is not None and screenshot_path.is_file() and record.get('screenshot_bytes', 0) > 0, check)
        if 'screenshot_has_colors' in rule:
            counts = {}
            for rgb in rule['screenshot_has_colors']:
                key = f'rgb({rgb[0]},{rgb[1]},{rgb[2]})'
                counts[key] = _count_color_pixels(screenshot_path, rgb)
                require(counts[key] >= 200, {**check, 'color_counts': counts, 'missing_color': key})
            check['has_color_counts'] = counts
        if 'screenshot_absent_colors' in rule:
            counts = {}
            for rgb in rule['screenshot_absent_colors']:
                key = f'rgb({rgb[0]},{rgb[1]},{rgb[2]})'
                counts[key] = _count_color_pixels(screenshot_path, rgb)
                require(counts[key] == 0, {**check, 'absent_color_counts': counts, 'unexpected_color': key})
            check['absent_color_counts'] = counts
    return check


def check_kibana_export(path, rule):
    """The `Export loaded JSONL` file (#3540): one line per loaded row, each a
    complete Elasticsearch hit identity plus its `_source`, nothing more."""
    require(set(rule) <= {'rows', 'source_keys', 'source_equals', 'source_below', 'sorted', 'wait'},
            f'Unknown kibana_export keys: {rule}')
    deadline = time.monotonic() + float(rule.get('wait', 10))
    while not path.is_file():
        require(time.monotonic() < deadline, f'No export written to {path}')
        time.sleep(.2)
    raw = path.read_bytes()
    require(raw.endswith(b'\n'), 'Export does not end with a newline')
    lines = raw.decode('utf-8').split('\n')[:-1]
    rows = [json.loads(line) for line in lines]
    check = {'path': str(path), 'rows': len(rows), 'bytes': len(raw)}
    require(len(rows) == rule['rows'], {**check, 'expected_rows': rule['rows']})
    identities = set()
    for number, row in enumerate(rows, 1):
        where = {**check, 'line': number}
        require(isinstance(row.get('_index'), str) and row['_index'], {**where, 'missing': '_index'})
        require(isinstance(row.get('_id'), str) and row['_id'], {**where, 'missing': '_id'})
        require(isinstance(row.get('_source'), dict), {**where, 'missing': '_source'})
        identities.add((row['_index'], row['_id']))
        source = row['_source']
        missing = [key for key in rule.get('source_keys', ()) if key not in source]
        require(not missing, {**where, 'missing_source_keys': missing})
        for key, expected in rule.get('source_equals', {}).items():
            require(source.get(key) == expected, {**where, key: source.get(key)})
        for key, limit in rule.get('source_below', {}).items():
            require(key not in source or source[key] < limit, {**where, key: source.get(key)})
    require(len(identities) == len(rows), {**check, 'duplicate_rows': len(rows) - len(identities)})
    if 'sorted' in rule:
        field, order = rule['sorted']['field'], rule['sorted']['order']
        values = [row['_source'][field] for row in rows]
        require(values == sorted(values, reverse=order == 'desc'),
                {**check, 'not_sorted': field, 'order': order})
        check['first'], check['last'] = values[0], values[-1]
    return check


def remove_vault_file(vault, relative):
    target = vault / relative
    require(target.resolve().is_relative_to(vault), f'Path must stay inside the vault: {relative}')
    target.unlink()


def move_vault_folder(vault, away):
    """`vault_away: true` moves the whole vault folder aside, `false` back (#4346)."""
    source, target = vault, vault.with_name(vault.name + '-away')
    if not away:
        source, target = target, source
    require(source.is_dir() and not target.exists(), f'Cannot move {source} to {target}')
    source.rename(target)


def chmod_vault_paths(vault, modes):
    """`vault_chmod: {path: '000'}`: octal modes of existing fixture entries (#4316)."""
    for relative, mode in modes.items():
        target = (vault / relative).resolve()
        require(target.is_relative_to(vault) and target.exists(),
                f'Expected an existing path inside the vault: {relative}')
        require(isinstance(mode, str) and re.fullmatch('[0-7]{3}', mode),
                f'Mode must be three octal digits in quotes: {mode!r}')
        target.chmod(int(mode, 8))
        if not int(mode, 8) & 0o400:
            require(not os.access(target, os.R_OK), f'Still readable by the rig user: {relative}')


@contextmanager
def small_state_disk(state, mib):
    """`state_disk_mib: N`: the app's state folder is its own small tmpfs, so
    `state_disk_full` can fill it for real (#4347). Mounting needs passwordless
    sudo; nothing outside this folder is mounted or filled."""
    require(type(mib) is int and 4 <= mib <= 64, 'state_disk_mib must be 4 to 64')
    require(not any(state.iterdir()) and not os.path.ismount(state), 'State folder must be empty')
    # The classic mount call: unprivileged containers may refuse the new one.
    sudo = ('sudo', '-n', 'env', 'LIBMOUNT_FORCE_MOUNT2=always')

    def stop(signum, _frame):
        # A slot timeout must unwind, or the mount would outlive the run.
        raise SystemExit(128 + signum)

    previous = signal.signal(signal.SIGTERM, stop)
    try:
        command(*sudo, 'mount', '-t', 'tmpfs', '-o',
                f'size={mib}m,mode=0700,uid={os.getuid()},gid={os.getgid()},nosuid,nodev',
                'okilum-verify-state', str(state))
        yield
    finally:
        for _ in range(20):
            if not os.path.ismount(state):
                break
            if subprocess.run([*sudo, 'umount', str(state)]).returncode:
                time.sleep(.5)
        signal.signal(signal.SIGTERM, previous)
        require(not os.path.ismount(state), f'Still mounted: {state}')


def fill_state_disk(state, full):
    """`state_disk_full: true` leaves no free byte on the small state disk,
    `false` frees it again."""
    filler = state / 'verify-filler'
    if not full:
        filler.unlink()
        return
    require(os.path.ismount(state) and shutil.disk_usage(state).total <= 64 << 20,
            'state_disk_full needs state_disk_mib')
    with filler.open('xb', buffering=0) as stream:
        for size in (1 << 20, 4096, 1):
            try:
                while True:
                    stream.write(bytes(size))
            except OSError as error:
                require(error.errno == errno.ENOSPC, f'Unexpected error: {error}')
    require(shutil.disk_usage(state).free == 0, 'The state disk is not full')


def panel_widths_file(state):
    return state / 'config/okilum/reader-layout.json'


def release_panel_widths(state):
    """`hold_panel_widths: true` makes the saved panel widths a named pipe. The app
    reads them after a folder is first shown and before it is listed again and
    watched, so it waits there until the step `release_panel_widths: true` (#4348)."""
    pipe, deadline = panel_widths_file(state), time.monotonic() + 15
    while True:
        try:
            # Succeeds only while the app waits at the other end.
            writer = os.open(pipe, os.O_WRONLY | os.O_NONBLOCK)
            break
        except OSError as error:
            require(error.errno == errno.ENXIO and time.monotonic() < deadline,
                    f'The app does not wait for the panel widths: {error}')
            time.sleep(.05)
    pipe.unlink()
    os.write(writer, b'{}')
    os.close(writer)


def check_proposal_edits(vault, state, expected):
    """`proposal_edits: [{path, quote, nth, replacement}]`: every stored agent proposal,
    in any order, edits exactly the `nth` (from 1) place of `quote` in the note `path`."""
    observed = sorted(
        [proposal['path'], *edit['byte_range'], edit['replacement']]
        for file in state.glob('agent-writes/*/proposals/*.json')
        for proposal in [json.loads(file.read_text(encoding='utf-8'))]
        for edit in proposal['edits'])
    wanted = []
    for rule in expected:
        source, quote = (vault / rule['path']).read_bytes(), rule['quote'].encode('utf-8')
        places = [match.start() for match in re.finditer(re.escape(quote), source)]
        require(len(places) >= rule['nth'], {'quote': rule['quote'], 'places': places})
        start = places[rule['nth'] - 1]
        wanted.append([rule['path'], start, start + len(quote), rule['replacement']])
    require(observed == sorted(wanted), {'proposal_edits': observed, 'expected': sorted(wanted)})
    return observed


def check_declared_tree_roots(vault, visible, check):
    """Check physical root rows against the copied vault's layout descriptor."""
    descriptor = json.loads((vault / '.okilum/vault.json').read_text())
    declared = set(descriptor['layout']['roots'].values())
    require(declared and all(Path(name).name == name for name in declared),
            'The declared_tree_roots check requires top-level directory names')
    existing = {name for name in declared if (vault / name).is_dir()}
    shown = declared.intersection(line.strip() for line in visible.splitlines())
    check['existing_declared_roots'] = sorted(existing)
    check['visible_declared_roots'] = sorted(shown)
    require(shown == existing, check)


def condition(path, rule, default_region):
    """Does the screenshot satisfy a step's `text` and/or `pixels` rule? (ok, details)"""
    details, ok = {}, True
    if 'text' in rule:
        details['text'] = text(path, rule.get('region', default_region))
        needles = rule['text']
        if isinstance(needles, str):
            needles = [needles]
        ok = ok and all(needle in details['text'] for needle in needles)
    if 'pixels' in rule:
        spec = rule['pixels']
        details['pixels'] = pixels(path, spec['region'], spec['expression'])
        ok = ok and spec['min'] <= details['pixels'] <= spec['max']
    return ok, details


def step_text_visible(shot, step, default_region):
    """Whether OCR on `shot` satisfies this step's text / text_order / text_absent rules."""
    region = step.get('region', default_region)
    visible = text(shot, region)
    if 'text' in step:
        needles = step['text']
        if isinstance(needles, str):
            needles = [needles]
        if not all(needle in visible for needle in needles):
            return False
    if 'text_absent' in step:
        forbidden = step['text_absent']
        if isinstance(forbidden, str):
            forbidden = [forbidden]
        if any(needle in visible for needle in forbidden):
            return False
    if 'text_order' in step:
        pos = 0
        for needle in step['text_order']:
            found = visible.find(needle, pos)
            if found == -1:
                return False
            pos = found + len(needle)
    return True


def apply_step_before_input(step, ctx):
    """Open URLs, T3 fixture knobs, and window focus before keys/click or timed `act()`."""
    rig, scenario, result = ctx.rig, ctx.scenario, ctx.result
    if 'state_disk_full' in step:
        fill_state_disk(ctx.state, step['state_disk_full'])
    if 'state_chmod' in step:
        chmod_vault_paths(ctx.state, step['state_chmod'])
    if step.get('release_panel_widths'):
        release_panel_widths(ctx.state)
    if 'state_create' in step:
        create_vault_text(ctx.state, step['state_create'])
    if 'open_url' in step:
        url = step['open_url'].replace('{outside_file}', quote(str(ctx.outside_file)))
        if '{kibana_logs_url}' in url:
            require(ctx.kibana_link is not None, '{kibana_logs_url} needs a kibana fixture')
            url = url.replace('{kibana_logs_url}', ctx.kibana_link)
        if '{kibana_vault_id}' in url:
            require(ctx.kibana_link is not None, '{kibana_vault_id} needs a kibana fixture')
            url = url.replace('{kibana_vault_id}', ctx.kibana_vault_id)
        if 'discover_url' in step:
            require(ctx.kibana_link is not None, 'discover_url needs a kibana fixture')
            discover = step['discover_url'].replace('{kibana_endpoint}', result['kibana_endpoint'])
            url += '&discover=' + quote(discover, safe='')
        require(url.startswith('okilum://'), 'open_url must be an okilum:// URL')
        command(ctx.binary, url, env=rig.env, stdout=ctx.log, stderr=ctx.log, timeout=15)
    if 'open_args' in step:
        argv = [
            a.replace('{vault}', str(ctx.vault))
             .replace('{scratch}', str(ctx.root))
             .replace('{companion}', str(ctx.companion or ''))
             .replace('{outside_file}', str(ctx.outside_file))
            for a in step['open_args']
        ]
        command(ctx.binary, *argv, env=rig.env, stdout=ctx.log, stderr=ctx.log, timeout=15)
    t3 = ctx.t3
    if 't3_events' in step:
        require(t3 is not None, 't3_events needs a t3_projects fixture')
        t3.publish(step['t3_events'])
    if 't3_linked' in step:
        require(t3 is not None, 't3_linked needs a t3_projects fixture')
        t3.linked = t3.expand(step['t3_linked'])
    if 't3_linked_discovery_unsupported' in step:
        require(t3 is not None, 'linked discovery needs a t3_projects fixture')
        t3.linked_discovery_unsupported = step['t3_linked_discovery_unsupported']
    if 't3_lost_acks' in step:
        require(t3 is not None, 't3_lost_acks needs a t3_projects fixture')
        with t3.lock:
            t3.lost_acks = step['t3_lost_acks']
    if 't3_link_expiry' in step:
        require(t3 is not None, 'link expiry needs a t3_projects fixture')
        for peer in t3.linked:
            if peer['id'] in step['t3_link_expiry']:
                peer['expiresAt'] = step['t3_link_expiry'][peer['id']]
    if 't3_linked_messages_offline' in step:
        require(t3 is not None, 'linked offline needs a t3_projects fixture')
        t3.linked_messages_offline = step['t3_linked_messages_offline']
    if step.get('t3_disconnect'):
        require(t3 is not None, 't3_disconnect needs a t3_projects fixture')
        t3.disconnect()
    if step.get('t3_reconnect'):
        require(t3 is not None, 't3_reconnect needs a t3_projects fixture')
        t3.reconnect()
    if 'key_sequence' in step:
        require(ctx.key_sequence is None, 'Finish the previous key sequence first')
        if 'stable_frames' in step:
            stable_key_frames(rig, step, ctx.output, ctx.frames_dir, ctx.check)
        else:
            ctx.key_sequence = rig.start_key_sequence(step['key_sequence'], step.get('mods', ()))
    if step.get('finish_key_sequence'):
        require(ctx.key_sequence is not None, 'No key sequence to finish')
        require(ctx.key_sequence.wait(timeout=15) == 0, 'Key sequence failed')
        ctx.key_sequence = None
    if 'start_process' in step:
        name = step['start_process']
        require(Path(name).name == name, 'start_process takes a bare name')
        require(subprocess.run(['pgrep', '-x', name]).returncode == 1,
                f'A {name} process is already running on this host')
        fake = ctx.root / 'processes' / name
        fake.parent.mkdir(exist_ok=True)
        shutil.copy2(shutil.which('sleep'), fake)
        ctx.side_procs.append(subprocess.Popen([fake, '3600']))
    if step.get('focus_round_trip'):
        command('swaymsg', 'workspace', 'number', '2', env=rig.env, capture_output=True, timeout=10)
        time.sleep(.5)
        command('swaymsg', 'workspace', 'number', '1', env=rig.env, capture_output=True, timeout=10)
    if 'mark_window' in step:
        mark = step['mark_window']
        require(re.fullmatch(r'[a-zA-Z0-9_-]+', mark), 'Expected a window mark')
        command('swaymsg', f'mark --add {mark}', env=rig.env, capture_output=True, timeout=10)
    if 'focus_window' in step:
        mark = step['focus_window']
        require(re.fullmatch(r'[a-zA-Z0-9_-]+', mark), 'Expected a window mark')
        command('swaymsg', f'[con_mark="^{mark}$"] focus', env=rig.env, capture_output=True, timeout=10)


def act(rig, spec):
    """Deliver a step's keys/click without settling sleeps; returns the time just
    before the final input event is sent."""
    if spec.get('close_window'):
        started = time.monotonic()
        command('swaymsg', 'kill', env=rig.env, capture_output=True, timeout=10)
        return started
    if 'click' in spec:
        wlr = lambda *a: subprocess.run(['wlrctl', 'pointer', *map(str, a)], env=rig.env, check=True)
        wlr('move', -10000, -10000)
        wlr('move', *spec['click'])
        time.sleep(.3)
        started = time.monotonic()
        wlr('click', 'left')
        return started
    if 'hover' in spec:
        started = time.monotonic()
        rig.move_pointer(*spec['hover'])
        return started
    args = []
    for m in spec.get('mods', ()):
        args += ['-M', m]
    for name in spec['keys']:
        args += ['-k', name]
    for m in reversed(spec.get('mods', ())):
        args += ['-m', m]
    started = time.monotonic()
    subprocess.run(['wtype', *args], env=rig.env, check=True)
    return started


def grab(rig, path):
    start = time.monotonic()
    subprocess.run(['grim', '-t', 'ppm', str(path)], env=rig.env, check=True)
    return start, time.monotonic(), path


def stable_key_frames(rig, step, output, scratch, check):
    """Compare every captured frame during a key sequence, at full RGB precision."""
    rule = step['stable_frames']
    x, y, width, height = rule['region']
    before = output / f"{rule['from']}.png"
    expected = command('convert', before, '-crop', f'{width}x{height}+{x}+{y}',
                       '+repage', '-depth', '8', 'rgb:-', capture_output=True).stdout
    frame = scratch / 'key-sequence.ppm'
    started = time.monotonic()
    check['stable_frames'] = 0
    check['max_changed_pixels'] = 0
    process = rig.start_key_sequence(step['key_sequence'], step.get('mods', ()))
    while True:
        grab(rig, frame)
        with frame.open('rb') as stream:
            require(stream.readline() == b'P6\n', 'Expected a raw RGB frame')
            frame_width, frame_height = map(int, stream.readline().split())
            require(stream.readline() == b'255\n', 'Expected eight-bit RGB channels')
            require(x + width <= frame_width and y + height <= frame_height,
                    'Stable frame region exceeds the screenshot')
            rgb = stream.read()
        stride = frame_width * 3
        actual = b''.join(rgb[row * stride + x * 3:row * stride + (x + width) * 3]
                          for row in range(y, y + height))
        check['stable_frames'] += 1
        if actual != expected:
            check['max_changed_pixels'] = sum(
                actual[i:i + 3] != expected[i:i + 3] for i in range(0, len(actual), 3))
            command('convert', frame, check['screenshot'])
            raise AssertionError(check)
        if process.poll() is not None:
            require(process.returncode == 0, 'Key sequence failed')
            break
        require(time.monotonic() - started < 15, 'Key sequence timed out')
    require(check['stable_frames'] >= rule.get('min_frames', 2), check)


def wait_first_frame(root, proc, previous_launches=()):
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        for event in trace_events(root):
            if (event.get('launch') not in previous_launches
                    and event.get('phase') == 'ui_scale'
                    and event.get('details', {}).get('reason') == 'first_frame'):
                return time.monotonic(), event
        if proc.poll() is not None:
            raise RuntimeError(f'App exited before first frame: {proc.returncode}')
        time.sleep(.05)
    raise AssertionError('No first-frame diagnostic within 45s')


def timed_step(rig, step, scenario, output, scratch, check, *, first_frame=None, proc=None, root=None):
    """Measure input or observed first frame -> condition. Frames are grabbed back to back with their
    timestamps and read (OCR) only afterwards, so reading costs no latency.
    Reported `ms` is when the grab that first showed the condition finished: an
    upper bound (`ms_lower` is when that grab started). The condition must be
    false in a frame taken before the action, or an unfired action would pass."""
    name, region = step['id'], scenario['region']
    app_exits = bool(step.get('app_exits'))
    if app_exits:
        require(proc is not None and proc.poll() is None,
                f'Timed step {name} expects a running app before exit')
    else:
        require('text' in step or 'pixels' in step, f'Timed step {name} needs a text or pixels condition')
    probe = step.get('probe')
    cache = {}

    def holds(frame, rule):
        key = (frame[2], id(rule))
        if key not in cache:
            cache[key] = condition(frame[2], rule, region)
        return cache[key]

    def check_baseline(baseline):
        if not app_exits:
            require(not holds(baseline, step)[0], {'id': name, 'error': 'condition already true before the action'})
        if probe:
            require(not holds(baseline, probe)[0], {'id': name, 'error': 'probe condition already true before the action'})

    # OCR can outlast an autosave timer between typing and the timed input.
    # Keep the same pre-input frame and assertions, but allow reading it later.
    deferred = first_frame is None and step.get('defer_baseline_check', False)
    if first_frame is None:
        baseline = grab(rig, scratch / f'{name}-base.ppm')
        if not deferred:
            check_baseline(baseline)
        if 'click_word' in step and 'click' not in step:
            found = words(baseline[2], step.get('click_region', region))
            matches = [word for word in found if word['text'] == step['click_word']]
            require(len(matches) == 1, {'click_word': step['click_word'], 'words': found})
            word = matches[0]
            step = {
                **step,
                'click': [
                    (word['left'] + word['right']) // 2,
                    (word['top'] + word['bottom']) // 2,
                ],
            }
        t0 = act(rig, step)
    else:
        require(not (probe or 'keys' in step or 'click' in step),
                f'First-frame step {name} cannot send input')
        check['from'] = 'first_frame_observed'
        t0 = first_frame
    window = max(step['max_ms'] * 1.5, step['max_ms'] + 500) / 1000
    if probe:
        window = max(window, probe.get('after_ms', 0) / 1000 + max(probe['max_ms'] * 1.5, probe['max_ms'] + 500) / 1000)
    frames, t1, exit_time, exit_code = [], None, None, None
    while time.monotonic() - t0 < window:
        if app_exits and proc.poll() is not None:
            exit_time = time.monotonic()
            exit_code = proc.returncode
            break
        if probe and t1 is None and (time.monotonic() - t0) * 1000 >= probe.get('after_ms', 0):
            t1 = act(rig, probe)
        frames.append(grab(rig, scratch / f'{name}-{len(frames):03d}.ppm'))
        if app_exits and proc.poll() is not None:
            exit_time = time.monotonic()
            exit_code = proc.returncode
            break
    check['disk_pressure'] = disk_pressure()
    if deferred:
        check_baseline(baseline)
    # Identical consecutive frames need one reading.
    digests = {f[2]: hashlib.md5(f[2].read_bytes()).hexdigest() for f in frames}
    by_digest = {}

    def reads(frame, rule):
        key = (digests[frame[2]], id(rule))
        if key not in by_digest:
            by_digest[key] = condition(frame[2], rule, region)
        return by_digest[key]

    def first(rule, since):
        for frame in frames:
            if frame[0] >= since:
                ok, details = reads(frame, rule)
                if ok:
                    return frame, details
        return None, None

    shot = output / f'{name}.png'
    check['screenshot'] = str(shot)
    check['max_ms'] = step['max_ms']
    if app_exits:
        last_frame = frames[-1] if frames else baseline
        command('convert', last_frame[2], shot)
        if exit_time is None:
            raise AssertionError({**check, 'error': f'app did not exit within {round(window * 1000)} ms'})
        check['ms'] = round((exit_time - t0) * 1000)
        check['exit_code'] = exit_code
        if root is not None:
            check_quit(exit_code, trace_events(root), check)
        require(exit_code == 0, check)
        require(check['ms'] <= step['max_ms'], check)
    else:
        frame, details = first(step, t0)
        command('convert', (frame or frames[-1])[2], shot)
        if frame is None:
            check['text'] = reads(frames[-1], step)[1]
            raise AssertionError({**check, 'error': f'condition not seen within {round(window * 1000)} ms'})
        check.update(details)
        check['frame'] = frames.index(frame) + 1
        check['ms'] = round((frame[1] - t0) * 1000)
        check['ms_lower'] = round((frame[0] - t0) * 1000)
        require(check['ms'] <= step['max_ms'], check)
        if step.get('first_frame'):
            require(check['frame'] == 1, check)
    if probe:
        if t1 is None:
            raise AssertionError({**check, 'error': 'app exited before probe was issued'})
        pframe, pdetails = first(probe, t1)
        check['probe'] = {'after_ms': probe.get('after_ms', 0), 'max_ms': probe['max_ms'],
                          'issued_ms': round((t1 - t0) * 1000)}
        if pframe is None:
            if frames:
                command('convert', frames[-1][2], output / f'{name}-probe.png')
            raise AssertionError({**check, 'error': 'probe effect never appeared'})
        command('convert', pframe[2], output / f'{name}-probe.png')
        check['probe'].update(pdetails)
        check['probe']['ms'] = round((pframe[1] - t1) * 1000)
        check['probe']['ms_lower'] = round((pframe[0] - t1) * 1000)
        require(check['probe']['ms'] <= probe['max_ms'], check)
    for path in scratch.glob(f'{name}-*.ppm'):
        path.unlink()
    return shot


def is_appimage(path):
    with open(path, 'rb') as stream:
        return stream.read(11)[8:] == b'AI\x02'


def appimage_decoder(pid):
    """Find the running FFmpeg below the AppImage, including worker-thread children."""
    pending = [(pid, None)]
    while pending:
        pid, parent_exe = pending.pop()
        process = Path('/proc') / str(pid)
        try:
            exe = (process / 'exe').readlink()
        except OSError:
            continue
        if parent_exe and parent_exe.parts[-3:] == ('usr', 'bin', 'okilum'):
            expected = parent_exe.parents[1] / 'libexec/okilum/ffmpeg'
            if exe == expected:
                with (process / 'exe').open('rb') as stream:
                    return {
                        'path': str(exe.relative_to(parent_exe.parents[2])),
                        'sha256': hashlib.file_digest(stream, 'sha256').hexdigest(),
                    }
        for thread in (process / 'task').glob('*/children'):
            try:
                children = thread.read_text().split()
            except OSError:
                continue
            pending.extend((int(child), exe) for child in children)
    return None


def run(args, scenario, output, result):
    if scenario.get('appimage') and not args.binary:
        require(os.environ.get('BUILD_SLOT_PROJECT') == 'okilum',
                'AppImage builds require an Okilum build slot')
        (ROOT / 'dist').mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='verify-', dir=ROOT / 'dist') as directory:
            build_env = dict(os.environ, OKILUM_APPIMAGE_QA_DIR=str(Path(directory).relative_to(ROOT)))
            start = time.monotonic()
            command('bash', 'scripts/appimage/build.sh', cwd=ROOT, env=build_env)
            result['build_seconds'] = round(time.monotonic() - start, 3)
            args.binary = str(Path(directory) / 'Okilum-x86_64.AppImage')
            run_app(args, scenario, output, result)
    else:
        run_app(args, scenario, output, result)


def start_fake_kibana(server, spec, vault, state, log):
    """Debug `fake_kibana` on a free loopback port plus the vault's saved sources.

    Writes only what the app itself would have written before: the vault's
    link identity and saved sources in the isolated state directory. Returns
    the process, the endpoint, the first source link and the vault link id.
    """
    import uuid
    require(set(spec) <= {'scenario', 'source', 'sources', 'outage_after', 'outage_for'},
            f'Unknown kibana keys: {spec}')
    mode = spec.get('scenario', 'sync')
    outage_keys = {'outage_after', 'outage_for'}
    require(set(spec) & outage_keys == (outage_keys if mode == 'live' else set()),
            'kibana live requires outage_after and outage_for; other modes omit both')
    outage_args = []
    if mode == 'live':
        for key in ('outage_after', 'outage_for'):
            seconds = spec[key]
            require(type(seconds) is int and 0 < seconds < 2**32,
                    f'kibana {key} must be positive integer seconds')
            outage_args.extend(('--' + key.replace('_', '-'), str(seconds)))
    require(not {'source', 'sources'} <= set(spec), 'Use kibana source or sources')
    source_specs = spec.get('sources', [spec.get('source', {})])
    require(isinstance(source_specs, list) and source_specs, 'kibana sources must be a nonempty list')
    for source_spec in source_specs:
        require(isinstance(source_spec, dict) and
                set(source_spec) <= {'name', 'pattern', 'time_field', 'columns', 'from', 'to', 'sort'},
                f'Unknown kibana source keys: {source_spec}')
    with socket.socket() as probe:
        probe.bind(('127.0.0.1', 0))
        port = probe.getsockname()[1]
    proc = subprocess.Popen([server, f'127.0.0.1:{port}', mode, *outage_args],
                            stdout=log, stderr=log,
                            env={**os.environ, 'OKILUM_FAKE_KIBANA_LOG_REQUESTS': '1'})
    deadline = time.monotonic() + 15
    while True:
        require(proc.poll() is None, f'fake_kibana exited: {proc.returncode}')
        try:
            socket.create_connection(('127.0.0.1', port), timeout=1).close()
            break
        except OSError:
            require(time.monotonic() < deadline, 'fake_kibana did not listen within 15s')
            time.sleep(.1)
    endpoint = f'http://127.0.0.1:{port}'
    identity = vault / '.okilum/link-identity.json'
    if identity.exists():
        vault_id = json.loads(identity.read_text())['id']
    else:
        vault_id = str(uuid.uuid4())
        identity.parent.mkdir(exist_ok=True)
        identity.write_text(json.dumps({'version': 1, 'id': vault_id}))
    saved_sources = []
    for source_spec in source_specs:
        pattern = source_spec.get('pattern', 'remote-*:events')
        time_field = source_spec.get('time_field', '@timestamp')
        discover = {
            'data_view': pattern,
            'query': {'language': 'kuery', 'query': ''},
            'filters': [],
            'columns': source_spec.get('columns', []),
            'sort': [{'field': time_field, 'order': source_spec.get('sort', 'desc')}],
            'time': {'from': source_spec.get('from', '2026-11-01T00:00:00Z'),
                     'to': source_spec.get('to', '2026-11-05T00:00:00Z')},
            'refresh_paused': True,
        }
        saved_sources.append({
            'id': str(uuid.uuid4()), 'name': source_spec.get('name', 'Synthetic Kibana'),
            'endpoint': endpoint, 'discover': discover, 'index_pattern': pattern,
            'time_field': time_field, 'scope_fields': [],
        })
    # remote_log::vault_scope: SHA-256 of the canonical vault path.
    scope = hashlib.sha256(os.fsencode(vault.resolve())).hexdigest()
    sources = state / 'remote-log-sources'
    sources.mkdir(parents=True, exist_ok=True)
    (sources / f'{scope}.json').write_text(json.dumps(saved_sources, indent=2))
    first = saved_sources[0]
    payload = json.dumps({'version': 1, 'vault_id': vault_id, 'source_id': first['id'],
                          'state': first['discover']}, separators=(',', ':'))
    link = 'okilum://logs?v=1&payload=' + base64.urlsafe_b64encode(payload.encode()).decode().rstrip('=')
    return proc, endpoint, link, vault_id


def scratch_parent(args, output):
    # The pool stops the old scope and empties this directory while holding
    # the slot lock. Never silently fall back to a shared temporary directory.
    slot = os.environ.get('BUILD_SLOT_DIR')
    if not slot and not args.in_slot:
        return None  # Standalone --binary on a rig host.
    require(slot, 'Missing BUILD_SLOT_DIR in slot')
    parent = Path(slot) / 'tmp'
    require(parent.is_absolute() and parent.resolve(strict=True) == parent
            and parent.is_dir() and parent.stat().st_uid == os.getuid(),
            f'Unsafe slot temporary directory: {parent}')
    for protected in (output.resolve(), (Path.home() / 'work/qa-evidence').resolve()):
        require(not parent.is_relative_to(protected) and not protected.is_relative_to(parent),
                f'Slot temporary directory overlaps evidence: {parent}')
    return parent


def disk_pressure(source=Path('/proc/pressure/io')):
    """Share of the last 10 s in which every task waited for a disk; None if unknown."""
    try:
        match = re.search(r'^full avg10=([0-9.]+)', source.read_text(), re.M)
    except OSError:
        return None
    return float(match[1]) if match else None


def wait_for_quiet_disk(result, read=disk_pressure, sleep=time.sleep, limit=5.0, tries=60):
    """A slow_fsync_ms scenario times the app behind a disk of known speed. The rig
    shares its disk: under load one real write took minutes, and the limits then
    measured the rig (#4436). Waits up to 5 minutes and records what it found."""
    for waited in range(tries + 1):
        pressure = read()
        if pressure is None or pressure < limit or waited == tries:
            break
        sleep(5)
    result['disk_pressure'] = {'before': pressure, 'waited_seconds': waited * 5}


def run_app(args, scenario, output, result):
    from native_binary_guard import require_app_binary
    from wayland_rig import Rig

    app = scenario.get('app', 'okilum')
    require(app in ('okilum', 'okilum-pdf'), f'Unknown app: {app}')
    result['app'] = app

    if not args.binary:
        if not os.environ.get('CARGO_TARGET_DIR') or os.environ.get('BUILD_SLOT_PROJECT') != 'okilum':
            raise RuntimeError('Builds require a build slot (CARGO_TARGET_DIR missing)')
        start = time.monotonic()
        command('bash', 'scripts/vendor-setup.sh', cwd=ROOT)
        build_env = os.environ.copy()
        if 'build_version' in scenario:
            version = scenario['build_version']
            require(app == 'okilum' and type(version) is int and 0 < version < 2**64,
                    'build_version requires a positive Okilum build number')
            build_env['OKILUM_BUILD_VERSION'] = str(version)
        if 'build_change_history' in scenario:
            build_env['OKILUM_CHANGE_HISTORY'] = scenario['build_change_history']
        if 'build_test_build' in scenario:
            build_env['OKILUM_TEST_BUILD'] = scenario['build_test_build']
        if app == 'okilum-pdf':
            command('cargo', 'build', '-p', 'okilum-pdf-app', '--bin', 'okilum-pdf', cwd=ROOT)
            result['build_seconds'] = round(time.monotonic() - start, 3)
            args.binary = str(Path(os.environ['CARGO_TARGET_DIR']) / 'debug/okilum-pdf')
        else:
            command('cargo', 'build', '-p', 'okilum-shell', '--bin', 'okilum', cwd=ROOT,
                    env=build_env)
            result['build_seconds'] = round(time.monotonic() - start, 3)
            if args.measure_incremental:
                source = ROOT / 'crates/okilum-shell/src/ui_zoom.rs'
                original = source.read_bytes()
                try:
                    needle = b'pub(crate) fn init(cx: &mut App) {\n'
                    require(original.count(needle) == 1, 'Incremental probe insertion point moved')
                    source.write_bytes(original.replace(needle, needle + b'    std::hint::black_box(());\n'))
                    start = time.monotonic()
                    command('cargo', 'build', '-p', 'okilum-shell', '--bin', 'okilum', cwd=ROOT,
                            env=build_env)
                    result['one_line_incremental_seconds'] = round(time.monotonic() - start, 3)
                finally:
                    source.write_bytes(original)
            args.binary = str(Path(os.environ['CARGO_TARGET_DIR']) / 'debug/okilum')
            if 'kibana' in scenario:
                command('cargo', 'build', '-p', 'okilum-core', '--example', 'fake_kibana',
                        cwd=ROOT, env=build_env)
        pdfium_setup = ROOT / 'scripts/pdfium-setup.py'
        if pdfium_setup.is_file() and (
            app == 'okilum-pdf'
            or any(spec['kind'] == 'pdf' for spec in scenario.get('generate', ()))
        ):
            profile = Path(args.binary).parent
            platform = 'linux-arm64' if os.uname().machine == 'aarch64' else 'linux-x64'
            command(sys.executable, str(pdfium_setup), platform, str(profile),
                    str(profile / 'pdfium-licenses'))
    binary = str(Path(args.binary).resolve())
    appimage = scenario.get('appimage', False)
    # A published AppImage given with --binary runs below a wrapper too. Ending only
    # the wrapper leaves Okilum writing into the scratch folder while it is removed.
    wrapped = appimage or is_appimage(binary)
    appimage_env = {}
    if appimage:
        require(is_appimage(binary), 'Expected a type 2 AppImage')
        appimage_env['APPIMAGE_EXTRACT_AND_RUN'] = '1'
        result['appimage_bytes'] = Path(binary).stat().st_size
    parent = scratch_parent(args, output)
    with tempfile.TemporaryDirectory(prefix='okilum-verify-', dir=parent) as scratch, ExitStack() as cleanup:
        root = Path(scratch)
        if appimage:
            # --build-info extracts the image too, before the rig starts.
            app_tmp = root / 'app-tmp'
            app_tmp.mkdir()
            appimage_env['TMPDIR'] = str(app_tmp)
        try:
            require_app_binary(binary, env={**os.environ, **appimage_env})
        except SystemExit as error:
            raise RuntimeError(f'Native binary guard refused the app (exit {error.code})') from error
        with open(binary, 'rb') as stream:
            result['binary_sha256'] = hashlib.file_digest(stream, 'sha256').hexdigest()
        for tool in ('sway', 'wtype', 'wlrctl', 'grim', 'dbus-launch', 'convert', 'tesseract'):
            if not shutil.which(tool):
                raise RuntimeError(f'Missing Linux acceptance dependency: {tool}')
        vault = root / ('brain' if any('cutover' in step for step in scenario['steps']) else 'vault')
        if args.scratch_vault is None:
            vault.mkdir()
        else:
            shutil.copytree(args.scratch_vault, vault)
        canary = NetworkCanary(favicon=scenario.get('favicon_canary', False)) if (
            scenario.get('network_canary') or scenario.get('favicon_canary')) else None
        if 'note' in scenario:
            note = scenario['note']
            if canary is not None:
                note = note.replace('{canary_url}', canary.url)
            (vault / 'scenario.md').write_text(note)
        copy_vault_fixture(vault, scenario.get('vault'))
        generate = scenario.get('generate', ())
        if canary is not None:
            result['canary_control'] = 1
            generate = [{**spec, 'text': spec['text'].replace('{canary_url}', canary.url)}
                        if 'text' in spec else spec for spec in generate]
        write_fixtures(vault, generate)
        snapshot_digests = {}
        for name in scenario.get('snapshot_vault_files', ()):
            path = (vault / name).resolve()
            require(path.is_relative_to(vault), f'Snapshot must stay inside the vault: {name}')
            with path.open('rb') as stream:
                snapshot_digests[name] = hashlib.file_digest(stream, 'sha256').hexdigest()
        slow_io_env = {}
        if 'slow_metadata' in scenario or scenario.get('slow_pdf_output'):
            require(app == 'okilum-pdf', 'Slow file fixture requires the PDF app')
        if (
                {'slow_metadata', 'slow_pdf_output', 'slow_recent_validation',
                 'slow_saved_target_validation', 'slow_fsync_ms'} & scenario.keys()
        ):
            library = root / 'slow-metadata.so'
            command('gcc', '-shared', '-fPIC', str(ROOT / 'scripts/qa/slow-metadata.c'),
                    '-o', str(library), '-ldl')
            slow_io_env['LD_PRELOAD'] = str(library)
        if 'slow_fsync_ms' in scenario:
            delay = scenario['slow_fsync_ms']
            require(type(delay) is int and 0 < delay <= 2000, 'slow_fsync_ms must be 1 to 2000')
            slow_io_env['OKILUM_VERIFY_SLOW_FSYNC_MS'] = str(delay)
            wait_for_quiet_disk(result)
        if 'slow_paste_ms' in scenario:
            delay = scenario['slow_paste_ms']
            require(type(delay) is int and 0 < delay <= 5000, 'slow_paste_ms must be 1 to 5000')
            slow_io_env['OKILUM_VERIFY_ASYNC_PASTE_MS'] = str(delay)
        if 'slow_metadata' in scenario:
            target = (vault / scenario['slow_metadata']).resolve()
            require(target.is_relative_to(vault), 'Slow metadata path must stay inside the vault')
            slow_io_env.update({
                'OKILUM_VERIFY_SLOW_METADATA': str(target),
                'OKILUM_VERIFY_SLOW_METADATA_MARKER': str(vault / '.verify-slow-metadata-started'),
            })
        if scenario.get('slow_pdf_output'):
            slow_io_env.update({
                'OKILUM_VERIFY_SLOW_PDF_OUTPUT': str(vault.resolve() / '.okilum-create-'),
                'OKILUM_VERIFY_SLOW_PDF_OUTPUT_MARKER': str(vault / '.verify-slow-pdf-output-started'),
            })
        for spec in scenario.get('generate_numbered', ()):
            write_fixtures(vault, ({'kind': 'text', 'path': path, 'text': spec['text'].format(i=i)}
                                   for i, path in enumerate(numbered_paths(spec))))
        rebase_jsonl_dates(vault, scenario.get('jsonl_latest_days_ago', {}))
        apply_mtimes(vault, scenario.get('mtime', {}), result)
        if scenario.get('vault_read_only'):
            # Like an archived vault after `chmod -R a-w`: every file and folder.
            for directory, _, files in os.walk(vault, topdown=False):
                for name in files:
                    (Path(directory) / name).chmod(0o444)
                Path(directory).chmod(0o555)
            require(not os.access(vault / '.okilum', os.W_OK) and not os.access(vault, os.W_OK),
                    'The read-only fixture vault is writable')
            result['vault_read_only'] = True
        for step in scenario['steps']:
            if 'text' in step:
                for name, mtime in result.get('vault_mtimes', {}).items():
                    day = lambda text: text.replace('{mtime_day:' + name + '}', mtime['jerusalem_day'])
                    step['text'] = ([day(text) for text in step['text']]
                                    if isinstance(step['text'], list) else day(step['text']))
        frames_dir = root / 'frames'
        frames_dir.mkdir()
        outside_dir = root / 'outside'
        outside_file = outside_dir / 'External note.md'
        if 'outside_note' in scenario:
            outside_dir.mkdir(exist_ok=True)
            outside_file.write_text(scenario['outside_note'])
        for spec in scenario.get('generate', ()):
            if spec.get('kind') == 'symlink' and spec.get('outside'):
                require('outside_note' in scenario or 'outside_generate' in scenario,
                        'An outside symlink needs outside_note or outside_generate')
                link = vault / spec['path']
                link.parent.mkdir(parents=True, exist_ok=True)
                require(not link.exists(), f'Outside symlink already exists: {spec["path"]}')
                link.symlink_to(os.path.relpath(outside_file, link.parent))
        if 'outside_generate' in scenario:
            outside_dir.mkdir(exist_ok=True)
            write_fixtures(outside_dir, scenario['outside_generate'])
        companion = None
        if 'companion_vault' in scenario:
            spec = scenario['companion_vault']
            companion = root / spec.get('dir', 'companion')
            companion.mkdir()
            write_fixtures(companion, spec.get('generate', ()))
        state = root / 'home/state/okilum'
        state.mkdir(parents=True)
        if 'state_disk_mib' in scenario:
            cleanup.enter_context(small_state_disk(state, scenario['state_disk_mib']))
        if 'known_vaults' in scenario:
            # Ordered most recently opened first. An entry without a note
            # represents a vault whose recorded folder is now unavailable.
            documents = {}
            for spec in scenario['known_vaults']:
                folder = (root / spec['path']).resolve()
                require(folder.is_relative_to(root) and folder != root,
                        f'Known vault must stay inside the rig: {folder}')
                documents[str(folder)] = 'index.md'
                if 'note' in spec:
                    folder.mkdir(parents=True)
                    (folder / 'index.md').write_text(spec['note'], encoding='utf-8')
                    if 'name' in spec:
                        (folder / '.okilum').mkdir()
                        (folder / '.okilum/vault.json').write_text(
                            json.dumps({'version': 1, 'name': spec['name']}))
            (state / 'update-session.json').write_text(json.dumps({
                'schema': 1, 'last_documents': documents, 'recent_roots': list(documents),
            }))
        if 'sidebar_state' in scenario:
            key = hashlib.sha256(os.fsencode(vault)).hexdigest()[:24]
            sidebar = state / 'sidebar'
            sidebar.mkdir()
            (sidebar / f'{key}.json').write_text(json.dumps(scenario['sidebar_state']))
        reader_ui = {
            'version': 1, 'appearance': scenario.get('appearance', 'light'),
            **scenario.get('preferences', {}),
        }
        if 'slow_recent_validation' in scenario:
            slow_root = str((root / scenario['slow_recent_validation']).resolve())
            require(app == 'okilum' and scenario.get('start_screen') and
                    'known_vaults' in scenario and slow_root in documents,
                    'Slow recent validation requires an unrelated known vault and saved startup')
            (state / 'open-windows.json').write_text(json.dumps({
                'version': 1, 'roots': [str(vault)], 'notes': ['scenario.md'],
                'single_file': [False],
            }))
            reader_ui['vaults'] = {str(vault): {
                'note': 'scenario.md', 'workspace_view': {'files': {'sidebar_tab': 'tree'}},
            }}
            slow_io_env.update(OKILUM_VERIFY_SLOW_HISTORY_ROOT=slow_root,
                               OKILUM_VERIFY_SLOW_HISTORY_MARKER=str(root / 'slow-history-started'))
        if scenario.get('slow_saved_target_validation'):
            require(app == 'okilum', 'Slow saved target validation requires the Reader app')
            vault_path = str(vault.resolve())
            (state / 'open-windows.json').write_text(json.dumps({
                'version': 1, 'roots': [vault_path], 'notes': ['scenario.md'],
                'single_file': [False],
            }))
            reader_ui['vaults'] = {
                vault_path: {
                    'note': 'scenario.md',
                    'workspace_view': {'files': {'sidebar_tab': 'tree'}},
                },
            }
            slow_io_env.update(
                OKILUM_VERIFY_SLOW_SAVED_TARGET=vault_path,
                OKILUM_VERIFY_SLOW_SAVED_TARGET_MARKER=str(root / 'slow-saved-target-started'),
            )
        (state / 'reader-ui.json').write_text(json.dumps(reader_ui))
        features = dict(scenario.get('features', {}))
        if 'kibana' in scenario and 'logs' not in features:
            features['logs'] = True
        if features or 'features' in scenario:
            (state / 'features.json').write_text(json.dumps(features))
        for spec in scenario.get('state_files', ()):
            rel = spec['path']
            if '{vault_scope}' in rel:
                rel = rel.replace('{vault_scope}', hashlib.sha256(os.fsencode(vault.resolve())).hexdigest())
            require(not Path(rel).is_absolute() and '..' not in Path(rel).parts,
                    f'State fixture path must stay inside state: {rel}')
            target = state / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            if 'base64' in spec:
                target.write_bytes(base64.b64decode(spec['base64']))
            else:
                target.write_text(spec['text'], encoding='utf-8')
        apply_mtimes(state, scenario.get('state_mtime', {}), result, 'state_mtimes')
        if scenario.get('hold_panel_widths'):
            panel_widths_file(state).parent.mkdir(parents=True, exist_ok=True)
            os.mkfifo(panel_widths_file(state))
        rig_options = scenario.get('rig', {})
        require(set(rig_options) <= {'output_scale', 'floating', 'persistent_pointer', 'audio_sink', 'bare_floating'},
                f'Unknown rig keys: {rig_options}')
        rig = Rig(root, 1366, input_methods=None, runtime_parent=parent, **rig_options)
        rig.env['OKILUM_STATE_DIR'] = str(state)
        if 'slow_recent_validation' in scenario:
            # The rig still owns HOME and XDG_STATE_HOME. The explicit override
            # would exempt this otherwise isolated history from pruning.
            rig.env.pop('OKILUM_STATE_DIR')
        reader_perf = output / 'reader-perf.json'
        if any(step.get('reader_perf_open_layout') for step in scenario['steps']):
            reader_perf.unlink(missing_ok=True)
            rig.env['OKILUM_READER_PERF_PROBE'] = str(reader_perf)
        if appimage:
            # Fixture generation and compositor tools still use the rig host's
            # PATH. The app and its children get only the ALSA fixture helper.
            app_path = root / 'app-path'
            app_path.mkdir()
            (app_path / 'python3').symlink_to(sys.executable)
            appimage_env['PATH'] = str(app_path)
            result['host_ffmpeg_hidden'] = shutil.which('ffmpeg', path=str(app_path)) is None
            require(result['host_ffmpeg_hidden'], 'Host FFmpeg is visible to the app')
        data = Path(rig.env['XDG_DATA_HOME'])
        # Fixtures under XDG_CONFIG_HOME (`config_files`), with `{config}`
        # expanded to that folder, and extra app environment (`env`).
        config_home = Path(rig.env['XDG_CONFIG_HOME'])
        config_home.mkdir(parents=True, exist_ok=True)
        for spec in scenario.get('config_files', ()):
            source = expand_rest_sha256(spec['source'].replace('{config}', str(config_home)))
            create_vault_text(config_home, {**spec, 'source': source})
        for key, value in scenario.get('env', {}).items():
            require(isinstance(value, str) and key.isidentifier(), f'Invalid env entry: {key}')
            rig.env[key] = (value.replace('{scratch}', str(root))
                            .replace('{companion}', str(companion or '')))
        proc = None
        t3 = None
        t3_opened_url = None
        opened_url_file = None
        feedback_intake_server = None
        languagetool_server = None
        languagetool_log = None
        feedback_intake_endpoint = None
        update_proxy = None
        side_procs = []
        dns_marker = None
        dns_min_attempts = 2
        try:
            if scenario.get('accessibility'):
                # Request AccessKit text runs on the rig's private session bus.
                require(getattr(rig, 'dbus_pid', None), 'private D-Bus session required')
                command('gdbus', 'call', '--session', '--dest', 'org.a11y.Bus',
                        '--object-path', '/org/a11y/bus', '--method',
                        'org.freedesktop.DBus.Properties.Set', 'org.a11y.Status',
                        'IsEnabled', '<true>', env=rig.env)
            for spec in scenario.get('data_files', ()):
                create_vault_text(data, spec)
            kibana_link = None
            if 'kibana' in scenario:
                # The debug example beside the app binary (`--binary` runs need it there too).
                server = Path(binary).parent / 'examples/fake_kibana'
                require(server.is_file(), f'fake_kibana not built: {server}')
                kibana_proc, result['kibana_endpoint'], kibana_link, kibana_vault_id = start_fake_kibana(
                    str(server), scenario['kibana'], vault, state,
                    (output / 'fake-kibana.log').open('w'))
                side_procs.append(kibana_proc)
                source_files = state / 'remote-log-sources'
                kibana_sources = {p.name: p.read_bytes() for p in source_files.glob('*.json')}
                # Debug builds save `Export loaded JSONL` here instead of
                # asking through a file portal the rig does not have.
                kibana_export = output / 'kibana-export.jsonl'
                rig.env['OKILUM_VERIFY_SAVE_PATH'] = str(kibana_export)
            if 'feedback_export' in scenario:
                feedback_manifest = output / 'feedback-export.json'
                feedback_last_report_dir = None
                feedback_last_diagnostics_log = None
                feedback_attach = output / 'feedback-attach.png'
                feedback_attach.write_bytes(base64.b64decode(
                    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=='))
                rig.env['OKILUM_VERIFY_FEEDBACK_ATTACH'] = str(feedback_attach)
                rig.env['OKILUM_VERIFY_FEEDBACK_MANIFEST'] = str(feedback_manifest)
                rig.env['OKILUM_VERIFY_OPEN_FEEDBACK'] = '1'
            if scenario.get('languagetool_mock'):
                languagetool_server, result['languagetool_endpoint'], languagetool_log = (
                    start_languagetool_mock(output, scenario['languagetool_mock']))
                # `preferences` may name the mock's URL, so a scenario starts
                # with Settings → Spelling already pointing at it (#3929).
                ui_file = state / 'reader-ui.json'
                ui_text = ui_file.read_text(encoding='utf-8')
                if '{languagetool_endpoint}' in ui_text:
                    ui_file.write_text(ui_text.replace(
                        '{languagetool_endpoint}', result['languagetool_endpoint']), encoding='utf-8')
            if scenario.get('feedback_intake'):
                feedback_intake_server, feedback_intake_endpoint = start_feedback_intake(output, scenario['feedback_intake'])
                result['feedback_intake_endpoint'] = feedback_intake_endpoint
                rig.env['OKILUM_VERIFY_FEEDBACK_ENDPOINT'] = feedback_intake_endpoint
                rig.env['OKILUM_VERIFY_OPEN_FEEDBACK'] = '1'
                intake_cfg = scenario['feedback_intake']
                if isinstance(intake_cfg, dict) and intake_cfg.get('attach_images'):
                    attach_paths = []
                    for idx, spec in enumerate(intake_cfg['attach_images'], start=1):
                        r, g, b = spec['color']
                        w, h = spec.get('size', [160, 120])
                        img_path = root / f'feedback-attach-{idx}.png'
                        command('convert', '-size', f'{w}x{h}', f'xc:rgb({r},{g},{b})', str(img_path))
                        attach_paths.append(str(img_path))
                    rig.env['OKILUM_VERIFY_FEEDBACK_ATTACH'] = os.pathsep.join(attach_paths)
            fault = scenario.get('stall_appimage_update')
            if fault:
                image = Path(rig.env['XDG_DATA_HOME']) / 'okilum/Okilum.AppImage'
                image.parent.mkdir(parents=True, exist_ok=True)
                image.write_bytes(b'AppImage update target fixture')
                image.chmod(0o700)
                rig.env['APPIMAGE'] = str(image)
                if fault in ('dns', 'dns_fallback', 'dns_fallback_blocked'):
                    shim = root / 'stall-update-dns.so'
                    command('cc', '-shared', '-fPIC', str(ROOT / 'scripts/appimage/stall-update-dns.c'),
                            '-o', str(shim), '-ldl')
                    dns_marker = root / 'dns-lookups'
                    dns_min_attempts = 1 if fault == 'dns_fallback' else 2
                    for name in ('https_proxy', 'http_proxy', 'all_proxy', 'no_proxy'):
                        rig.env.pop(name, None)
                        rig.env.pop(name.upper(), None)
                    rig.env.update(LD_PRELOAD=str(shim), OKILUM_VERIFY_DNS_MARKER=str(dns_marker))
                    if fault == 'dns_fallback_blocked':
                        rig.env['OKILUM_VERIFY_BLOCK_DOH'] = '1'
                    if fault == 'dns_fallback':
                        gpgv_bin = shutil.which('gpgv')
                        require(gpgv_bin is not None, 'gpgv is required for dns_fallback scenario')
                        fixture_bin = root / 'appimage-fixture'
                        fixture_bin.mkdir()
                        fixture = fixture_bin / 'okilum'
                        try:
                            os.link(binary, fixture)
                        except OSError:
                            shutil.copy2(binary, fixture)
                        binary = str(fixture)
                        (fixture_bin / 'gpgv').symlink_to(gpgv_bin)
                else:
                    update_proxy = socket.socket()
                    update_proxy.bind(('127.0.0.1', 0))
                    update_proxy.listen()
                    proxy_url = f'http://127.0.0.1:{update_proxy.getsockname()[1]}'
                    rig.env.update(https_proxy=proxy_url, HTTPS_PROXY=proxy_url,
                                   no_proxy='', NO_PROXY='')
            if 't3_projects' in scenario:
                from verify_t3_projects import Fixture, capture_open_url
                t3 = Fixture(scenario['t3_projects'], vault, state, outside=outside_dir)
                if any('t3_opened_url' in step for step in scenario['steps']):
                    t3_opened_url = capture_open_url(rig, root)
                rig.env['OKILUM_VERIFY_T3_ORIGIN'] = t3.origin
            if any('opened_url' in step or step.get('opened_url_absent')
                   for step in scenario['steps']):
                if t3_opened_url is not None:
                    opened_url_file = t3_opened_url
                else:
                    from verify_t3_projects import capture_open_url
                    opened_url_file = capture_open_url(rig, root)
            if 'cli_before_launch' in scenario:
                run_cli_probes(rig, binary, scenario['cli_before_launch'], vault, root, output, result)
            cursor_trace = any('cursor_shape' in step.get('window_drag', {})
                               for step in scenario['steps'])
            with (output / 'app.log').open('w') as log:
                def launch(note, *, restore=False, cutover=False, url=None):
                    if app == 'okilum-pdf':
                        argv = [binary]
                        if note is not None:
                            paths = [note] if isinstance(note, str) else list(note)
                            argv.extend(str(vault / p) for p in paths)
                        return subprocess.Popen(argv, env={**rig.env, **slow_io_env},
                                                stdout=log, stderr=log)
                    argv = [binary, '--index-dir', str(root / ('index-grove' if cutover else 'index'))]
                    if not restore and scenario.get('open_state'):
                        relative = Path(scenario['open_state'])
                        require(not relative.is_absolute() and '..' not in relative.parts,
                                'Startup file must stay inside state')
                        argv.append(str(state / relative))
                        return subprocess.Popen(argv, env=rig.env, stdout=log, stderr=log)
                    if not restore and not scenario.get('start_screen'):
                        argv.extend(['--vault', str(vault)])
                    if note is not None and not scenario.get('start_screen'):
                        argv.extend(['--note', note])
                    if not restore:
                        # Extra launch flags, e.g. `--query` (#3771).
                        argv.extend(str(a) for a in scenario.get('launch_args', ()))
                    if url is not None:
                        # A cold start through a link, as the desktop file's `%u` passes it (#4148).
                        require(restore and str(url).startswith('okilum://'),
                                'restart_url needs restart: session and an okilum:// URL')
                        argv.append(str(url))
                    launch_env = {**rig.env, **appimage_env, **slow_io_env}
                    if cursor_trace:
                        launch_env['WAYLAND_DEBUG'] = 'client'
                    launch_env['OKILUM_VERIFY_FAVICON_ORIGIN'] = (
                        canary.url if scenario.get('favicon_canary') else '')
                    if scenario.get('network_vault'):
                        launch_env['OKILUM_VERIFY_NETWORK_VAULT'] = str(vault)
                    if appimage:
                        for key in ('APPIMAGE', 'APPDIR', 'LD_LIBRARY_PATH'):
                            launch_env.pop(key, None)
                    return subprocess.Popen(argv, env=launch_env, stdout=log, stderr=log,
                                            start_new_session=wrapped)

                start = time.monotonic()
                default_open = None if app == 'okilum-pdf' else 'scenario.md'
                proc = launch(scenario.get('open', default_open))
                result['checks'] = []
                # The app's after-first-frame diagnostic, not a sleep/window-exists proxy.
                first_frame, event = wait_first_frame(root, proc)
                result['launch_to_first_frame_seconds'] = round(first_frame - start, 3)
                result['first_frame_event'] = event
                if 'slow_recent_validation' in scenario:
                    phases = [e for e in trace_events(root) if e.get('launch') == event['launch']]
                    validation = next(e for e in phases if e['phase'] == 'startup_history_and_root_validation')
                    duration = validation['details']['duration_ms']
                    result['startup_history_validation_ms'] = duration
                    require(duration < 4000, f'Saved startup waited for slow recent validation ({duration:.0f} ms)')
                if scenario.get('slow_saved_target_validation'):
                    phases = [e for e in trace_events(root) if e.get('launch') == event['launch']]
                    validation = next(
                        (e for e in phases if e['phase'] == 'startup_history_and_root_validation'),
                        None,
                    )
                    if validation is not None:
                        duration = validation['details']['duration_ms']
                        result['startup_history_validation_ms'] = duration
                        require(
                            duration < 4000,
                            f'Saved startup waited for slow target validation ({duration:.0f} ms)',
                        )
                if 'phase_order' in scenario:
                    phases = [e for e in trace_events(root) if e.get('launch') == event['launch']]
                    names = [e.get('phase') for e in phases]
                    expected = list(scenario['phase_order'])
                    positions = {}
                    for phase_name in expected:
                        require(
                            phase_name in names,
                            f'Expected phase {phase_name!r} missing from launch trace: {names}',
                        )
                        positions[phase_name] = names.index(phase_name)
                    result['phase_order'] = {'expected': expected, 'positions': positions}
                    for earlier, later in zip(expected, expected[1:]):
                        require(
                            positions[earlier] < positions[later],
                            f'Expected phase {earlier!r} (pos {positions[earlier]}) '
                            f'before {later!r} (pos {positions[later]})',
                        )
                # Ready means fixture content is actually readable in the note pane.
                shot = output / 'ready.png'
                deadline = time.monotonic() + 20
                while True:
                    rig.shot(shot)
                    visible = text(shot, scenario['region'])
                    if scenario['ready_text'] in visible:
                        result['launch_to_ready_seconds'] = round(time.monotonic() - start, 3)
                        break
                    if time.monotonic() > deadline:
                        raise AssertionError(f'Fixture content not visible: {visible!r}')
                if 'wait_for_vault' in scenario:
                    deadline = time.monotonic() + scenario['wait_for_vault']
                    while not any(e.get('phase') == 'vault_ready' for e in trace_events(root)):
                        require(proc.poll() is None, f'App exited while indexing: {proc.returncode}')
                        require(time.monotonic() < deadline, 'Vault indexing did not finish')
                        time.sleep(.25)
                if 'slow_recent_validation' in scenario:
                    marker = Path(slow_io_env['OKILUM_VERIFY_SLOW_HISTORY_MARKER'])
                    deadline = time.monotonic() + 12
                    while not marker.is_file() and time.monotonic() < deadline:
                        time.sleep(.05)
                    result['slow_recent_validation_observed'] = marker.is_file()
                    require(marker.is_file(), 'The injected recent validation did not run')
                if scenario.get('slow_saved_target_validation'):
                    marker = Path(slow_io_env['OKILUM_VERIFY_SLOW_SAVED_TARGET_MARKER'])
                    deadline = time.monotonic() + 12
                    while not marker.is_file() and time.monotonic() < deadline:
                        time.sleep(.05)
                    result['slow_saved_target_validation_observed'] = marker.is_file()
                    require(marker.is_file(), 'The injected saved-target validation did not run')
                    phases = [e for e in trace_events(root) if e.get('launch') == event['launch']]
                    front = next(
                        (e for e in phases if e['phase'] == 'startup_saved_front_validation'),
                        None,
                    )
                    if front is not None:
                        result['startup_saved_front_validation_ms'] = front['details']['duration_ms']
                        require(
                            front['details']['duration_ms'] >= 3500,
                            'Saved-target validation was not slowed',
                        )
                layout_words = {}
                step_ctx = type('StepCtx', (), {})()
                step_ctx.key_sequence = None
                step_ctx.rig = rig
                step_ctx.scenario = scenario
                step_ctx.result = result
                step_ctx.vault = vault
                step_ctx.state = state
                step_ctx.root = root
                step_ctx.companion = companion
                step_ctx.outside_file = outside_file
                step_ctx.outside_dir = outside_dir
                step_ctx.t3 = t3
                step_ctx.kibana_link = kibana_link
                step_ctx.kibana_vault_id = kibana_vault_id if 'kibana' in scenario else None
                step_ctx.binary = binary
                step_ctx.log = log
                step_ctx.output = output
                step_ctx.frames_dir = frames_dir
                step_ctx.side_procs = side_procs
                pixel_sample_times = {}
                for step in scenario['steps']:
                    name = step['id']
                    shot = output / f'{name}.png'
                    check = {'id': name, 'screenshot': str(shot)}
                    result['checks'].append(check)
                    with check_gate(step, check, result):
                        from_first_frame = step.get('from') == 'first_frame'
                        if from_first_frame:
                            require('max_ms' in step and (step.get('restart') or 'reopen' in step),
                                    'First-frame timing needs a restart or reopen and max_ms')
                        step_ctx.check = check
                        if 'max_ms' in step and not from_first_frame:
                            apply_step_before_input(step, step_ctx)
                            timed_step(rig, step, scenario, output, frames_dir, check, proc=proc, root=root)
                            if step.get('app_exits'):
                                proc = None
                        else:
                            apply_step_before_input(step, step_ctx)
                            if 'keys' in step:
                                rig.keys(*step['keys'], mods=step.get('mods', ()))
                            if 'click' in step:
                                rig.click(*step['click'])
                            if 'external_text_drop' in step:
                                rig.external_text_drop(*step['external_text_drop'])
                            if 'drag' in step:
                                rig.drag(*step['drag'])
                            if 'window_click' in step:
                                spec = step['window_click']
                                rig.click(*rig.window_point(spec['anchor'], spec['offset']))
                            if 'window_drag' in step:
                                spec = step['window_drag']
                                dx, dy = spec['delta']
                                x, y = rig.window_point(spec['anchor'], spec['offset'])
                                if 'cursor_shape' in spec:
                                    rig.move_pointer_direct(*rig.window_point((.5, .5), (0, 0)))
                                    time.sleep(.2)
                                    with (output / 'app.log').open('rb') as trace:
                                        trace.seek(0, os.SEEK_END)
                                        rig.move_pointer_direct(x, y)
                                        time.sleep(.4)
                                        # Wayland cursor-shape-v1 values from the app's
                                        # request to the compositor after the pointer moved.
                                        shapes = re.findall(
                                            rb'wp_cursor_shape_device_v1[@#]\d+\.set_shape\(\d+,\s*(\d+)\)',
                                            trace.read(),
                                        )
                                    check['cursor_shape'] = int(shapes[-1]) if shapes else None
                                    cursor_shot = output / f'{name}-cursor.png'
                                    command('grim', '-c', str(cursor_shot), env=rig.env)
                                    check['cursor_screenshot'] = str(cursor_shot)
                                # Give the client time to request the compositor grab before motion.
                                rig.drag(x, y, x + dx, y + dy, press_delay=.12)
                            if isinstance(step.get('click_word'), dict):
                                check['click_word'] = click_word(
                                    rig, step['click_word'], output / f'{name}-before-click.png',
                                    scenario.get('region'))
                            elif 'click_word' in step:
                                rig.shot(shot)
                                found = words(shot, step.get('click_region', step.get('region', scenario['region'])))
                                matches = [word for word in found if word['text'] == step['click_word']]
                                require(len(matches) == 1, {'click_word': step['click_word'], 'words': found})
                                word = matches[0]
                                rig.click((word['left'] + word['right']) // 2,
                                          (word['top'] + word['bottom']) // 2)
                            if 'scroll' in step:
                                # [x, y, dy]: wheel over a fixed pixel, dy > 0 scrolls down.
                                rig.scroll(*step['scroll'])
                            if 'mouse_history' in step:
                                rig.mouse_history(step['mouse_history'])
                            if 'right_click' in step:
                                rig.right_click(*step['right_click'])
                            if 'right_click_word' in step:
                                # Same mapping as `click_word`, right button (#3930).
                                check['right_click_word'] = click_word(
                                    rig, step['right_click_word'], output / f'{name}-before-right-click.png',
                                    scenario.get('region'), right=True)
                            if 'hover_word' in step:
                                probe = output / f'{name}-hover.png'
                                rig.shot(probe)
                                found = words(
                                    probe,
                                    step.get('hover_region', step.get('region', scenario['region'])),
                                )
                                matches = [
                                    word for word in found if word['text'] == step['hover_word']
                                ]
                                require(
                                    len(matches) == 1,
                                    {'hover_word': step['hover_word'], 'words': found},
                                )
                                word = matches[0]
                                rig.move_pointer(
                                    (word['left'] + word['right']) // 2,
                                    (word['top'] + word['bottom']) // 2,
                                )
                            if 'hover' in step:
                                rig.move_pointer(*step['hover'])
                            if 'hover_direct' in step:
                                rig.move_pointer_direct(*step['hover_direct'])
                            if step.get('click_at_pointer'):
                                command('wlrctl', 'pointer', 'click', 'left', env=rig.env)
                            if 'type' in step:
                                typed = (step['type'].replace('{vault}', str(vault))
                                         .replace('{companion}', str(companion or ''))
                                         .replace('{scratch}', str(root)))
                                if '{languagetool_endpoint}' in typed:
                                    require('languagetool_endpoint' in result,
                                            '{languagetool_endpoint} needs languagetool_mock')
                                    typed = typed.replace('{languagetool_endpoint}', result['languagetool_endpoint'])
                                if '{kibana_endpoint}' in typed:
                                    require('kibana_endpoint' in result, '{kibana_endpoint} needs a kibana fixture')
                                    typed = typed.replace('{kibana_endpoint}', result['kibana_endpoint'])
                                # wtype interprets a standalone hyphen as stdin.
                                # Feed the whole literal query through a closed pipe.
                                # A long paste-like string at full speed overflows
                                # the app's Wayland queue in debug builds; space keys.
                                delay = int(step.get('type_delay_ms', 0))
                                command('wtype', *(['-d', str(delay)] if delay else []), '-',
                                        input=typed, text=True, env=rig.env,
                                        timeout=10 + len(typed) * delay / 1000)
                            if 'keys_after_type' in step:
                                rig.keys(*step['keys_after_type'])
                            if 'network_online' in step:
                                require(scenario.get('network_vault'),
                                        'network_online needs a network_vault fixture')
                                offline = vault.with_name('offline-vault')
                                if step['network_online']:
                                    offline.rename(vault)
                                else:
                                    vault.rename(offline)
                            if 'vault_replace' in step and not from_first_frame:
                                replace_vault_text(vault, step['vault_replace'])
                            if 't3_answer_revision' in step:
                                require(t3 is not None, 't3_answer_revision needs a T3 fixture')
                                spec = step['t3_answer_revision']
                                target = (vault / spec['path']).resolve()
                                require(target.is_relative_to(vault) and target.is_file(),
                                        'Expected an existing item log inside the fixture vault')
                                with target.open('a', encoding='utf-8') as stream:
                                    stream.write(t3.with_operation_id(spec['line'], spec['command']))
                            if 'vault_create' in step:
                                create_vault_text(vault, step['vault_create'])
                            if 'vault_create_outside_symlink' in step:
                                rel = Path(step['vault_create_outside_symlink'])
                                require(not rel.is_absolute() and '..' not in rel.parts
                                        and (vault / rel).parent.resolve().is_relative_to(vault),
                                        'Symlink must be created inside the fixture vault')
                                require(outside_file is not None and outside_file.is_file(),
                                        'An outside symlink needs an outside fixture file')
                                (vault / rel).symlink_to(outside_file)
                            if 'outside_create' in step:
                                create_vault_text(outside_dir, step['outside_create'])
                            if step.get('restart'):
                                rig.keys('q', mods=['ctrl'])
                                code = proc.wait(timeout=15)
                                check_quit(code, trace_events(root), check)
                                proc = None
                            if 'reopen' in step:
                                proc.terminate()
                                proc.wait(timeout=15)
                                proc = None
                            if 'state_replace' in step:
                                require(proc is None, 'state_replace requires a stopped app')
                                replace_vault_text(state, step['state_replace'])
                            if 'state_write' in step:
                                require(proc is None, 'state_write requires a stopped app')
                                for relative, snapshot in step['state_write'].items():
                                    target = (state / relative).resolve()
                                    require(target.is_relative_to(state), 'Snapshot must stay inside state')
                                    snapshot = snapshot.replace('{state}', json.dumps(str(state))[1:-1])
                                    snapshot = snapshot.replace('{vault}', json.dumps(str(vault))[1:-1])
                                    target.write_text(snapshot, encoding='utf-8')
                            if 'state_remove' in step:
                                require(proc is None, 'state_remove requires a stopped app')
                                remove_vault_file(state, step['state_remove'])
                            if 'vault_remove' in step:
                                remove_vault_file(vault, step['vault_remove'])
                            if 'vault_move' in step:
                                move_vault_fixture(vault, step['vault_move'])
                            if 'vault_away' in step:
                                move_vault_folder(vault, step['vault_away'])
                            if 'vault_chmod' in step:
                                chmod_vault_paths(vault, step['vault_chmod'])
                            if 'cutover' in step:
                                vault = cutover_fixture(vault, step['cutover'])
                            if step.get('restart') or 'reopen' in step:
                                previous_launches = {event.get('launch') for event in trace_events(root)}
                                keep_rig = bool(step.get('keep_rig'))
                                if not keep_rig:
                                    rig.close()
                                # Edit the vault only once the previous app has exited, so its
                                # watcher cannot rebuild the cached tree before the relaunch.
                                if from_first_frame and 'vault_replace' in step:
                                    replace_vault_text(vault, step['vault_replace'])
                                if not keep_rig:
                                    rig = Rig(root, 1366, input_methods=None, runtime_parent=parent, **rig_options)
                                    rig.env['OKILUM_STATE_DIR'] = str(state)
                                    if t3 is not None:
                                        rig.env['OKILUM_VERIFY_T3_ORIGIN'] = t3.origin
                                    if feedback_intake_endpoint is not None:
                                        rig.env['OKILUM_VERIFY_FEEDBACK_ENDPOINT'] = feedback_intake_endpoint
                                        rig.env['OKILUM_VERIFY_OPEN_FEEDBACK'] = '1'
                                cutover = 'cutover' in step
                                proc = launch(step.get('reopen'),
                                              restore=cutover or step.get('restart') == 'session',
                                              cutover=cutover, url=step.get('restart_url'))
                            if from_first_frame:
                                first_frame, event = wait_first_frame(root, proc, previous_launches)
                                check['first_frame_event'] = event
                                timed_step(rig, step, scenario, output, frames_dir, check,
                                           first_frame=first_frame)
                            else:
                                time.sleep(step.get('wait', .4))
                                rig.shot(shot)
                                if 'pixels' in step:
                                    pixel_sample_times[name] = time.monotonic()
                                if set(step) & {'text', 'text_absent', 'text_order'}:
                                    deadline = time.monotonic() + step.get('wait_for_text', 10)
                                    while (time.monotonic() < deadline
                                           and not step_text_visible(shot, step, scenario['region'])):
                                        require(proc.poll() is None, f'App exited: {proc.returncode}')
                                        time.sleep(.2)
                                        rig.shot(shot)
                                    require(step_text_visible(shot, step, scenario['region']), check)
                                if set(step) & {'vault_replace', 'vault_create', 'vault_create_outside_symlink', 'vault_remove', 'vault_move', 't3_answer_revision', 'cutover', 'restart'}:
                                    deadline = time.monotonic() + 10
                                    while time.monotonic() < deadline and not condition(shot, step, scenario['region'])[0]:
                                        require(proc.poll() is None, f'App exited: {proc.returncode}')
                                        time.sleep(.2)
                                        rig.shot(shot)
                        if 'kibana_requests_while_off' in step:
                            require(kibana_link is not None, 'Request count needs a Kibana fixture')
                            features_path = state / 'features.json'
                            require(json.loads(features_path.read_text()).get('logs') is False,
                                    'The Logs switch is still on')
                            # The atomic rename updates ctime after the settings write completes.
                            cutoff = features_path.stat().st_ctime_ns
                            arrivals = [
                                int(line.split()[1])
                                for line in (output / 'fake-kibana.log').read_text().splitlines()
                                if line.startswith('request ')
                            ]
                            check['kibana_requests_before_off'] = sum(at < cutoff for at in arrivals)
                            check['kibana_requests_while_off'] = sum(at >= cutoff for at in arrivals)
                            require(check['kibana_requests_before_off'] > 0, check)
                            require(check['kibana_requests_while_off']
                                    == step['kibana_requests_while_off'], check)
                        if (('max_ms' not in step and 'text' in step)
                                or set(step) & {'text_absent', 'text_order', 'declared_tree_roots'}):
                            check['text'] = text(shot, step.get('region', scenario['region']))
                            if 'max_ms' not in step and 'text' in step:
                                needles = step['text']
                                if isinstance(needles, str):
                                    needles = [needles]
                                require(all(needle in check['text'] for needle in needles), check)
                            if 'text_absent' in step:
                                forbidden = step['text_absent']
                                if isinstance(forbidden, str):
                                    forbidden = [forbidden]
                                require(not any(needle in check['text'] for needle in forbidden), check)
                            if 'text_order' in step:
                                pos = 0
                                for needle in step['text_order']:
                                    found = check['text'].find(needle, pos)
                                    require(found != -1, {**check, 'missing_in_order': needle})
                                    pos = found + len(needle)
                            if step.get('declared_tree_roots'):
                                check_declared_tree_roots(vault, check['text'], check)
                        if 'canary_connections' in step:
                            require(canary is not None, 'canary_connections needs network_canary or favicon_canary')
                            check['canary_connections'] = canary.connections()
                            require(check['canary_connections'] == step['canary_connections'], check)
                        if 't3_opened_url' in step:
                            require(t3_opened_url is not None and t3_opened_url.is_file(),
                                    'No desktop URL was opened')
                            check['t3_opened_url'] = t3_opened_url.read_text().strip()
                            t3_opened_url.unlink()
                            require(check['t3_opened_url'] == step['t3_opened_url'], check)
                        if step.get('opened_url_absent'):
                            require(opened_url_file is not None,
                                    'opened_url_absent needs URL capture')
                            if opened_url_file.is_file():
                                unexpected = opened_url_file.read_text().strip()
                                require(False, f'Unexpected desktop URL opened: {unexpected}')
                        if 'opened_url' in step:
                            require(opened_url_file is not None, 'opened_url needs URL capture')
                            deadline = time.monotonic() + 2.0
                            while not (opened_url_file.is_file()
                                       and opened_url_file.read_text().strip()):
                                if time.monotonic() >= deadline:
                                    break
                                time.sleep(0.05)
                            require(opened_url_file.is_file(), 'No desktop URL was opened')
                            check['opened_url'] = opened_url_file.read_text().strip()
                            opened_url_file.unlink()
                            require(check['opened_url'] == step['opened_url'], check)
                        if 't3_commands' in step:
                            require(t3 is not None, 't3_commands needs a t3_projects fixture')
                            check['t3_commands'] = t3.observed_commands()
                            expected = step['t3_commands']
                            if isinstance(expected, int):
                                require(len(check['t3_commands']) == expected, check)
                            else:
                                require(len(check['t3_commands']) == len(expected), check)
                                for index, (observed, want) in enumerate(zip(check['t3_commands'], expected)):
                                    require(all(observed.get(key) == (
                                        t3.with_operation_id(value, index) if isinstance(value, str)
                                        else value) for key, value in want.items()), check)
                        if 't3_receipts' in step:
                            # Distinct command IDs T3 committed (a replayed ID adds none).
                            require(t3 is not None, 't3_receipts needs a t3_projects fixture')
                            with t3.lock:
                                check['t3_receipts'] = len(t3.receipts)
                            require(check['t3_receipts'] == step['t3_receipts'], check)
                        if 't3_command_ids' in step:
                            # Distinct command IDs Okilum dispatched, retries included.
                            require(t3 is not None, 't3_command_ids needs a t3_projects fixture')
                            check['t3_command_ids'] = len({
                                command.get('commandId') for command in t3.observed_commands()})
                            require(check['t3_command_ids'] == step['t3_command_ids'], check)
                        if 't3_sends' in step:
                            # Messages sent with t3_thread_send: thread and a text fragment each.
                            require(t3 is not None, 't3_sends needs a t3_projects fixture')
                            check['t3_sends'] = t3.observed_sends()
                            rule = t3.expand(step['t3_sends'])
                            require(len(check['t3_sends']) == len(rule) and all(
                                sent.get('threadId') == want['thread'] and want['contains'] in sent.get('message', '')
                                and ('environment' not in want or sent.get('environmentId') == want['environment'])
                                for sent, want in zip(check['t3_sends'], rule)), check)
                        if 't3_linked_message_attempts' in step:
                            require(t3 is not None, 'linked attempts needs a t3_projects fixture')
                            with t3.lock:
                                attempts = t3.linked_message_attempts.copy()
                            check['t3_linked_message_attempts'] = attempts
                            expected = step['t3_linked_message_attempts']
                            require(len(attempts) == expected['count'], check)
                            require(len({a['clientRequestId'] for a in attempts}) == expected['ids'], check)
                        if 't3_manager_creates' in step:
                            require(t3 is not None, 'manager creates needs a t3_projects fixture')
                            with t3.lock:
                                check['t3_manager_creates'] = t3.manager_creates.copy()
                            expected = step['t3_manager_creates']
                            require(len(check['t3_manager_creates']) == len(expected), check)
                            require(all(all(actual.get(k) == v for k, v in wanted.items())
                                        for actual, wanted in zip(check['t3_manager_creates'], expected)), check)
                        if 't3_tracked' in step:
                            # What T3 itself now tracks, and that Okilum changed nothing else.
                            require(t3 is not None, 't3_tracked needs a t3_projects fixture')
                            rule = t3.expand(step['t3_tracked'])
                            deadline = time.monotonic() + 10
                            while (t3.tracked(rule['project']) != rule['paths']
                                   and time.monotonic() < deadline):
                                time.sleep(.2)
                            check['t3_tracked'] = t3.tracked(rule['project'])
                            check['t3_mutations'] = list(t3.mutations)
                            require(not t3.violations and check['t3_tracked'] == rule['paths'], check)
                        for paths_key, directory in (('vault_paths', vault), ('scratch_paths', root)):
                            if paths_key not in step:
                                continue
                            rule = step[paths_key]
                            check[paths_key] = {
                                path: (directory / path).exists()
                                for path in rule.get('present', []) + rule.get('absent', [])}
                            require(all(check[paths_key][p] for p in rule.get('present', []))
                                    and not any(check[paths_key][p] for p in rule.get('absent', [])),
                                    check)
                            for path, needle in rule.get('contains', {}).items():
                                require(needle in (directory / path).read_text(encoding='utf-8'),
                                        {**check, 'missing_text': {path: needle}})
                        if 'outside_paths' in step:
                            require(outside_dir is not None, 'outside_paths needs outside_generate or outside_note')
                            rule = step['outside_paths']
                            for path, needle in rule.get('contains', {}).items():
                                target = outside_dir / path
                                require(needle in target.read_text(encoding='utf-8'),
                                        {**check, 'outside_missing_text': {path: needle}})
                            for path, needle in rule.get('not_contains', {}).items():
                                target = outside_dir / path
                                require(needle not in target.read_text(encoding='utf-8'),
                                        {**check, 'outside_unexpected_text': {path: needle}})
                        if step.get('t3_bulk_linked_threads'):
                            require(t3 is not None, 't3_bulk_linked_threads needs a t3_projects fixture')
                            requests = t3.observed_linked_thread_requests()
                            check['t3_linked_thread_requests'] = requests
                            require(requests and all(request.get('allProjects') is True and
                                                     'projectId' not in request for request in requests), check)
                        if step.get('reader_perf_open_layout'):
                            require(proc.wait(timeout=90) == 0, 'Reader performance probe failed')
                            require(reader_perf.is_file(), 'Reader performance probe wrote no report')
                            report = json.loads(reader_perf.read_text())
                            require(report['theme']['key'] == scenario['preferences']['theme']
                                    and report['theme']['dark'] == (scenario['appearance'] == 'dark'),
                                    'Reader performance probe drew a different theme or appearance')
                            require(report['open_ms'] > 0 and report['first_frame_ms'] > 0,
                                    'Reader performance probe did not time the first document paint')
                            layout = report['layout'].get('open')
                            check['reader_perf_open_layout'] = layout
                            require(layout is not None and all(
                                layout.get(counter, 0) > 0 for counter in (
                                    'text_view_layouts', 'inline_layouts', 'inline_prepaints')),
                                'Reader performance probe recorded no open layout work')
                        if 'layout' in step:
                            found = words(shot, step.get('region', scenario['region']))
                            # Kept first: later steps can compare with a gated step that fails.
                            layout_words[name] = found
                            check_layout(found, step['layout'], check, layout_words)
                        if 'word_pixels' in step:
                            found = words(shot, step.get('region', scenario['region']))
                            check_word_pixels(shot, found, step['word_pixels'], check)
                        for key, directory in [('vault_files', vault), ('state_files', state),
                                               ('outside_files', outside_dir),
                                               ('config_files', config_home)]:
                            if key in step:
                                check[key] = {}
                                for pattern, count in step[key].items():
                                    require(not Path(pattern).is_absolute() and '..' not in Path(pattern).parts,
                                            f'File pattern must stay inside the fixture: {pattern}')
                                    matches = sorted(str(p.relative_to(directory)) for p in directory.glob(pattern)
                                                     if p.is_file())
                                    check[key][pattern] = matches
                                    require(len(matches) == count, check)
                        if 'state_json' in step:
                            # {state-relative file: {dotted.key: expected}}, polled
                            # until every value matches (settings writes are debounced).
                            check['state_json'] = {}
                            deadline = time.monotonic() + float(step.get('state_json_timeout', 4))
                            while True:
                                matched = True
                                for rel, expected in step['state_json'].items():
                                    require(not Path(rel).is_absolute() and '..' not in Path(rel).parts,
                                            f'State path must stay inside state: {rel}')
                                    try:
                                        data = json.loads((state / rel).read_text())
                                    except (OSError, ValueError):
                                        data = None
                                    found = {}
                                    for dotted, value in expected.items():
                                        current = data
                                        for part in dotted.split('.'):
                                            current = current.get(part) if isinstance(current, dict) else None
                                        found[dotted] = current
                                        matched &= current == value
                                    check['state_json'][rel] = found
                                if matched or time.monotonic() > deadline:
                                    break
                                time.sleep(.1)
                            require(matched, {**check, 'expected_state_json': step['state_json']})
                        if 'proposal_edits' in step:
                            check['proposal_edits'] = check_proposal_edits(
                                vault, state, step['proposal_edits'])
                        if 'state_text_absent' in step:
                            # {state-relative file: [strings that must not be in it]}.
                            check['state_text_absent'] = {}
                            for rel, needles in step['state_text_absent'].items():
                                require(not Path(rel).is_absolute() and '..' not in Path(rel).parts,
                                        f'State path must stay inside state: {rel}')
                                path = state / rel
                                body = path.read_text(errors='replace') if path.is_file() else ''
                                check['state_text_absent'][rel] = {'bytes': len(body), 'exists': path.is_file()}
                                for needle in needles:
                                    require(needle not in body, {**check, 'found_in_state': needle})
                        if 'languagetool_requests' in step:
                            require(languagetool_log is not None, 'languagetool_requests needs languagetool_mock')
                            deadline = time.monotonic() + float(step.get('languagetool_timeout', 6))
                            while True:
                                try:
                                    check['languagetool_requests'] = check_languagetool_requests(
                                        languagetool_log, step['languagetool_requests'])
                                    break
                                except Exception:
                                    if time.monotonic() > deadline:
                                        raise
                                    time.sleep(.2)
                        if 'vault_file_bytes' in step:
                            check['vault_file_bytes'] = {}
                            for pattern, original in step['vault_file_bytes'].items():
                                require(not Path(pattern).is_absolute() and '..' not in Path(pattern).parts,
                                        f'File pattern must stay inside the vault: {pattern}')
                                matches = [path for path in vault.glob(pattern) if path.is_file()]
                                require(len(matches) == 1, {**check, 'expected_one_file': pattern})
                                with matches[0].open('rb') as stream:
                                    digest = hashlib.file_digest(stream, 'sha256').hexdigest()
                                check['vault_file_bytes'][str(matches[0].relative_to(vault))] = digest
                                require(digest == snapshot_digests[original],
                                        {**check, 'expected_sha256': snapshot_digests[original]})
                        if 'vault_file_smaller_than' in step:
                            check['vault_file_smaller_than'] = {}
                            for smaller_rel, larger_rel in step['vault_file_smaller_than'].items():
                                for rel in (smaller_rel, larger_rel):
                                    require(not Path(rel).is_absolute() and '..' not in Path(rel).parts,
                                            f'File path must stay inside the vault: {rel}')
                                smaller_path, larger_path = vault / smaller_rel, vault / larger_rel
                                require(smaller_path.is_file() and larger_path.is_file(),
                                        {**check, 'missing_size_compare': [smaller_rel, larger_rel]})
                                smaller_size = smaller_path.stat().st_size
                                larger_size = larger_path.stat().st_size
                                check['vault_file_smaller_than'][smaller_rel] = {
                                    'bytes': smaller_size,
                                    'than': larger_rel,
                                    'than_bytes': larger_size,
                                }
                                require(smaller_size < larger_size, check)
                        if step.get('kibana_sources_unchanged'):
                            require('kibana' in scenario, 'kibana_sources_unchanged needs a kibana fixture')
                            current = {p.name: p.read_bytes() for p in source_files.glob('*.json')}
                            require(current == kibana_sources, 'Saved Kibana sources changed')
                            check['kibana_sources_unchanged'] = True
                        if 'kibana_export' in step:
                            require('kibana' in scenario, 'kibana_export needs a kibana fixture')
                            check['kibana_export'] = check_kibana_export(kibana_export, step['kibana_export'])
                        if 'feedback_export' in step:
                            require('feedback_export' in scenario,
                                      'feedback_export step needs a feedback_export scenario')
                            manifest = output / 'feedback-export.json'
                            (
                                check['feedback_export'],
                                feedback_last_report_dir,
                                feedback_last_diagnostics_log,
                            ) = check_feedback_export(
                                manifest,
                                step['feedback_export'],
                                previous_report_dir=feedback_last_report_dir,
                                previous_diagnostics_log=feedback_last_diagnostics_log,
                            )
                        if 'feedback_intake_check' in step:
                            require(scenario.get('feedback_intake'),
                                    'feedback_intake_check requires feedback_intake: true')
                            check['feedback_intake_check'] = check_feedback_intake(
                                output, step['feedback_intake_check'])
                        if 'vault_text' in step:
                            expected = step['vault_text']
                            if any('{t3_created_manager}' in source for source in expected.values()):
                                require(t3 is not None, 'manager thread substitution needs a t3_projects fixture')
                                with t3.lock:
                                    request = t3.manager_creates[-1]['clientRequestId']
                                expected = {path: source.replace('{t3_created_manager}', f'created-{request}')
                                            for path, source in expected.items()}
                            seconds = step.get('vault_text_within', 0)
                            check['vault_text'], check['vault_text_ms'] = wait_file_text(
                                vault, expected, seconds)
                        if 'vault_text_contains' in step:
                            check['vault_text_contains'] = {}
                            for pattern, needle in step['vault_text_contains'].items():
                                path = Path(pattern)
                                require(not path.is_absolute() and '..' not in path.parts,
                                        f'File pattern must stay inside the vault: {pattern}')
                                matches = [target for target in vault.glob(pattern) if target.is_file()]
                                require(len(matches) == 1, f'Expected one vault file matching: {pattern}')
                                body = matches[0].read_text(encoding='utf-8')
                                check['vault_text_contains'][pattern] = needle in body
                                require(needle in body, {**check, 'missing': needle})
                        if 'vault_text_excludes' in step:
                            check['vault_text_excludes'] = {}
                            for pattern, needle in step['vault_text_excludes'].items():
                                path = Path(pattern)
                                require(not path.is_absolute() and '..' not in path.parts,
                                        f'File pattern must stay inside the vault: {pattern}')
                                matches = [target for target in vault.glob(pattern) if target.is_file()]
                                require(len(matches) == 1, f'Expected one vault file matching: {pattern}')
                                body = matches[0].read_text(encoding='utf-8')
                                check['vault_text_excludes'][pattern] = needle not in body
                                require(needle not in body, {**check, 'forbidden': needle})
                        if 'vault_symlink' in step:
                            check['vault_symlink'] = {}
                            for rel, expect in step['vault_symlink'].items():
                                require(not Path(rel).is_absolute() and '..' not in Path(rel).parts,
                                        f'Symlink check must stay inside the vault: {rel}')
                                path = vault / rel
                                still = path.is_symlink()
                                check['vault_symlink'][rel] = still
                                if expect == 'still':
                                    require(still, check)
                                else:
                                    require(not still, check)
                        if 'state_text' in step:
                            check['state_text'] = check_file_text(state, step['state_text'])
                        if 'data_text' in step:
                            expected = {path: source.replace('{binary}', str(binary))
                                        for path, source in step['data_text'].items()}
                            check['data_text'] = check_file_text(data, expected)
                        if 'config_text' in step:
                            expected = {path: expand_rest_sha256(
                                            source.replace('{binary}', str(binary))
                                            .replace('{config}', str(config_home)))
                                        for path, source in step['config_text'].items()}
                            check['config_text'] = check_file_text(config_home, expected)
                        if 'trash_text' in step:
                            trash = Path(rig.env['XDG_DATA_HOME']) / 'Trash/files'
                            check['trash_text'] = check_file_text(trash, step['trash_text'])
                        if 'video_fps' in step:
                            check['video_fps'] = measure_video_fps(rig, step['video_fps'])
                            require(check['video_fps']['fps'] >= step['video_fps']['min'], check)
                        if 'max_ms' not in step and 'pixels' in step:
                            rule = step['pixels']
                            check['pixels'] = pixels(shot, rule['region'], rule['expression'])
                            measured = check['pixels']
                            if 'per_second_from' in rule:
                                baseline_id = rule['per_second_from']
                                baseline = next(c for c in result['checks']
                                                if c['id'] == baseline_id)
                                elapsed = pixel_sample_times[name] - pixel_sample_times[baseline_id]
                                check['pixels_elapsed_seconds'] = elapsed
                                measured = (measured - baseline['pixels']) / elapsed
                                check['pixels_per_second'] = measured
                            require(rule['min'] <= measured <= rule['max'], check)
                        if 'audio' in step:
                            require(rig.audio_capture is not None,
                                    'audio assertion requires rig.audio_sink: true')
                            rule = step['audio']
                            start_offset = rig.audio_capture.stat().st_size if rig.audio_capture.is_file() else 0
                            time.sleep(float(rule.get('duration', 0.6)))
                            captured = b''
                            if rig.audio_capture.is_file():
                                raw = rig.audio_capture.read_bytes()
                                captured = raw[start_offset:]
                            metrics = analyze_audio_pcm(captured, target_hz=rule.get('tone_hz'))
                            check['audio'] = metrics
                            if 'min_rms' in rule:
                                require(metrics['rms'] >= float(rule['min_rms']), check)
                            if 'max_rms' in rule:
                                require(metrics['rms'] <= float(rule['max_rms']), check)
                            if 'tone_hz' in rule:
                                min_ratio = float(rule.get('min_tone_ratio', 0.5))
                                require(metrics['tone_ratio'] >= min_ratio, check)
                        if step.get('appimage_decoder'):
                            require(appimage, 'appimage_decoder requires an AppImage scenario')
                            check['appimage_decoder'] = appimage_decoder(proc.pid)
                            require(check['appimage_decoder'], check)
                        if 'changed_from' in step:
                            before = output / f"{step['changed_from']}.png"
                            delta = command('convert', before, shot, '-compose', 'difference', '-composite',
                                            'png:-', capture_output=True).stdout
                            diff = output / f'{name}-diff.png'
                            diff.write_bytes(delta)
                            regions = step.get('diff_regions', [scenario['region']])
                            check['changed_pixels'] = sum(
                                pixels(diff, region, 'max(r,max(g,b))>0.08?1:0') for region in regions)
                            require(check['changed_pixels'] >= step.get('min_changed_pixels', 100), check)
                            require(check['changed_pixels'] <= step.get('max_changed_pixels', float('inf')), check)
                        if 'distinct_pixels' in step:
                            rule = step['distinct_pixels']
                            check['pixel_differences'] = distinct_pixel_regions(shot, rule)
                            require(check['pixel_differences']
                                    and min(check['pixel_differences']) >= rule['min_difference'], check)
                        if 'window_title' in step:
                            # A new window gets the focus a moment after it is drawn.
                            deadline = time.monotonic() + 10
                            while True:
                                check['window_title'] = (rig.window() or {}).get('name')
                                if (check['window_title'] == step['window_title']
                                        or time.monotonic() > deadline):
                                    break
                                time.sleep(.2)
                            require(check['window_title'] == step['window_title'], check)
                        if 'window' in step:
                            # Compositor-side window box (logical px): `rect` is
                            # where sway places the window, `geometry` its natural
                            # size. Allow 1 px by default (fractional scale); with
                            # `from: <step id>` values are differences to that step.
                            rule = dict(step['window'])
                            field = rule.pop('field', 'rect')
                            base = rule.pop('from', None)
                            tolerance = rule.pop('tolerance', 1)
                            check['window'] = rig.window()
                            box = dict((check['window'] or {}).get(field) or {})
                            if base is not None:
                                earlier = next(c for c in result['checks'] if c['id'] == base)['window'][field]
                                box = {k: v - earlier[k] for k, v in box.items()}
                                check['window_delta'] = box
                            require(all(abs(box.get(k, float('nan')) - v) <= tolerance
                                        for k, v in rule.items()), check)
                        if 'cursor_shape' in step.get('window_drag', {}):
                            require(check['cursor_shape'] == step['window_drag']['cursor_shape'], check)
                        scale_fields = {'ui_scale': 'ui_zoom', 'render_scale': 'render_scale'}
                        if step.keys() & scale_fields.keys():
                            scale = next((e['details']['scale'] for e in reversed(trace_events(root))
                                          if e.get('phase') == 'ui_scale'), {})
                            for field, diagnostic in scale_fields.items():
                                if field in step:
                                    check[field] = scale.get(diagnostic)
                                    require(check[field] is not None
                                            and abs(check[field] - step[field]) < 1e-6, check)
                result['passed'] = all(result.get('gates', {}).values())
        finally:
            if 'OKILUM_VERIFY_SLOW_METADATA_MARKER' in slow_io_env:
                marker = Path(slow_io_env['OKILUM_VERIFY_SLOW_METADATA_MARKER'])
                result['slow_metadata_observed'] = marker.is_file()
            if proc is not None:
                if not result.get('passed'):
                    try:
                        rig.shot(output / 'failure.png')
                    except (OSError, subprocess.SubprocessError):
                        pass
                if proc.poll() is None:
                    if wrapped:
                        # The extract-and-run parent must stay alive to clean up
                        # AppDir after the window exits.
                        try:
                            rig.keys('q', mods=['ctrl'])
                        except (OSError, subprocess.SubprocessError):
                            pass
                    else:
                        proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    if wrapped:
                        try:
                            os.killpg(proc.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    else:
                        proc.kill()
                    proc.wait()
            if dns_marker is not None:
                lookups = dns_marker.read_text().splitlines() if dns_marker.is_file() else []
                result['update_dns_attempts'] = lookups.count('lookup')
                result['passed'] = result.get('passed', False) and result['update_dns_attempts'] >= dns_min_attempts
                result['doh_attempts'] = lookups.count('doh')
                if fault == 'dns_fallback_blocked':
                    result['blocked_doh_attempts'] = result['doh_attempts']
                    result['passed'] &= result['blocked_doh_attempts'] >= 2
                elif fault == 'dns_fallback':
                    result['passed'] &= result['doh_attempts'] >= 1
                elif fault == 'dns':
                    result['passed'] &= result['doh_attempts'] == 0
            if update_proxy is not None:
                update_proxy.setblocking(False)
                # An unanswered connection must have reached the fixture.
                try:
                    connection, _ = update_proxy.accept()
                except BlockingIOError:
                    result['update_proxy_observed'] = False
                    result['passed'] = False
                else:
                    with connection:
                        connection.settimeout(1)
                        result['update_proxy_observed'] = connection.recv(4096).startswith(b'CONNECT ')
                    result['passed'] &= result['update_proxy_observed']
                finally:
                    update_proxy.close()
            if t3 is not None:
                t3.close()
            if languagetool_server is not None:
                languagetool_server.shutdown()
                languagetool_server.server_close()
            if feedback_intake_server is not None:
                feedback_intake_server.shutdown()
                feedback_intake_server.server_close()
            if canary is not None:
                result['canary_connections'] = canary.connections()
                canary.close()
            for side in side_procs:
                side.kill()
                side.wait()
            for path in (root / 'home').rglob('reader-diagnostic.log'):
                shutil.copy2(path, output / 'reader-diagnostic.log')
            rig.close()


def incremental_env():
    """Dev-loop builds are incremental (warm one-line rebuild ~17 s vs ~72 s).

    sccache refuses incremental, so it is turned off for these runs only.
    OKILUM_VERIFY_INCREMENTAL=0 restores the pool's non-incremental default.
    """
    if os.environ.get('OKILUM_VERIFY_INCREMENTAL', '1') == '0':
        return []
    return ['--env', 'CARGO_INCREMENTAL=1', '--env', 'BUILD_SLOT_SCCACHE=off']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('scenario', help='acceptance/<scenario>.yaml')
    parser.add_argument('--output', type=Path, help='Evidence directory (pool: under ~/work/qa-evidence)')
    parser.add_argument('--in-slot', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--binary', help='Use an already-built app for regression/bisect; skips build')
    parser.add_argument('--scratch-vault', type=Path,
                        help='Copy a rig-host scratch vault into the isolated run (requires --binary)')
    parser.add_argument('--measure-incremental', action='store_true', help='Time a one-line shell change in the slot')
    parser.add_argument('--live-cutover', action='store_true',
                        help='Check the root switch with the archive window still open')
    args = parser.parse_args()
    if args.scratch_vault is not None:
        args.scratch_vault = args.scratch_vault.resolve()
        if not args.binary or not args.scratch_vault.is_dir():
            parser.error('--scratch-vault requires --binary and an existing directory')
    if Path(args.scenario).name != args.scenario:
        parser.error('scenario must be an id, not a path')
    if not (ROOT / 'acceptance' / f'{args.scenario}.yaml').is_file():
        parser.error(f'Unknown scenario: {args.scenario}')
    if args.output is None:
        base = Path.home() / 'work/qa-evidence'
        base.mkdir(parents=True, exist_ok=True)
        args.output = Path(tempfile.mkdtemp(prefix=f"verify-{args.scenario}{'-live-cutover' if args.live_cutover else ''}-", dir=base))
    args.output = args.output.resolve()
    if not args.in_slot and not args.binary and not args.output.is_relative_to(Path.home() / 'work/qa-evidence'):
        parser.error('Pool evidence must be under ~/work/qa-evidence so the pool returns it')
    args.output.mkdir(parents=True, exist_ok=True)
    global LOCAL_MEDIA_ROOT
    staged_media = None
    if not args.in_slot:
        import yaml
        staged_media = stage_local_media(
            yaml.safe_load((ROOT / 'acceptance' / f'{args.scenario}.yaml').read_text()), args.output)
    else:
        staged_media = args.output / LOCAL_MEDIA_DIRNAME
    LOCAL_MEDIA_ROOT = staged_media
    if not args.in_slot and not args.binary:
        try:
            return run_in_pool(args)
        finally:
            if staged_media is not None:
                shutil.rmtree(staged_media, ignore_errors=True)
    try:
        return run_here(args)
    finally:
        if staged_media is not None:
            shutil.rmtree(staged_media, ignore_errors=True)


def run_in_pool(args):
    # Stream the working tree too: acceptance can be written before its fix.
    revision = capture('git', '-C', ROOT, 'rev-parse', 'HEAD').strip()
    (args.output / 'source.json').write_text(json.dumps({
        'commit': revision,
        'status': capture('git', '-C', ROOT, 'status', '--short'),
    }, indent=2) + '\n')
    start = time.monotonic()
    cmd = ['okilum-slot', 'run', '--owner', 'acceptance-verify',
           '--label', f'verify-{args.scenario}', '--require-host',
           os.environ.get('OKILUM_VERIFY_HOST', 'okilum-dev'),
           '--env', f'OKILUM_SOURCE_COMMIT={revision}',
           '--mem', os.environ.get('OKILUM_VERIFY_MEM_GB', '4'),
           # A cold build alone can take most of the pool's default 40 minutes.
           '--timeout-minutes', os.environ.get('OKILUM_VERIFY_TIMEOUT_MINUTES', '75'),
           *incremental_env(),
           '--source-dir', str(ROOT), '--receipt', str(args.output / 'slot.json'),
           '--', 'python3', 'scripts/verify.py', args.scenario,
           '--in-slot', '--output', str(args.output),
           *(['--measure-incremental'] if args.measure_incremental else []),
           *(['--live-cutover'] if args.live_cutover else [])]
    env = dict(os.environ, OKILUM_SOURCE_COMMIT=revision)
    log_path = args.output / 'verify.log'
    if os.environ.get('OKILUM_VERIFY_RAW_OUTPUT') == '1':
        completed = subprocess.run(cmd, cwd=ROOT, env=env)
        wall_seconds = round(time.monotonic() - start, 3)
        (args.output / 'command.json').write_text(json.dumps({
            'wall_seconds': wall_seconds, 'exit_code': completed.returncode,
        }, indent=2) + '\n')
        print(f'Evidence: {args.output}', flush=True)
    else:
        with log_path.open('w', encoding='utf-8', errors='replace') as log_fh:
            completed = subprocess.run(cmd, cwd=ROOT, env=env, stdout=log_fh, stderr=subprocess.STDOUT)
        wall_seconds = round(time.monotonic() - start, 3)
        (args.output / 'command.json').write_text(json.dumps({
            'wall_seconds': wall_seconds, 'exit_code': completed.returncode,
        }, indent=2) + '\n')
        sys.stdout.write(format_verify_summary(
            args.scenario, completed.returncode, wall_seconds, args.output, log_path
        ))
        sys.stdout.flush()
    return 0 if completed.returncode == 0 else 1


def run_here(args):
    start = time.monotonic()
    result = {'scenario': args.scenario, 'host': socket.gethostname(), 'passed': False}
    try:
        import yaml
        scenario = yaml.safe_load((ROOT / 'acceptance' / f'{args.scenario}.yaml').read_text())
        result['source_commit'] = os.environ.get('OKILUM_SOURCE_COMMIT')
        if args.live_cutover:
            cutover = next((step for step in scenario['steps'] if 'cutover' in step), None)
            require(cutover is not None, 'The scenario must define a cutover step')
            cutover.pop('restart', None)
            cutover.pop('pixels', None)
            cutover.update(text='cutover', region=[0, 70, 1366, 560])
            scenario['steps'] = scenario['steps'][:scenario['steps'].index(cutover) + 1]
            result['live_cutover'] = True
        run(args, scenario, args.output, result)
    except Exception as error:
        # The last assertion can pass before rig or scratch teardown fails.
        result['passed'] = False
        result['error'] = f'{type(error).__name__}: {error}'
    result['verify_seconds'] = round(time.monotonic() - start, 3)
    (args.output / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result, indent=2), flush=True)
    print(f'Evidence: {args.output}', flush=True)
    return 0 if result['passed'] else 1


if __name__ == '__main__':
    sys.exit(main())
