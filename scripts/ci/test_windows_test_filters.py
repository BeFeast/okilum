"""Every test filter in the native Windows workflows and checks selects a test that exists.

The companion of test_macos_test_filters.py (#4178). The two Forgejo native lanes are
PowerShell and the shared macOS/Windows lanes are Bash, so the few constructs their
`cargo test` calls use are expanded here; anything else fails instead of being skipped.

The Linux suites and the native control scripts are run for real against a fake Cargo
that selects tests as Cargo and libtest do, from the names found in the sources.
"""
import importlib.util
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

# Also importable as `python3 -m unittest scripts/ci/test_windows_test_filters.py`.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_macos_test_filters import ROOT, target_tests, unmatched


WORKFLOWS = ROOT / '.github/workflows'
POWERSHELL = ('forgejo-native-core.yml', 'forgejo-native-shell.yml')
BASH = ('embeds-native.yml', 'manager-cleanup-native.yml', 'manager-panels-native.yml',
        'manifests-native.yml', 'math-native.yml', 'rules-native.yml', 'updater-native.yml')


def script(name):
    spec = importlib.util.spec_from_file_location(
        name.replace('-', '_'), Path(__file__).with_name(name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def cargo_call(args):
    """(package, target, filter, exact) of a `cargo test` argument list; None without a filter."""
    split = args.index('--') if '--' in args else len(args)
    options, exact = args[:split], '--exact' in args[split:]
    package, target, features, names = None, '--tests', '', []
    words = iter(options[1:])
    for word in words:
        flag, equals, value = word.partition('=')
        if flag in ('-p', '--test', '--features'):
            value = value if equals else next(words)
            if flag == '-p':
                package = value
            elif flag == '--test':
                target = '--test=' + value
            else:
                features = value
        elif word == '--lib':
            target = word
        elif word and not word.startswith('-'):
            names.append(word)
    if '$' in ' '.join(options) or len(names) > 1 or names and package is None:
        raise ValueError(f'cannot resolve: cargo {shlex.join(args)}')
    if not names:
        return None
    if (package, target) == ('okilum-shell', '--test=reader') \
            and 'reader-test-support' not in features:
        raise ValueError(f'the reader target needs reader-test-support: {names[0]}')
    return package, target, names[0], exact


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
    r'|^ +(?P<env>[A-Z]+): (?P<setting>\S+)$'
    r'|\$(?P<name>\w+) (?P<add>\+?)= '
    r'|\bcargo (?P<args>(?:test\b|@)[^\n;]*)', re.M)


def powershell_calls(text, names=None):
    names = {} if names is None else names
    if not names:
        text = re.sub(r'^ *#.*\n', '', text, flags=re.M)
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
        elif match['env']:
            names['env:' + match['env']] = match['setting'].strip("'")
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
                    # Only the part before `--` matters; `@skip` holds libtest options.
                    args += names.get(word[1:], ['$' + word[1:]])
                elif word.startswith('$'):
                    args.append(value(word, names))
                else:
                    args.append(word)
            if '--no-run' not in args and (call := cargo_call(args)):
                yield call


def bash_calls(text):
    text = re.sub(r'^ *#.*\n', '', text, flags=re.M).replace('\\\n', ' ')
    for name, extra in re.findall(r'^ *(\w+)\+=\((.*)\)$', text, re.M):
        text = re.sub(rf'^( *{name}=\(.*)\)$', lambda line: f'{line[1]} {extra})', text, flags=re.M)
    for name, items in re.findall(r'^ *(\w+)=\((.*)\)$', text, re.M):
        text = text.replace('"${' + name + '[@]}"', items)
    # A plain variable takes the value of its last assignment above the call.
    names, output = {}, []
    text = re.sub(
        r'^( *)for (\w+) in ([^;\n]+); do\n(.*?)^\1done$',
        lambda loop: ''.join(loop[4].replace('$' + loop[2], item) for item in loop[3].split()),
        text, flags=re.M | re.S)
    for line in text.splitlines():
        if match := re.fullmatch(r' *(\w+)=([\w:]+)', line):
            names[match[1]] = match[2]
        elif match := re.match(r' *cargo (test .*)', line):
            command = re.split(r' [|>] ?', match[1])[0]
            for name, item in names.items():
                command = command.replace('$' + name, item)
            args = shlex.split(command)
            if '--no-run' not in args and (call := cargo_call(args)):
                output.append(call)
    return output


FEATURE = 'reader-test-support'
# These targets declare FEATURE in `required-features`.
GATED = {('okilum-shell', '--test=reader'), ('okilum-shell', '--test=reader_incremental')}
# linux-rust-tests.sh puts these before every call to keep the feature union.
UNION = ['-p', 'okilum-write-authority', '-p', 'okilum-core', '-p', 'okilum-shell', '-p', 'okilum-t3']


def inventory():
    """{package: {target: test names}} of the whole workspace."""
    return {crate.name: {target: sorted(target_tests(ROOT, crate.name, target)) for target in (
                '--lib', *('--test=' + file.stem for file in sorted((crate / 'tests').glob('*.rs'))))}
            for crate in sorted((ROOT / 'crates').iterdir()) if (crate / 'src/lib.rs').is_file()}


def select(args, tests):
    """What `cargo test` would run: the filter and [(package, target, names)].

    A gated target that a call without target options skips has None for its names.
    """
    split = args.index('--') if '--' in args else len(args)
    packages, targets, features, names, skipped = [], [], '', [], []
    words = iter(args[1:split])
    for word in words:
        if word in ('-p', '--test', '--features'):
            item = next(words)
            if word == '-p':
                packages.append(item)
            elif word == '--test':
                targets.append('--test=' + item)
            else:
                features += item
        elif word == '--lib':
            targets.append(word)
        elif not word.startswith('-'):
            names.append(word)
    words = iter(args[split + 1:])
    for word in words:
        if word == '--skip':
            skipped.append(next(words))
    if len(names) > 1 or not packages or set(packages) - set(tests):
        raise ValueError(f'cannot resolve: cargo {shlex.join(args)}')
    name, exact = names[0] if names else '', '--exact' in args[split:]
    for target in targets:
        if target != '--lib' and not any(target in tests[package] for package in packages):
            raise ValueError(f'no test target {target}')
    result = []
    for package in dict.fromkeys(packages):
        for target in dict.fromkeys(targets or tests[package]):
            if target not in tests[package]:
                continue
            chosen = [test for test in tests[package][target]
                      if (test == name if exact else name in test)
                      and not any(skip in test for skip in skipped)]
            if (package, target) in GATED and FEATURE not in features:
                if targets:
                    raise ValueError(f'{target} needs {FEATURE}')
                chosen = None if chosen else []
            result.append((package, target, chosen))
    return name, result


def stale(calls, tests):
    """Calls with a filter where a package or test target named in the call has no match."""
    missing = []
    for args in calls:
        args = [word for word in args if word != '--locked']
        if args[1:1 + len(UNION)] == UNION and '-p' in args[1 + len(UNION):]:
            args = [args[0], *args[1 + len(UNION):]]
        elif '-p' not in args:
            continue
        try:
            name, selection = select(args, tests)
        except ValueError as error:
            missing.append(str(error))
            continue
        if not name:
            continue
        found = {(package, target) for package, target, names in selection if names}
        named = {package for package, _, _ in selection}
        if args[1:1 + len(UNION)] == UNION:
            named = set()  # Only the union: any of its packages may hold the test.
        missing += [f'{package} {name}' for package in sorted(named - {p for p, _ in found})]
        missing += [f'{target} {name}' for target in sorted(
            {target for _, target, _ in selection if '--test' in args and target != '--lib'}
            - {target for _, target in found})]
        missing += [f'{package} {target} {name} needs {FEATURE}'
                    for package, target, names in selection if names is None]
        if not found and not named:
            missing.append(name)
    return missing


def fake_cargo(argv):
    """Cargo, or a test binary it built, for `run_script`."""
    state = Path(argv[0]).parent
    tests = json.loads((state / 'tests.json').read_text(encoding='utf-8'))
    args = argv[1:]
    if Path(argv[0]).name != 'cargo':
        package, target = Path(argv[0]).name.split('@')
        args = ['test', '-p', package, *target.split('='), '--features', FEATURE, *args]
    if args[0] != 'test' or '--manifest-path' in args:
        return int(args[0] == 'test')  # The vendored toolkit has its own tests.
    if '--no-run' not in args:
        with (state / 'calls.jsonl').open('a', encoding='utf-8') as calls:
            calls.write(json.dumps(args) + '\n')
    try:
        _, selection = select(args, tests)
    except ValueError as error:
        print('error:', error)
        return 101
    source = Path('crates/okilum-core/src/tex.rs')
    control = any(re.fullmatch(r'OKILUM_\w+_CONTROL', key) for key in os.environ) \
        or source.is_file() and source.read_bytes() != (ROOT / source).read_bytes()
    for package, target, names in selection:
        stem = package.replace('-', '_') if target == '--lib' else target.split('=')[1]
        if '--no-run' in args:
            binary = state / f'{package}@{target}'
            binary.symlink_to('cargo')
            print(json.dumps({'reason': 'compiler-artifact', 'executable': str(binary),
                              'profile': {'test': True}, 'target': {'name': stem}}))
        elif '--list' in args:
            print(''.join(f'{name}: test\n' for name in names or ()), end='')
        elif names is not None:
            print(f'Running tests/{stem}.rs (target/debug/deps/{stem}-0)\nrunning {len(names)} '
                  f'test{"s" * (len(names) != 1)}')
            if control and names:
                # The scripts look for the assertion message, so show the failed test's file.
                for file in (ROOT / 'crates' / package).rglob('*.rs'):
                    text = file.read_text(encoding='utf-8')
                    if any(f'fn {name.split("::")[-1]}(' in text for name in names):
                        print('panicked at', file, text)
                print(f'test result: FAILED. 0 passed; {len(names)} failed;')
                return 101
            print(f'test result: ok. {len(names)} passed; 0 failed;')
    return 0


class WindowsTestFilters(unittest.TestCase):
    def check(self, names, parse, minimum):
        for name in names:
            with self.subTest(name):
                calls = list(parse((WORKFLOWS / name).read_text(encoding='utf-8')))
                self.assertGreaterEqual(len(calls), minimum)
                self.assertEqual(unmatched(ROOT, calls), [])

    def test_powershell_workflow_filters_select_existing_tests(self):
        self.check(POWERSHELL, powershell_calls, 20)

    def test_bash_workflow_filters_select_existing_tests(self):
        self.check(BASH, bash_calls, 2)

    def test_recovery_controls_select_existing_tests(self):
        recovery = script('windows-main-recovery-check')
        calls = [cargo_call(['test', '-p', package, *target, test, '--', '--exact'])
                 for *_, cases in recovery.GROUPS for package, target, test in cases]
        self.assertEqual(len(calls), 3)
        self.assertEqual(unmatched(ROOT, calls), [])

    def test_manager_check_selects_existing_tests(self):
        """Run the whole script against a fake Cargo and a copy of the source it edits."""
        manager = script('windows-manager-check')
        build = Path('crates/okilum-shell/build.rs')
        calls = []
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / build).parent.mkdir(parents=True)
            original = (ROOT / build).read_bytes()
            (root / build).write_bytes(original)

            def cargo(command, **_):
                self.assertEqual(command[0], 'cargo')
                calls.append(cargo_call(command[1:]))
                if (root / build).read_bytes() == original:
                    return subprocess.CompletedProcess(command, 0, 'listed: test\n', '')
                return subprocess.CompletedProcess(
                    command, 101, 'Windows must construct the shared native Manager\n'
                    'test result: FAILED. 0 passed; 1 failed;', '')

            with mock.patch.object(manager, 'ROOT', root), \
                    mock.patch.object(manager.sys, 'platform', 'win32'), \
                    mock.patch.object(manager.subprocess, 'run', cargo), \
                    mock.patch('builtins.print'):
                manager.main()
            self.assertEqual((root / build).read_bytes(), original)
        self.assertNotIn(None, calls)
        # Eight selections and the restored regression, each listed and run, and the control.
        self.assertEqual(len(calls), 19)
        self.assertEqual(unmatched(ROOT, dict.fromkeys(calls)), [])

    def test_tree_batch_check_selects_existing_tests(self):
        batch = script('tree-batch-check')
        calls = [cargo_call(['test', *target, 'issue2681_']) for target in batch.TARGETS.values()]
        calls += [cargo_call(['test', *target, name, '--', '--exact']) for target, name in (
            (batch.REGRESSION_TARGET, batch.REGRESSION), (batch.RETAINED_TARGET, batch.RETAINED))]
        self.assertEqual(unmatched(ROOT, calls), [])

    def test_powershell_loops_and_splats_are_expanded(self):
        calls = list(powershell_calls('''
        FILTER: from_env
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
'''))
        self.assertEqual(calls, [
            ('okilum-shell', '--test=reader', 'a::', False),
            ('okilum-core', '--lib', 'b::', False),
            ('one', '--lib', 'c', True),
            ('two', '--test=x', 'd', True),
            ('three', '--lib', 'from_env', False),
        ])

    def test_bash_arrays_and_loops_are_expanded(self):
        self.assertEqual(bash_calls('''
          filters=(a:: b::)
          filters+=(c::)
          for filter in "${filters[@]}"; do
            cargo test -p demo --lib "$filter" -- --list | tee "$RUNNER_TEMP/list.txt"
          done
          filter=d::
          cargo test -p demo --lib "$filter" -- --exact
'''), [('demo', '--lib', name, name == 'd::') for name in ('a::', 'b::', 'c::', 'd::')])

    def test_unresolved_or_featureless_calls_are_rejected(self):
        with self.assertRaisesRegex(ValueError, 'cannot resolve'):
            list(powershell_calls('cargo test -p demo --lib $unknown -- --list\n'))
        with self.assertRaisesRegex(ValueError, 'cannot resolve'):
            bash_calls('cargo test -p demo --lib "$unknown" -- --list\n')
        with self.assertRaisesRegex(ValueError, 'cannot resolve'):
            list(powershell_calls("$a = @('test')\n$a = Get-Content x\n& cargo @a -- --list\n"))
        with self.assertRaisesRegex(ValueError, 'needs reader-test-support'):
            cargo_call(['test', '-p', 'okilum-shell', '--test', 'reader', 'a::'])


@unittest.skipUnless(sys.platform.startswith('linux'), 'the fake Cargo is a POSIX script')
class ScriptTestFilters(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tests = inventory()

    def run_script(self, name, *args, sources=(), stubs=None):
        """Run a copy of scripts/ci/`name`; return its result and its `cargo test` calls."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for path in (f'scripts/ci/{name}', 'scripts/ci/require-target-tests.py', *sources):
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / path, root / path)
            for path, text in {
                    'scripts/ci/test-nofile.sh': '',
                    'scripts/ci/test-group.sh': '[[ $1 != --isolated-writer-account ]] || shift\nshift 2\n'
                                                'case $1 in cargo | env) exec "$@" ;; esac\n',
                    **(stubs or {})}.items():
                (root / path).write_text(text)
                (root / path).chmod(0o755)
            state = root / 'bin'
            state.mkdir()
            (state / 'tests.json').write_text(json.dumps(self.tests))
            (state / 'cargo').write_text(
                f'#!{sys.executable}\nimport sys\nsys.path.insert(0, {str(Path(__file__).resolve().parent)!r})\n'
                'from test_windows_test_filters import fake_cargo\nsys.exit(fake_cargo(sys.argv))\n')
            (state / 'cargo').chmod(0o755)
            environment = {key: item for key, item in os.environ.items() if not key.startswith('OKILUM_')}
            result = subprocess.run(
                [sys.executable if name.endswith('.py') else 'bash', f'scripts/ci/{name}', *args],
                cwd=root, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=300,
                env={**environment, 'PATH': f'{state}{os.pathsep}{os.environ["PATH"]}',
                     'RUNNER_TEMP': str(root)})
            log = state / 'calls.jsonl'
            calls = [json.loads(line) for line in log.read_text().splitlines()] if log.is_file() else []
            for path in sources:
                self.assertEqual((root / path).read_bytes(), (ROOT / path).read_bytes(), path)
            return result, calls

    def check(self, minimum, name, *args, status=0, **options):
        result, calls = self.run_script(name, *args, **options)
        self.assertEqual(stale(calls, self.tests), [])
        self.assertEqual(result.returncode, status, result.stdout[-3000:])
        self.assertGreaterEqual(len(calls), minimum)
        return result

    def test_linux_suites_select_existing_tests(self):
        self.check(50, 'linux-rust-tests.sh', 'checks')

    def test_live_preview_gate_selects_existing_tests(self):
        # The fake refuses the vendored toolkit, so exactly that step is counted as failed.
        result = self.check(8, 'live-preview-tests.sh', status=1, stubs={
            'scripts/vendor-setup.sh': '', 'scripts/ci/vendor-gpui.sh': 'VENDOR_GPUI=()\n'})
        self.assertIn('LIVE_PREVIEW_REGRESSION_FAILURES=1\n', result.stdout)

    def test_runtime_diagnostic_selects_existing_tests(self):
        self.check(3, 'runtime-fixture-diagnostic.sh')

    def test_math_controls_select_existing_tests(self):
        self.check(12, 'math-environment-check.py', sources=['crates/okilum-core/src/tex.rs'])

    def test_header_controls_select_existing_tests(self):
        viewers = 'crates/okilum-shell-viewers/src/'
        self.check(5, 'header-closing.py', sources=[
            'crates/okilum-shell/src/lib.rs', 'crates/okilum-shell/src/reader_actions.rs',
            *(viewers + name for name in ('lib.rs', 'reader_code_file/toolbar.rs', 'reader_viewer_chrome.rs',
                                          'reader_viewer_chrome/overflow.rs'))])

    def test_data_view_controls_select_existing_tests(self):
        viewers = 'crates/okilum-shell-viewers/src/'
        self.check(60, 'data-view-native.py', sources=[viewers + name for name in (
            'lib.rs', 'reader_delimited.rs', 'reader_code_file.rs', 'reader_code_file/toolbar.rs')],
            stubs={'scripts/pdfium-setup.py': ''})

    def test_stale_selections_are_reported(self):
        tests = {'okilum-shell': {'--lib': ['kept::a'], '--test=reader': ['moved::b', 'both::c']},
                 'okilum-core': {'--lib': ['core::d', 'both::e']},
                 'okilum-t3': {'--lib': []}, 'okilum-write-authority': {'--lib': []}}
        shell, gate = ['test', '-p', 'okilum-shell'], ['--features', FEATURE, '--test', 'reader']
        for expected, call in (
                ([], [*shell, '--lib', 'kept::']),
                (['okilum-shell moved::'], [*shell, '--lib', 'moved::']),
                ([], [*shell, *gate, 'moved::b', '--', '--exact']),
                (['--test=reader moved::', 'okilum-shell moved::'],
                 [*shell, *gate, 'moved::', '--', '--skip', 'moved::b']),
                (['--test=reader needs reader-test-support'], [*shell, '--test', 'reader', 'moved::']),
                (['no test target --test=gone'], [*shell, '--test', 'gone', 'moved::']),
                (['okilum-shell --test=reader both:: needs reader-test-support', 'okilum-shell both::'],
                 [*shell, 'both::']),
                # A match in the shared package union does not count for the package under test.
                (['okilum-shell both::'], ['test', *UNION, '-p', 'okilum-shell', '--lib', 'both::']),
                ([], ['test', *UNION, '--lib', 'core::']),
                (['moved::'], ['test', *UNION, '--lib', 'moved::'])):
            with self.subTest(call):
                self.assertEqual(sorted(stale([call], tests)), sorted(expected))


if __name__ == '__main__':
    unittest.main()
