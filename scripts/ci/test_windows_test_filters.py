"""Every test filter in the native Windows workflows and checks selects a test that exists.

The companion of test_macos_test_filters.py (#4178). The two Forgejo native lanes are
PowerShell and the shared macOS/Windows lanes are Bash, so the few constructs their
`cargo test` calls use are expanded here; anything else fails instead of being skipped.
"""
import importlib.util
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

# Also importable as `python3 -m unittest scripts/ci/test_windows_test_filters.py`.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_macos_test_filters import ROOT, unmatched


WORKFLOWS = ROOT / '.github/workflows'
POWERSHELL = ('forgejo-native-core.yml', 'forgejo-native-shell.yml')
BASH = ('embeds-native.yml', 'manager-panels-native.yml', 'manifests-native.yml',
        'math-native.yml', 'rules-native.yml', 'updater-native.yml')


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


if __name__ == '__main__':
    unittest.main()
