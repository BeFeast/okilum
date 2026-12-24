"""Every test filter in check-macos.sh selects a test that exists in its target.

The native suite fails when a filter matches nothing, but only after an hour on a
hosted Mac. Moving a suite from a crate's `src` to its `tests` harness is enough to
cause that (#4178), so resolve the filters from the sources here, without Cargo.
Platform `cfg` gates are not evaluated: a Linux-only test still counts as a match.
"""
from pathlib import Path
import re
import shlex
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
# rustfmt keeps each of these on its own line, and indentation gives the nesting.
STARTS = ('#[', 'mod ', 'pub mod ', 'pub(', 'fn ', 'async fn ')
ITEM = re.compile(
    r'#\[path = "(?P<path>[^"]+)"\]'
    r'|(?P<test>#\[(?:\w+::)*test\b)'
    r'|(?:pub(?:\([^)]*\))? )?mod (?P<mod>\w+) ?(?P<open>[;{])'
    r'|(?:async )?fn (?P<fn>\w+)')


def collect(file, module, directory, names):
    """Add the full path of every test in `file` and the modules it declares."""
    path, is_test, stack = None, False, []
    for line in file.read_text(encoding='utf-8').splitlines():
        code = line.lstrip(' ')
        # The prefix check keeps this fast: the crates hold several hundred thousand lines.
        item = ITEM.match(code) if code.startswith(STARTS) else None
        if not item:
            continue
        if item['path']:
            path = item['path']
            continue
        if item['test']:
            is_test = True
            continue
        indent = len(line) - len(code)
        while stack and indent <= stack[-1][0]:
            stack.pop()
        prefix, folder = stack[-1][1:] if stack else (module, directory)
        if item['fn']:
            if is_test:
                names.add('::'.join(prefix + [item['fn']]))
        else:
            name = item['mod']
            base = folder if stack else file.parent
            if item['open'] == '{':
                stack.append((indent, prefix + [name], base / path if path else folder / name))
            elif path:
                child = base / path
                if child.is_file():
                    collect(child, prefix + [name], child.parent, names)
            else:
                for child in (folder / (name + '.rs'), folder / name / 'mod.rs'):
                    if child.is_file():
                        collect(child, prefix + [name], folder / name, names)
        path, is_test = None, False


def target_tests(root, package, target):
    crate = root / 'crates' / package
    if target == '--lib':
        files = [crate / 'src/lib.rs']
    elif target == '--tests':
        files = [crate / 'src/lib.rs', *sorted((crate / 'tests').glob('*.rs'))]
    else:
        files = [crate / 'tests' / (target.split('=', 1)[1] + '.rs')]
    names = set()
    for file in files:
        if file.is_file():
            collect(file, [], file.parent, names)
    return names


def filters(script):
    """(package, target, filter, exact) of each run_tests call, with `for` loops expanded."""
    script = script.replace('\\\n', ' ')
    script = re.sub(
        r'^for (\w+) in ([^;\n]+); do\n(.*?)^done$',
        lambda loop: ''.join(
            loop[3].replace('${' + loop[1] + '}', value).replace('$' + loop[1], value)
            for value in loop[2].split()),
        script, flags=re.M | re.S)
    for call in re.findall(r'^ *run_tests (.+)$', script, re.M):
        package, target, name, *rest = shlex.split(call)
        yield package, target, name, '--exact' in rest


def unmatched(root, script):
    cache, missing = {}, []
    for package, target, name, exact in filters(script):
        key = package, target
        if key not in cache:
            cache[key] = target_tests(root, package, target)
        if not any(test == name if exact else name in test for test in cache[key]):
            missing.append(f'{package} {target} {name}')
    return missing


class MacosTestFilters(unittest.TestCase):
    def test_every_filter_selects_an_existing_test(self):
        script = (ROOT / 'scripts/ci/check-macos.sh').read_text(encoding='utf-8')
        calls = list(filters(script))
        self.assertGreater(len(calls), 50)
        self.assertFalse([call for call in calls if '$' in call[2]])
        self.assertEqual(unmatched(ROOT, script), [])

    def test_a_suite_moved_out_of_the_library_is_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            crate = root / 'crates/demo'
            (crate / 'src').mkdir(parents=True)
            (crate / 'tests/moved').mkdir(parents=True)
            (crate / 'src/lib.rs').write_text(
                'mod kept {\n    #[test]\n    fn stays() {}\n    fn helper() {}\n}\n')
            (crate / 'tests/reader.rs').write_text(
                'mod moved {\n    mod tests;\n}\n#[path = "moved/other.rs"]\nmod renamed;\n')
            (crate / 'tests/moved/tests.rs').write_text('#[gpui::test]\nasync fn works() {}\n')
            (crate / 'tests/moved/other.rs').write_text('#[test]\nfn listed() {}\n')
            script = '''
run_tests demo --lib kept::stays --exact
run_tests demo --lib kept::helper
run_tests demo --lib moved::tests::
run_tests demo --test=reader moved::tests::
run_tests demo --test=reader renamed::listed --exact
for name in \\
    works \\
    gone; do
    run_tests demo --test=reader "moved::tests::$name" --exact
done
'''
            self.assertEqual(unmatched(root, script), [
                'demo --lib kept::helper',
                'demo --lib moved::tests::',
                'demo --test=reader moved::tests::gone',
            ])


if __name__ == '__main__':
    unittest.main()
