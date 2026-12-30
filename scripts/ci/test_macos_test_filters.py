"""Every test filter in check-macos.sh selects an existing test.

The native suite fails when a filter matches nothing, but only after an hour on a
hosted Mac. Moving a suite from a crate's `src` to its `tests` harness is enough to
cause that (#4178), so resolve the filters from the sources here, without Cargo.
Platform `cfg` gates are not evaluated by `unmatched`: a Linux-only test still counts
as a match. test_windows_test_filters.py reads this script again, and every workflow,
with the gates of each platform.
"""
import functools
from pathlib import Path
import re
import shlex
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
# rustfmt keeps each of these on its own line, and indentation gives the nesting.
STARTS = ('#[', '#![cfg(', 'mod ', 'pub mod ', 'pub(', 'fn ', 'async fn ')
ITEM = re.compile(
    r'#\[path = "(?P<path>[^"]+)"\]'
    r'|#(?P<file>!?)\[cfg\((?P<cfg>.*)\)\]'
    r'|(?P<ignored>#\[ignore\b)'
    r'|(?P<test>#\[(?:\w+::)*test\b)'
    r'|(?:pub(?:\([^)]*\))? )?mod (?P<mod>\w+) ?(?P<open>[;{])'
    r'|(?:async )?fn (?P<fn>\w+)')


@functools.lru_cache(maxsize=None)
def holds(cfg, platform, features):
    """Whether a `cfg` predicate is true in a test build for `platform`."""
    head, _, body = cfg.partition('(')
    if head in ('all', 'any', 'not'):
        parts, depth = [''], 0
        for char in body[:-1]:
            depth += (char == '(') - (char == ')')
            if char == ',' and not depth:
                parts.append('')
            else:
                parts[-1] += char
        results = [holds(part.strip(), platform, features) for part in parts if part.strip()]
        return {'all': all(results), 'any': any(results), 'not': not results[0]}[head]
    key, _, value = cfg.partition(' = ')
    if key == 'feature':
        return value.strip('"') in features
    if key == 'target_os':
        return value.strip('"') == platform
    known = {'test': True, 'debug_assertions': True, 'unix': platform != 'windows',
             'windows': platform == 'windows',
             'target_pointer_width = "64"': True,
             'native_manager': True}  # The build scripts set it on all three platforms.
    if cfg not in known:
        raise ValueError(f'cannot evaluate cfg({cfg})')
    return known[cfg]


def collect(file, module, directory, names, gates=()):
    """Add {full path: [gates]} of every test in `file` and the modules it declares.

    The gates are the `cfg` predicates on the way to the test, and 'ignored'.
    """
    path, is_test, stack, pending, attribute = None, False, [], [], ''
    for line in file.read_text(encoding='utf-8').splitlines():
        code = line.lstrip(' ')
        if attribute:
            attribute += code + (' ' if code.endswith(',') else '')
            if not code.endswith(']'):
                continue
            code, attribute = attribute.replace(', )', ')'), ''
        elif code.startswith(('#[', '#![cfg(')) and ']' not in code:
            attribute = code
            continue
        # The prefix check keeps this fast: the crates hold several hundred thousand lines.
        item = ITEM.match(code) if code.startswith(STARTS) else None
        if not item:
            if pending and code and not code.startswith(('#', '//')):
                pending = []
            continue
        if item['path']:
            path = item['path']
            continue
        if item['cfg']:
            if item['file']:
                gates += (item['cfg'],)
            else:
                pending.append(item['cfg'])
            continue
        if item['ignored']:
            pending.append('ignored')
            continue
        if item['test']:
            is_test = True
            continue
        indent = len(line) - len(line.lstrip(' '))
        while stack and indent <= stack[-1][0]:
            stack.pop()
        prefix, folder, outer = stack[-1][1:] if stack else (module, directory, gates)
        inner, pending = (*outer, *pending), []
        if item['fn']:
            if is_test:
                names.setdefault('::'.join(prefix + [item['fn']]), []).append(inner)
        else:
            name = item['mod']
            base = folder if stack else file.parent
            if item['open'] == '{':
                stack.append((indent, prefix + [name], base / path if path else folder / name, inner))
            elif path:
                child = base / path
                if child.is_file():
                    collect(child, prefix + [name], child.parent, names, inner)
            else:
                for child in (folder / (name + '.rs'), folder / name / 'mod.rs'):
                    if child.is_file():
                        collect(child, prefix + [name], folder / name, names, inner)
        path, is_test = None, False


def target_tests(root, package, target):
    crate = root / 'crates' / package
    if target == '--lib':
        files = [crate / 'src/lib.rs']
    elif target == '--tests':
        files = [crate / 'src/lib.rs', *sorted((crate / 'tests').glob('*.rs'))]
    else:
        files = [crate / 'tests' / (target.split('=', 1)[1] + '.rs')]
    names = {}
    for file in files:
        if file.is_file():
            collect(file, [], file.parent, names)
    return names


def expand_loops(script):
    """Join continued lines and unroll the unindented `for name in ...` loops."""
    script = script.replace('\\\n', ' ')
    return re.sub(
        r'^for (\w+) in ([^;\n]+); do\n(.*?)^done$',
        lambda loop: ''.join(
            loop[3].replace('${' + loop[1] + '}', value).replace('$' + loop[1], value)
            for value in loop[2].split()),
        script, flags=re.M | re.S)


def filters(script):
    """(package, target, filter, exact) of each run_tests call, with `for` loops expanded."""
    for call in re.findall(r'^ *run_tests (.+)$', expand_loops(script), re.M):
        package, target, name, *rest = shlex.split(call)
        yield package, target, name, '--exact' in rest


def unmatched(root, calls):
    cache, missing = {}, []
    for package, target, name, exact in calls:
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
        self.assertEqual(unmatched(ROOT, calls), [])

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
            self.assertEqual(unmatched(root, filters(script)), [
                'demo --lib kept::helper',
                'demo --lib moved::tests::',
                'demo --test=reader moved::tests::gone',
            ])


if __name__ == '__main__':
    unittest.main()
