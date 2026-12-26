"""Every test filter in a CI workflow, or in a script it calls, selects a test that exists.

`cargo test` succeeds when a filter matches nothing, so a lane whose tests moved to
another crate stays green and tests nothing (#4178, #4368, #4374). Every workflow is
read here, on each platform it runs on, without compiling Rust:

- Bash steps and scripts run in Bash with a recording `cargo` and no other program;
- PowerShell is expanded by a small reader;
- Python scripts run on a copy of the sources, against a fake Cargo that selects tests
  as Cargo and libtest do, from the names found in the sources.

A `cargo test` in the text that was not reached this way is an error, and so is a
script nothing reads. The lists below name what is left out or read in part, and an
entry that is no longer needed fails too.
"""
import ast
from concurrent.futures import ThreadPoolExecutor
import functools
import itertools
import json
import os
from pathlib import Path
import queue
import re
import shlex
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest

import yaml

# Also importable as `python3 -m unittest scripts/ci/test_windows_test_filters.py`.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_macos_test_filters import ROOT, collect, holds


PLATFORMS = ('linux', 'macos', 'windows')
CARGO_TEST = re.compile(r'''\bcargo(?:['"], *['"]| )(?:\+\S+ )?(?:test|nextest)\b''')
# Left out, with the reason.
EXCEPTIONS = {
    '.github/workflows/windows-native.yml: native: Test the requested package':
        'whoever starts the workflow names the package and the filter',
    'scripts/ci/windows-atlas-upload.py': 'tests a crate generated under vendor/',
    'scripts/test-maintenance-matrix.py': 'checks lists of arguments and starts no Cargo',
}
# No workflow starts these.
BY_HAND = {'scripts/benchmarks/reader-open.py', 'scripts/ci/shell-test-inventory.py',
           'scripts/maintenance-test-matrix.py', 'scripts/sync-compatibility.sh'}
# Scripts started in a way that is not followed here: how, platform, arguments, environment.
STARTED = [
    ('scripts/arch/PKGBUILD', 'by makepkg', 'linux', [], {'OKILUM_SETTINGS_UI_HARNESS': '1'}),
    ('scripts/ci/pool-linux-gate.sh', 'by pool-dispatch.sh on a build host', 'linux', ['all'],
     {'OKILUM_PUBLICATION_BASELINE': '1'}),
    ('scripts/ci/pool-linux-gate.sh', 'the same, as a benchmark', 'linux', ['all'], {'OKILUM_POOL_BENCHMARK': '1'}),
    ('scripts/ci/live-preview-tests.sh', 'by fast.sh on request', 'linux', [], {}),
    ('scripts/ci/runtime-fixture-diagnostic.sh', 'by hand', 'linux', [], {}),
    ('scripts/ci/windows-sync-cwd-check.py', 'by windows-sync-identity-check.py', 'windows', [], {}),
    ('scripts/ci/windows-sync-readiness-check.py', 'by windows-sync-identity-check.py', 'windows', [], {}),
    ('scripts/ci/windows-sync-task-check.py', 'by windows-sync-identity-check.py', 'windows', ['a', 'b'], {}),
]
# Python scripts that need more than the sources, and stop before their last call.
# The rest is checked by the names in their text, against the packages they name.
UNFINISHED = {
    'inbox/deploy/integration_restart.py': 'starts containers',
    'scripts/ci/heif-sips-reference.py': 'needs imaging packages and downloads pictures',
    'scripts/ci/paragraph-direction-controls.py': 'edits a crate generated under vendor/',
    'scripts/ci/updater-helper-controls.py': 'edits a crate generated under vendor/',
    'scripts/ci/windows-delta-console-check.py': 'edits a crate generated under vendor/',
    'scripts/ci/windows-historical-update.py': 'downloads published packages',
    'scripts/ci/windows-sync-identity-check.py': 'downloads the Sync client',
    'scripts/ci/windows-sync-task-check.py': 'signs programs and registers a task',
    'scripts/perf/editor/publication-controls.py': 'unpacks another commit',
}
# Crates generated under `vendor/`; their tests are not in this repository.
VENDORED = {'gpui_platform_windows', 'gpui-component/Cargo.toml', '/crate/Cargo.toml'}


# --- What `cargo test` selects ---------------------------------------------------

class Workspace(dict):
    """The result of `workspace`; hashable, for the caches below."""
    __hash__ = object.__hash__


def workspace(root):
    """{package: its test targets with their gated tests, and its features}."""
    packages = Workspace()
    for manifest in sorted([*root.glob('crates/*/Cargo.toml'), *root.glob('inbox/crates/*/Cargo.toml')]):
        data, crate = tomllib.loads(manifest.read_text(encoding='utf-8')), manifest.parent
        files = {'--lib': crate / data.get('lib', {}).get('path', 'src/lib.rs')}
        if data['package'].get('autotests', True):
            files |= {'--test=' + file.stem: file for file in sorted((crate / 'tests').glob('*.rs'))}
        declared = {'--test=' + item['name']: item for item in data.get('test', [])}
        files |= {target: crate / item.get('path', f'tests/{item["name"]}.rs')
                  for target, item in declared.items()}
        targets = {}
        for target, file in files.items():
            if file.is_file():
                collect(file, [], file.parent, targets.setdefault(target, {}))
        tables = [(data, False), *((table, False) for table in data.get('target', {}).values())]
        dependencies = [
            [name, dev, [*(['default'] if item.get('default-features', True) else []), *item.get('features', [])]]
            for table, _ in tables for key, dev in (('dependencies', False), ('dev-dependencies', True))
            for name, item in table.get(key, {}).items()
            if isinstance(item, dict) and not item.get('optional')]
        packages[data['package']['name']] = {
            'targets': targets, 'features': data.get('features', {}), 'dependencies': dependencies,
            'required': {target: item.get('required-features', []) for target, item in declared.items()}}
    return packages


@functools.lru_cache(maxsize=None)
def enabled(packages, selected, flags, default):
    """{(package, feature)} that Cargo turns on for these packages and `--features` values."""
    todo = [(name, feature) for name in selected for feature in ['', *(['default'] if default else [])]]
    for flag in flags:
        package, slash, feature = flag.rpartition('/')
        owners = [package] if slash else [name for name in selected if flag in packages[name]['features']]
        if not owners or slash and feature not in packages.get(package, {'features': ()})['features']:
            raise ValueError(f'no feature {flag}')
        todo += [(owner, feature) for owner in owners]
    todo += [(name, feature) for package in selected
             for name, _, features in packages[package]['dependencies'] for feature in ['', *features]]
    done = set()
    while todo:
        package, feature = item = todo.pop()
        if item in done or package not in packages:
            continue
        done.add(item)
        if not feature:
            todo += [(name, on) for name, dev, features in packages[package]['dependencies']
                     if not dev for on in ['', *features]]
        for value in packages[package]['features'].get(feature, []):
            other, slash, name = value.replace('?/', '/').partition('/')
            todo.append((other, name) if slash else
                        (value[4:], '') if value.startswith('dep:') else (package, value))
    return done


CARGO_VALUES = {'-p', '--package', '--test', '--features', '--exclude', '--config', '--target',
                '--manifest-path', '--message-format', '--target-dir', '--profile', '-j', '--jobs'}
CARGO_FLAGS = {'--lib', '--tests', '--locked', '--offline', '--release', '--no-run', '--workspace',
               '--no-fail-fast', '--no-default-features', '--all-features'}
TEST_VALUES = {'--skip', '--test-threads', '--format'}
TEST_FLAGS = {'--exact', '--ignored', '--include-ignored', '--nocapture', '--list'}


def parse(args):
    """{option: [values]} of a `cargo test` argument list; '' holds the filters."""
    split = args.index('--') if '--' in args else len(args)
    options = {'': []}
    for words, values, flags in ((args[1:split], CARGO_VALUES, CARGO_FLAGS),
                                 (args[split + 1:], TEST_VALUES, TEST_FLAGS)):
        names, words = [], iter(words)
        for word in words:
            flag, equals, value = word.partition('=')
            if flag in values:
                options.setdefault({'--package': '-p'}.get(flag, flag), []).append(
                    value if equals else next(words))
            elif word in flags:
                options[word] = []
            elif word.startswith('-'):
                raise ValueError(f'unknown option {word!r}')
            else:
                names.append(word)
        if values is CARGO_VALUES and len(names) > 1:
            raise ValueError('Cargo takes one filter before `--`')
        options[''] += names
    return options


def matcher(filters, exact):
    if exact:
        return frozenset(filters).__contains__
    return lambda name: any(item in name for item in filters)


@functools.lru_cache(maxsize=None)
def select(args, packages, platform):
    """The options and [(package, target, names)] of a call.

    A target that Cargo leaves out because its `required-features` are off has None
    for its names.
    """
    options = parse(args)
    selected = list(dict.fromkeys(options.get('-p', ()))) or [
        name for name in packages if name not in options.get('--exclude', ())]
    if unknown := set(selected) - set(packages):
        raise ValueError(f'no package {", ".join(sorted(unknown))}')
    named = [*(['--lib'] if '--lib' in options else []), *('--test=' + name for name in options.get('--test', ()))]
    for target in named:
        if target != '--lib' and not any(target in packages[name]['targets'] for name in selected):
            raise ValueError(f'no test target {target}')
    flags = [flag for value in options.get('--features', ()) for flag in re.split('[ ,]+', value) if flag]
    if '--all-features' in options:
        flags += [f'{name}/{feature}' for name in selected for feature in packages[name]['features']]
    on = enabled(packages, tuple(selected), tuple(flags), '--no-default-features' not in options)
    wanted = matcher(options[''] or [''], '--exact' in options and options[''])
    skipped = matcher(options.get('--skip', ()), '--exact' in options)
    result = []
    for package in selected:
        features = frozenset(feature for name, feature in on if name == package)
        for target in dict.fromkeys(named or packages[package]['targets']):
            if target not in packages[package]['targets']:
                continue
            names = [name for name, ways in packages[package]['targets'][target].items()
                     if wanted(name) and not skipped(name)
                     and any(runs(gates, platform, features, options) for gates in ways)]
            if missing := set(packages[package]['required'].get(target, ())) - features:
                if target in named:
                    raise ValueError(f'{target} needs {", ".join(sorted(missing))}')
                names = None if names else []
            result.append((package, target, names))
    return options, result


def runs(gates, platform, features, options):
    """Whether a test is compiled; `--ignored` also needs an ignored one."""
    return ('ignored' in gates or '--ignored' not in options) \
        and all(holds(gate, platform, features) for gate in gates if gate != 'ignored')


# linux-rust-tests.sh puts these before every call to keep the feature union.
UNION = ['okilum-write-authority', 'okilum-core', 'okilum-shell', 'okilum-t3']


def stale(args, packages, platform):
    """What is wrong with a call: each filter must match in every package and target it names."""
    try:
        options, selection = select(tuple(args), packages, platform)
    except (ValueError, StopIteration) as error:
        return [f'cannot resolve: cargo {shlex.join(args)}: {error}']
    if not options[''] and '--skip' not in options:
        return []
    named = options.get('-p', [])
    if named[:len(UNION)] == UNION:
        named = named[len(UNION):]  # The union alone: any of its packages may hold the test.
    elif len(named) > len(UNION):
        named = []  # A census of most of the workspace.
    missing = [f'{package} {target} needs its required features for {" ".join(options[""])}'
               for package, target, names in selection if names is None and package in named]
    everything = {name for *_, names in selection for name in names or ()}
    for name in options[''] or ['']:
        if '--exact' in options and name in everything and len(named) < 2 and '--test' not in options:
            continue
        matches = matcher([name], '--exact' in options and name)
        found = {(package, target) for package, target, names in selection if any(map(matches, names or ()))}
        missing += [f'{package} {name}' for package in named if package not in {package for package, _ in found}]
        missing += [f'--test={target} {name}' for target in options.get('--test', ())
                    if '--test=' + target not in {target for _, target in found}]
        if not found and not named:
            missing.append(name)
    return missing


# --- PowerShell ------------------------------------------------------------------

def closing(text, start):
    """The index after the bracket that closes the one at `start`, ignoring quoted text."""
    depth, quote = 0, None
    for index in range(start, len(text)):
        char = text[index]
        if quote:
            quote = None if char == quote else quote
        elif char in '\'"':
            quote = char
        elif char in '([{':
            depth += 1
        elif char in ')]}':
            depth -= 1
            if not depth:
                return index + 1
    raise ValueError(f'unbalanced: {text[start:start + 60]}')


def split_top(text, separator):
    parts, start, index = [], 0, 0
    while index < len(text):
        if text[index] in '([{':
            index = closing(text, index)
        elif text[index] in '\'"':
            index = text.index(text[index], index + 1) + 1
        elif text[index] == separator:
            parts.append(text[start:index])
            start = index = index + 1
        else:
            index += 1
    return [part.strip() for part in [*parts, text[start:]] if part.strip()]


def value(text, names):
    """A PowerShell literal, variable, index, slice, `+` or `-split ' '`."""
    text = text.strip()
    if len(split_top(text, '+')) > 1:
        return [item for part in split_top(text, '+') for item in value(part, names)]
    if text.endswith(" -split ' '"):
        return value(text[:-len(" -split ' '")], names).split(' ')
    if text.startswith('@('):
        return [value(part, names) for part in split_top(text[2:-1], ',')]
    if text[:1] in ('"', "'"):
        return text[1:-1]
    match = re.fullmatch(r'\$([\w:]+)(?:\[(.+)\])?', text)
    if not match or match[1] not in names:
        raise ValueError(f'cannot resolve: {text}')
    result = names[match[1]]
    if match[2]:
        index = match[2].replace(f'${match[1]}.Length', str(len(result)))
        # Only `N`, `N - M` and `N..(N - M)` occur; the upper bound is inclusive.
        ends = [eval_difference(part) for part in index.split('..')]
        return result[ends[0]] if len(ends) == 1 else result[ends[0]:ends[1] + 1]
    return result


def eval_difference(text):
    match = re.fullmatch(r'\(?(\d+)(?: - (\d+))?\)?', text)
    if not match:
        raise ValueError(f'cannot resolve index: {text}')
    return int(match[1]) - int(match[2] or 0)


STATEMENT = re.compile(
    r'foreach \(\$(?P<each>\w+) in (?=@\()'
    r'|\$(?P<name>\w+) (?P<add>\+?)= '
    r'|\bcargo (?P<args>(?:test\b|[@$])[^\n;]*)'
    r'|(?P<script>\bscripts/[\w./-]+\.(?:py|ps1|sh))\b(?P<rest>[^\n;|]*)')


def powershell_calls(text, names):
    """('cargo' or 'script', arguments) of every call in the text, whatever its conditions."""
    text = re.sub(r'^ *#.*\n', '', text, flags=re.M).replace('`\n', ' ')
    position = 0
    while match := STATEMENT.search(text, position):
        position = match.end()
        if match['each']:
            end = closing(text, position + 1)
            body = text.index('{', end)
            position = closing(text, body)
            for item in value(text[match.end():end], names):
                yield from powershell_calls(text[body + 1:position - 1],
                                            {**names, match['each']: item})
        elif match['script']:
            yield 'script', [match['script'], *match['rest'].split()]
        elif match['name']:
            name, end = match['name'], position
            try:
                while end < len(text) and text[end] not in ';}\n':
                    end = closing(text, end) if text[end] in '([{' else end + 1
                result = value(text[position:end], names)
                if match['add']:
                    result = names[name] + (result if isinstance(result, list) else [result])
                names[name], position = result, end
            except (KeyError, ValueError):
                # Command output, for example. Scan it for a cargo call; a filter
                # that uses this variable is reported as unresolved.
                names.pop(name, None)
        else:
            args = []
            for word in re.sub(r' 2>.*', '', match['args']).split():
                if word == '|':
                    break
                if word.startswith('@'):
                    if word[1:] not in names:
                        raise ValueError(f'cannot resolve: {word}')
                    args += names[word[1:]]
                elif word.startswith('$'):
                    args.append(value(word, names))
                else:
                    args.append(word.strip('"\''))
            yield 'cargo', args


# --- Bash ------------------------------------------------------------------------

# No program is found through PATH, so whatever a step starts comes to `start`, which
# follows the wrapped `cargo`, `bash -c` text or script and otherwise does nothing.
PRELUDE = r"""
record() { printf '%s\037' "$@" >> "$CALLS"; printf '\036' >> "$CALLS"; }
cargo() { record cargo "$@"; }
start() {
    local shell=
    while (($#)); do
        case $1 in
            cargo) "$@"; return ;;
            bash | sh | */bash) shell=1 ;;
            python | python3 | */python | */python3) shell= ;;
            -n) return ;;
            -c | -lc) [[ $shell ]] || return 0; shift; inline "$@"; return ;;
            */test-group.sh | */test-group.py) ;;
            *.sh | *.py | *.ps1) record script "$@" ;;
        esac
        shift
    done
}
inline() { local text=$1; shift; (($#)) && shift; eval "$text"; }
command_not_found_handle() { start "$@"; }
exec() { "$@"; }
exit() { :; }
cd() { :; }
kill() { :; }
trap '' PIPE  # A program that reads nothing must not end the one before it.
trap() { :; }
source() { :; }
mktemp() { printf '%s\n' "$TMPDIR/$RANDOM$RANDOM"; }
uname() { case $RUNNER_OS in macOS) echo Darwin ;; Windows) echo MINGW64_NT ;; *) echo Linux ;; esac; }
"""


def bash_calls(text, environment, platform, args=()):
    """('cargo' or 'script', arguments) of every call, and the `cargo` in the text that were not reached."""
    text = re.sub(r'^\s*#.*\n', '', text, flags=re.M)
    if re.search(r'>\s*"?/(?!dev/)', text):
        raise ValueError('writes to an absolute path')
    text = re.sub(r'^(\s*)set [-+]\w.*$', r'\1:', text, flags=re.M)
    text = re.sub(r'(^|[;&|(!]|\b(?:if|then|do|else|exec)\b)([ \t]*)(?:\./)?(?=scripts/\S+\.sh\b)',
                  r'\1\2bash ', text, flags=re.M)
    marks = itertools.count()
    text = re.sub(r'\bcargo (?=(?:\+\S+ )?(?:test|nextest)\b|"?\$)', lambda _: f'cargo @{next(marks)} ', text)
    with tempfile.TemporaryDirectory() as directory:
        log = Path(directory, 'calls')
        log.touch()
        Path(directory, 'step').write_text(PRELUDE + text, encoding='utf-8')
        subprocess.run(
            [shutil.which('bash'), 'step', *args], cwd=directory, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60,
            env={'GITHUB_SHA': '0' * 40, 'GITHUB_REF': 'refs/heads/main', **environment,
                 'PATH': '/nonexistent', 'CALLS': str(log), 'HOME': directory, 'TMPDIR': directory,
                 'RUNNER_TEMP': directory, 'GITHUB_ENV': f'{directory}/env', 'GITHUB_OUTPUT': f'{directory}/output',
                 'RUNNER_OS': {'linux': 'Linux', 'macos': 'macOS', 'windows': 'Windows'}[platform]})
        calls, reached = [], set()
        for entry in log.read_text(encoding='utf-8').split('\036')[:-1]:
            kind, *words = entry.split('\037')[:-1]
            if kind == 'cargo' and words and words[0].startswith('@'):
                reached.add(int(words.pop(0)[1:]))
            if kind == 'cargo' and words and words[0].startswith('+'):
                words.pop(0)
            if kind == 'script' or words and words[0] in ('test', 'nextest'):
                calls.append((kind, words))
    return calls, set(range(next(marks))) - reached


# --- Python ----------------------------------------------------------------------

# Imported by every Python that a script starts, before the script itself.
SITECUSTOMIZE = """
import ctypes, json, os, pathlib, runpy, shutil, subprocess, sys, tempfile, types, urllib.request
platform = os.environ['FILTER_PLATFORM']
sys.platform = {'linux': 'linux', 'macos': 'darwin', 'windows': 'win32'}[platform]
if platform == 'windows':
    sys.modules[pathlib.Path.__module__].WindowsPath = pathlib.PosixPath
    os.name, subprocess.CREATE_NEW_CONSOLE = 'nt', 0
shutil.disk_usage = lambda path: types.SimpleNamespace(total=1 << 40, used=0, free=1 << 40)
with open(os.environ['FILTER_STATE'] + '/scripts', 'a') as log:
    log.write(json.dumps(sys.orig_argv) + '\\n')
"""
# A program that hands its call to `Cargo` below and prints the answer. Bash starts ten
# times faster than Python, and the scripts make several hundred calls.
CLIENT = r"""#!/bin/bash
exec 3<>/dev/tcp/127.0.0.1/PORT
printf '%s\037' "${0##*/}" "$@" >&3
printf '\036' >&3
read -r code <&3
/bin/cat <&3
exit "$code"
"""


class Cargo(socketserver.ThreadingTCPServer):
    """Answers for `cargo`, and for the test binaries it built, during one script."""
    daemon_threads = True

    def __init__(self, state, packages, platform):
        self.state, self.packages, self.platform = state, packages, platform
        self.calls, self.marks, self.binaries = [], set(), {}
        super().__init__(('127.0.0.1', 0), Answer)

    def answer(self, name, args):
        if name != 'cargo':
            args = [*self.binaries[name], '--', *args]
        elif args[0].startswith('@'):
            self.marks.add(args.pop(0))
        if args[0] != 'test':
            return 0, '{"packages": [], "resolve": {"nodes": []}}'  # For `cargo metadata`.
        self.calls.append(('cargo', args))
        try:
            options, selection = select(tuple(args), self.packages, self.platform)
        except (ValueError, StopIteration) as error:
            return 101, f'error: {error}\n'
        lines = []
        for package, target, names in selection:
            stem = package.replace('-', '_') if target == '--lib' else target.split('=')[1]
            if '--no-run' in options:
                binary = self.state / f'{package}@{stem}'
                self.binaries[binary.name] = [
                    'test', '-p', package, *(['--lib'] if target == '--lib' else ['--test', stem]),
                    *(word for value in options.get('--features', ()) for word in ('--features', value))]
                if not binary.exists():
                    binary.symlink_to('cargo')
                lines.append(json.dumps({'reason': 'compiler-artifact', 'executable': str(binary),
                                         'profile': {'test': True}, 'target': {'name': stem}}))
            elif '--list' in options:
                lines += [f'{name}: test' for name in names or ()]
            else:
                lines.append(f'test result: ok. {len(names or ())} passed; 0 failed; 0 ignored;')
        return 0, '\n'.join(lines) + '\n'


class Answer(socketserver.StreamRequestHandler):
    def handle(self):
        request = b''
        while not request.endswith(b'\036'):
            request += self.request.recv(1 << 16)
        name, *args = request.decode().split('\037')[:-1]
        code, text = self.server.answer(name, args)
        self.wfile.write(f'{code}\n{text}'.encode())


def written_calls(tree):
    """(arguments, index of 'cargo') of every list or call in the syntax tree that starts Cargo's tests."""
    for node in ast.walk(tree):
        words = getattr(node, 'elts', None) or getattr(node, 'args', None)
        for index, word in enumerate(words if isinstance(words, list) else ()):
            if [getattr(item, 'value', None) for item in words[index:index + 2]] == ['cargo', 'test']:
                yield words, index


class Unchecked(ast.NodeTransformer):
    """Only the calls of a script matter here, so its verdicts about their output are dropped."""

    def visit_Assert(self, node):
        return ast.copy_location(ast.Expr(node.test), node)

    def visit_Raise(self, node):
        name = getattr(getattr(node.exc, 'func', None), 'id', None)
        return node if name in (None, 'SystemExit') else ast.copy_location(ast.Pass(), node)


def copy_sources(root, tree):
    """What the scripts read and edit. Returns the marks put on each `cargo test` that they write."""
    for name in ('crates', 'scripts', 'inbox/deploy'):
        if (root / name).is_dir():
            shutil.copytree(root / name, tree / name, ignore=shutil.ignore_patterns('fixtures', 'assets'))
    (tree / 'scripts/pdfium-setup.py').write_text('')  # Downloads a library.
    marks = {}
    for file in (*tree.glob('scripts/**/*.py'), *tree.glob('inbox/**/*.py')):
        text = file.read_text(encoding='utf-8')
        if CARGO_TEST.search(text):
            path, syntax = file.relative_to(tree).as_posix(), Unchecked().visit(ast.parse(text))
            marks[path] = set()
            for number, (words, index) in enumerate(list(written_calls(syntax))):
                marks[path].add(f'@{path}#{number}')
                words.insert(index + 1, ast.Constant(f'@{path}#{number}'))
            file.write_text(ast.unparse(ast.fix_missing_locations(syntax)), encoding='utf-8')
    return marks


def python_calls(tree, packages, platform, script, args, environment):
    """The calls of a run of `script` in `tree`, the marks it reached, and why it stopped, if it did."""
    with tempfile.TemporaryDirectory() as directory:
        state = Path(directory)
        (state / 'sitecustomize.py').write_text(SITECUSTOMIZE)
        with Cargo(state, packages, platform) as cargo:
            for name, text in {
                    'cargo': CLIENT.replace('PORT', str(cargo.server_address[1])), 'rustc': '#!/bin/sh\n',
                    # A file of another commit only has to exist.
                    'git': '#!/bin/sh\n[ "$1" != show ] || /bin/cat "${2#*:}"\n'}.items():
                (state / name).write_text(text)
                (state / name).chmod(0o755)
            threading.Thread(target=cargo.serve_forever, kwargs={'poll_interval': 0.05}, daemon=True).start()
            result = subprocess.run(
                [sys.executable, script, *args], cwd=tree, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT, text=True, timeout=60,
                env={'GITHUB_SHA': '0' * 40, **environment, 'PATH': directory, 'PYTHONPATH': directory,
                     'HOME': directory, 'TMPDIR': directory, 'RUNNER_TEMP': directory, 'FILTER_STATE': directory,
                     'FILTER_PLATFORM': platform, 'PYTHONDONTWRITEBYTECODE': '1'})
            cargo.shutdown()
        calls = cargo.calls
        for line in (state / 'scripts').read_text().splitlines():
            words = json.loads(line)[1:]
            calls += [('script', words[index:]) for index, word in enumerate(words) if word.endswith('.py')][:1]
        crash = re.search(r'^Traceback .*', result.stdout, re.M | re.S)
        return calls, cargo.marks, crash and crash[0].strip().splitlines()[-1]


def literals(script):
    """The strings of a Python script that look like the name of a test, or a part of one."""
    nodes = list(ast.walk(ast.parse(script)))
    keys = {id(key) for node in nodes if isinstance(node, ast.Dict) for key in node.keys}
    return sorted({node.value for node in nodes if isinstance(node, ast.Constant)
                   and isinstance(node.value, str) and id(node) not in keys
                   and re.fullmatch(r'(\w+::)+\w*|[a-z0-9]+(_[a-z0-9]+){3,}', node.value)})


# --- Workflows -------------------------------------------------------------------

def combinations(matrix):
    """The jobs of a `strategy.matrix`; an expression instead of a list stays unresolved."""
    if not isinstance(matrix, dict):
        return [{}]
    axes = {key: values for key, values in matrix.items()
            if key not in ('include', 'exclude') and isinstance(values, list)}
    jobs = [dict(zip(axes, values)) for values in itertools.product(*axes.values())] if axes else []
    for extra in matrix.get('include', []):
        joined = [job for job in jobs if all(job.get(key) == extra[key] for key in axes if key in extra)]
        for job in joined:
            job.update(extra)
        if not joined:
            jobs.append(dict(extra))
    return [job for job in jobs or [{}]
            if not any(all(job.get(key) == value for key, value in out.items())
                       for out in matrix.get('exclude', []))]


def steps(workflow):
    """(name, whether its `if` holds, shell, platform, environment, text) of every `run` step of every job."""
    data = yaml.safe_load(workflow)
    for job_name, job in data.get('jobs', {}).items():
        for values in combinations(job.get('strategy', {}).get('matrix')):
            def fill(text, quote=False):
                known = {'matrix.' + key: value for key, value in values.items()}
                text = re.sub(r'\$\{\{ *(matrix\.[\w-]+) *\}\}',
                              lambda match: str(known.get(match[1], match[0])), str(text))
                return re.sub(r'\bmatrix\.[\w-]+', lambda match: repr(known.get(match[0], match[0])), text) \
                    if quote else text
            runner = fill(job.get('runs-on', ''), quote=True).lower()
            platform = next((name for name in ('macos', 'windows') if name in runner), 'linux')
            system = {'linux': 'Linux', 'macos': 'macOS', 'windows': 'Windows'}[platform]
            for index, step in enumerate(job.get('steps', [])):
                condition = fill(step.get('if', ''), quote=True).replace('runner.os', repr(system))
                literal = re.findall(r"'([^']*)' (==|!=) '([^']*)'", condition)
                if 'run' not in step:
                    continue
                applies = '||' in condition or all(
                    (left == right) == (sign == '==') for left, sign, right in literal)
                environment = {key: re.sub(r'\$\{\{.*?\}\}', '__expression__', fill(item))
                               for scope in (data, job, step) for key, item in (scope.get('env') or {}).items()}
                shell = step.get('shell') or next(
                    (scope['defaults']['run']['shell'] for scope in (job, data)
                     if scope.get('defaults', {}).get('run', {}).get('shell')),
                    'pwsh' if platform == 'windows' else 'bash')
                yield (f'{job_name}: {step.get("name", index)}', applies, shell, platform, environment,
                       re.sub(r'\$\{\{.*?\}\}', '__expression__', fill(step['run']), flags=re.S))


class Reading:
    """Everything that the workflows and STARTED run, and the `problems` found on the way."""

    def __init__(self, workflows, packages, root=ROOT, started=()):
        self.root, self.packages, self.lock = root, packages, threading.Lock()
        self.problems, self.vendored, self.checked, self.excepted = [], set(), set(), set()
        self.scripts, self.jobs, self.unreached, self.unfinished, self.waiting = set(), set(), {}, {}, []
        jobs = [(f'{workflow}: {name}', *step) for workflow, text in workflows.items()
                for name, *step in steps(text)]
        with tempfile.TemporaryDirectory() as directory, ThreadPoolExecutor(os.cpu_count()) as pool:
            list(pool.map(lambda job: self.step(*job), jobs))
            self.found = set(self.scripts)
            for path, _, platform, args, environment in started:
                self.script([path, *args], platform, environment)
            self.trees = queue.Queue()
            for index in range(os.cpu_count()):
                self.trees.put(Path(directory, str(index)))
            self.marks, self.reached = {}, set()
            while self.waiting:
                waiting, self.waiting = self.waiting, []
                list(pool.map(lambda job: self.python(*job), waiting))
        for path in self.scripts & set(self.marks):
            if self.marks[path] - self.reached:
                self.unfinished.setdefault(path, 'a `cargo test` in the text was not reached')
        for path in self.unfinished:
            self.names(path)
        self.problems += [f'{where}: a `cargo test` in the text was not reached'
                          for where, marks in self.unreached.items() if not marks or set.intersection(*marks)]
        self.problems = sorted(set(self.problems))

    def step(self, where, applies, shell, platform, environment, text):
        if CARGO_TEST.search(text):
            self.unreached.setdefault(where, [])
        if applies:
            self.read(where, shell, text, platform, environment)

    def read(self, where, shell, text, platform, environment, args=()):
        if not re.search(r'\bcargo\b|\b(?:scripts|inbox)/', text):
            return
        unreached = set()
        try:
            if 'pwsh' in shell or 'powershell' in shell:
                calls = list(powershell_calls(text, {'env:' + key: item for key, item in environment.items()}))
            else:
                calls, unreached = bash_calls(text, environment, platform, args)
        except (ValueError, KeyError, subprocess.TimeoutExpired) as error:
            if CARGO_TEST.search(text):
                self.problems.append(f'{where}: {error}')
                self.unreached.setdefault(where, []).append(set())
            return
        self.unreached.setdefault(where, []).append(unreached)
        self.take(where, calls, platform, environment)

    def take(self, where, calls, platform, environment):
        for kind, words in calls:
            if kind == 'script':
                self.script(words, platform, environment)
                continue
            if vendored := {name for name in VENDORED for word in words if word.endswith(name)}:
                self.vendored |= vendored
                continue
            self.checked.add((platform, *words))
            self.problems += [f'{where}: {platform}: {text}' for text in stale(words, self.packages, platform)]

    def script(self, words, platform, environment):
        match = re.search(r'\b(?:scripts|inbox)/.*', words[0])
        path = match[0] if match else ''
        if not (self.root / path).is_file() or Path(path).name.startswith('test_'):
            return
        if path in EXCEPTIONS:
            self.excepted.add(path)
            return
        python = path.endswith('.py')
        job = path, tuple(words[1:]), platform, None if python else tuple(sorted(environment.items()))
        with self.lock:
            if job in self.jobs:
                return
            self.jobs.add(job)
            self.scripts.add(path)
        text = (self.root / path).read_text(encoding='utf-8')
        if python:
            if CARGO_TEST.search(text):
                self.waiting.append((path, words[1:], platform, environment))
            return
        if path.endswith('PKGBUILD'):
            text += '\nbuild\n'
        self.read(path, 'pwsh' if path.endswith('.ps1') else 'bash', text, platform, environment, words[1:])

    def python(self, path, args, platform, environment):
        tree = self.trees.get()
        try:
            if not tree.exists():
                self.marks = copy_sources(self.root, tree)
            calls, reached, crash = python_calls(tree, self.packages, platform, path, args, environment)
            self.take(path, calls, platform, environment)
            self.reached |= reached
            if crash:
                self.unfinished[path] = crash
        except subprocess.TimeoutExpired as error:
            self.problems.append(f'{path} on {platform}: {error}')
        finally:
            self.trees.put(tree)

    def names(self, path):
        """Check a script that was not read to its end by what is written in it."""
        text = (self.root / path).read_text(encoding='utf-8')
        calls = [[getattr(word, 'value', None) for word in words[index + 1:]]
                 for words, index in written_calls(ast.parse(text))]
        complete = [args for args in calls if all(isinstance(word, str) for word in args)]
        for args in complete:
            failures = [stale(args, self.packages, platform) for platform in PLATFORMS]
            self.problems += [] if [] in failures else [f'{path}: {failures[0][0]}']
        if len(complete) < len(calls):
            tests = [test for name, package in self.packages.items() if re.search(rf'[\'"]{name}[\'"]', text)
                     for names in package['targets'].values() for test in names]
            self.problems += [f'{path}: no test {name}' for name in literals(text)
                              if not any(name in test for test in tests)]


def unread(root, scripts):
    """The files with a `cargo test` that are not among the scripts that were read."""
    files = [file for folder in ('scripts', 'inbox') for file in sorted((root / folder).rglob('*'))
             if file.suffix in ('', '.sh', '.py', '.ps1') and file.is_file() and not file.name.startswith('test_')]
    return [name for file in files if (name := file.relative_to(root).as_posix()) not in scripts
            and CARGO_TEST.search(file.read_text(encoding='utf-8', errors='ignore'))]


@unittest.skipUnless(sys.platform.startswith('linux'), 'the recording Cargo needs Bash with /dev/tcp')
class WorkflowTestFilters(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        workflows = {file.relative_to(ROOT).as_posix(): file.read_text(encoding='utf-8')
                     for folder in ('.forgejo', '.github') for file in (ROOT / folder / 'workflows').glob('*.y*ml')}
        cls.reading = Reading(workflows, workspace(ROOT), started=STARTED)

    def test_every_filter_selects_an_existing_test(self):
        self.assertGreater(len(self.reading.checked), 1000)
        self.assertEqual([problem for problem in self.reading.problems
                          if not problem.startswith(tuple(EXCEPTIONS))], [])

    def test_every_script_with_a_cargo_test_is_read(self):
        self.assertEqual(unread(ROOT, self.reading.scripts | BY_HAND | set(EXCEPTIONS)), [])

    def test_exceptions_are_still_needed(self):
        self.assertEqual([name for name in EXCEPTIONS if name not in self.reading.excepted
                          and not any(problem.startswith(name) for problem in self.reading.problems)], [])
        self.assertEqual(BY_HAND - set(unread(ROOT, self.reading.scripts)), set())
        self.assertEqual([path for path, *_ in STARTED if path in self.reading.found], [])
        self.assertEqual(set(self.reading.unfinished), set(UNFINISHED), self.reading.unfinished)
        self.assertEqual(self.reading.vendored, VENDORED)


DEMO = {
    'crates/demo/Cargo.toml': """
[package]
name = "demo"
autotests = false
[features]
support = []
[[test]]
name = "reader"
required-features = ["support"]
""",
    'crates/demo/src/lib.rs': """
#[cfg(all(
    test,
    target_os = "macos"
))]
mod native {
    #[test]
    fn mac_only() {}
}
#[cfg(windows)]
use std::os;
mod kept {
    #[test]
    fn stays() {}
    #[test]
    #[ignore]
    fn slow() {}
    #[cfg(feature = "support")]
    #[test]
    fn supported() {}
}
""",
    'crates/demo/tests/reader.rs': 'mod moved;\n',
    'crates/demo/tests/moved.rs': '#[test]\nfn works() {}\n',
    'crates/other/Cargo.toml': '[package]\nname = "other"\n',
    'crates/other/src/lib.rs': '#[test]\nfn elsewhere() {}\n',
}


@unittest.skipUnless(sys.platform.startswith('linux'), 'the recording Cargo needs Bash with /dev/tcp')
class NewWorkflow(unittest.TestCase):
    """What a workflow nobody listed here is told about its filters."""

    def read(self, run, runner='ubuntu-24.04', matrix=None, scripts=None, **step):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, text in {'scripts/ci/none.sh': '', **DEMO, **(scripts or {})}.items():
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(text)
            job = {'runs-on': runner, 'steps': [{'name': 'step', 'run': run, **step}]}
            if matrix:
                job['strategy'] = {'matrix': matrix}
            reading = Reading({'new.yml': yaml.safe_dump({'jobs': {'job': job}})}, workspace(root), root)
            return [problem.removeprefix('new.yml: job: step: ') for problem in reading.problems]

    def test_filters_are_checked_in_the_target_they_name(self):
        for call, problems in (
                ('-p demo --lib kept::', []),
                ('-p demo --lib', []),
                ('-p demo --lib gone::', ['linux: demo gone::']),
                ('-p demo --lib moved::works', ['linux: demo moved::works']),
                ('-p demo --features support --test reader moved::', []),
                ('-p demo --features support --test=reader kept::',
                 ['linux: --test=reader kept::', 'linux: demo kept::']),
                ('-p demo moved::', ['linux: demo --test=reader needs its required features for moved::',
                                     'linux: demo moved::']),
                ('-p demo -p other elsewhere', ['linux: demo elsewhere']),
                ('--workspace elsewhere', []),
                ('--workspace gone', ['linux: gone']),
                ('-p demo --lib kept::stay -- --exact', ['linux: demo kept::stay']),
                ('-p demo --lib kept::stays -- --exact --nocapture', []),
                ('-p demo --lib kept::stays -- --skip stays', ['linux: demo kept::stays']),
                ('-p demo --lib -- kept::stays gone', ['linux: demo gone']),
                ('-p demo --lib kept::stays -- --ignored', ['linux: demo kept::stays']),
                ('-p demo --lib supported', ['linux: demo supported']),
                ('-p demo --lib --features demo/support supported', []),
                ('-p demo --lib native::', ['linux: demo native::'])):
            with self.subTest(call):
                self.assertEqual(self.read(f'cargo test --locked {call}'), problems)

    def test_what_cannot_be_read_is_an_error(self):
        for run, problem in (
                ('cargo test -p demo --test reader moved::', 'reader needs support'),
                ('cargo test -p demo --test gone moved::', 'no test target --test=gone'),
                ('cargo test -p gone kept::', 'no package gone'),
                ('cargo test -p demo --surprise kept::', "unknown option '--surprise'"),
                ('cargo test -p demo --features gone kept::', 'no feature gone'),
                ('cargo test -p demo kept:: moved::', 'one filter'),
                ('cargo test -p demo --lib "$UNKNOWN::a"', 'demo ::a'),
                ('cargo test -p demo --lib ${{ inputs.filter }}', 'demo __expression__'),
                ('[[ $UNKNOWN ]] && cargo test -p demo --lib kept::', 'was not reached'),
                ('never() {\n  cargo test -p demo --lib kept::\n}', 'was not reached')):
            with self.subTest(run):
                self.assertIn(problem, '\n'.join(self.read(run)))
        self.assertIn('cannot resolve: $unknown', self.read('cargo test -p demo $unknown', 'windows-2022')[0])
        self.assertIn('was not reached', self.read(
            'cargo test -p demo kept::', **{'if': "runner.os == 'macOS'"})[0])

    def test_bash_is_followed(self):
        self.assertEqual(self.read("""
set -euo pipefail
# cargo test -p demo --lib commented
filters=(kept:: xa::)
filters+=(xb::)
for filter in "${filters[@]}"; do
  cargo test -p demo --lib "$filter" -- --list | tee "$RUNNER_TEMP/list"
  grep -q ': test$' "$RUNNER_TEMP/list" || exit 1
done
run_quote() {
  local package=$1; shift
  env A=1 cargo test -p "$package" "$@" -- --nocapture
}
run_quote demo --lib xc::
timeout 5m bash -c 'cargo test -p demo \\
  --lib xd::'
command=(cargo test -p demo --lib)
"${command[@]}" xe::
if [[ $RUNNER_OS = macOS ]]; then cargo test -p demo --lib xf::; else cargo test -p demo --lib xg::; fi
""", '${{ matrix.os }}', {'os': ['ubuntu-24.04', 'macos-15']}), sorted(
            [f'{platform}: demo x{name}::' for platform in ('linux', 'macos') for name in 'abcde']
            + ['linux: demo xg::', 'macos: demo xf::']))

    def test_matrix_and_platform_gates(self):
        matrix = {'os': ['macos-15', 'windows-2022'], 'filter': ['kept::', 'native::'],
                  'include': [{'os': 'ubuntu-24.04', 'filter': 'gone::'}]}
        run = 'cargo test -p demo --lib ${{ matrix.filter }}'
        self.assertEqual(self.read(run, '${{ matrix.os }}', matrix, shell='bash'),
                         ['linux: demo gone::', 'windows: demo native::'])
        self.assertEqual(self.read(run, '${{ matrix.os }}', matrix, shell='bash', **{'if': "runner.os == 'macOS'"}), [])

    def test_scripts_are_followed(self):
        python = """
import subprocess, sys
from pathlib import Path
PREFIX = 'kept::'
def run(name, *args):
    command = ['cargo', 'test', '-p', 'demo', '--lib', name, '--', *args]
    return subprocess.run(command, text=True, stdout=subprocess.PIPE)
listed = run(PREFIX, '--list')
assert 'kept::stays: test' in listed.stdout.splitlines()
if 'kept::gone: test' not in listed.stdout:
    raise RuntimeError('verdicts do not matter here')
assert run(PREFIX + sys.argv[1], '--exact').returncode == 0
"""
        scripts = {
            'scripts/ci/outer.sh': 'python3 scripts/ci/inner.py "$1"\n',
            'scripts/ci/inner.py': python,
            'scripts/ci/native.ps1': "foreach ($filter in @('kept::', 'x::')) { & cargo test -p demo --lib $filter }\n"}
        self.assertEqual(self.read('bash scripts/ci/outer.sh stays', scripts=scripts), [])
        self.assertEqual(self.read('scripts/ci/outer.sh y', scripts=scripts),
                         ['scripts/ci/inner.py: linux: demo kept::y'])
        self.assertEqual(self.read('./scripts/ci/native.ps1', 'windows-2022', scripts=scripts),
                         ['scripts/ci/native.ps1: windows: demo x::'])
        # A script that cannot go on is checked by the names in its text.
        stops = python.replace('listed =', "Path('vendor/gone').read_text()\nlisted =").replace("'kept::'", "'left::'")
        self.assertEqual(self.read('python3 scripts/ci/inner.py y', scripts={'scripts/ci/inner.py': stops}),
                         ['scripts/ci/inner.py: no test left::'])

    def test_a_script_that_nothing_starts_is_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            script = Path(directory, 'scripts/ci/lost.py')
            script.parent.mkdir(parents=True)
            script.write_text("subprocess.run(['cargo', 'test', 'a::'])\n")
            self.assertEqual(unread(Path(directory), set()), ['scripts/ci/lost.py'])


class PowerShell(unittest.TestCase):
    def test_loops_and_splats_are_expanded(self):
        calls = list(powershell_calls("""
        foreach ($row in @(
          # A comment with an apostrophe: it's skipped.
          @('okilum-shell', '--features', 'reader-test-support', '--test', 'reader', 'a::'),
          @('okilum-core', '--lib', 'b::')
        )) {
          $a = @('test', '--locked', '-p') + $row
          $found = & cargo @a -- --list 2>$null
        }
        foreach ($pair in @(@('one', '--lib', 'c'), @('two', '--test', 'x', 'd'))) {
          $target = $pair[1..($pair.Length - 2)]
          $filter = $pair[$pair.Length - 1]
          cargo test -p $pair[0] @target $filter -- --exact; if ($LASTEXITCODE) { exit 1 }
        }
        $a = @('test', '-p', 'three', '--lib'); if ($env:FILTER) { $a += $env:FILTER }; & cargo @a
        python scripts/ci/one.py audio; exit $LASTEXITCODE
""", {'env:FILTER': 'from_env'}))
        self.assertEqual([(kind, ' '.join(words)) for kind, words in calls], [
            ('cargo', 'test --locked -p okilum-shell --features reader-test-support --test reader a:: -- --list'),
            ('cargo', 'test --locked -p okilum-core --lib b:: -- --list'),
            ('cargo', 'test -p one --lib c -- --exact'),
            ('cargo', 'test -p two --test x d -- --exact'),
            ('cargo', 'test -p three --lib from_env'),
            ('script', 'scripts/ci/one.py audio'),
        ])

    def test_a_lost_variable_is_reported(self):
        for text in ('cargo test -p demo --lib $unknown -- --list\n',
                     "$a = @('test')\n$a = Get-Content x\n& cargo @a -- --list\n"):
            with self.subTest(text), self.assertRaisesRegex(ValueError, 'cannot resolve'):
                list(powershell_calls(text, {}))


if __name__ == '__main__':
    unittest.main()
