"""Keep Sprint test commands, bundles and mutable state in the fixture tree."""
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys


TOOLS = ('lsregister', 'open', 'osascript', 'launchctl', 'codesign', 'PlistBuddy',
         'machine-lease', 'log', 'spctl', 'ioreg')
ABSOLUTE_TOOL = re.compile(
    r'/(?:[\w.+-]+/)*(?:' + '|'.join(TOOLS) + r')(?=[\s\'";,)]|$)', re.M,
)
PATH_GUARD = """import pathlib, sys
root = pathlib.Path(sys.argv[1]).resolve()
for argument in sys.argv[2:]:
    path = pathlib.Path(argument)
    if not path.is_absolute() or not path.resolve().is_relative_to(root):
        sys.exit(f'Sprint test path escapes the fixture: {argument}')
"""


def isolate_process():
    """Drop the user's Git setup and proxies for this process and its children.

    Commit signing can open a password dialog, and a proxy carries even a
    loopback upload to another machine. NO_PROXY=* also keeps Python from
    reading the macOS system proxy settings.
    """
    for name in list(os.environ):
        if name.startswith('GIT_') or name.lower().endswith('_proxy'):
            del os.environ[name]
    os.environ.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', NO_PROXY='*', no_proxy='*')


def fixture_path(root, path):
    path = Path(path)
    if not path.is_absolute() or not path.resolve().is_relative_to(root.resolve()):
        raise ValueError(f'Sprint test path escapes the fixture: {path}')
    return path


def fixture_env(root, tools, **overrides):
    root = root.resolve()
    fixture_path(root, tools)
    tools.mkdir(exist_ok=True)
    for name in TOOLS:
        shim = tools / name
        fixture_path(root, shim)
        if not shim.exists():
            shim.write_text(f'#!/bin/bash\nprintf "%s\\n" {shlex.quote(name)} >> "$HOME/unexpected-sprint-tools"\n'
                            f'echo "Unexpected Sprint test tool: {name}" >&2\nexit 99\n')
            shim.chmod(0o755)
        if not os.access(shim, os.X_OK):
            raise ValueError(f'Sprint test tool is not executable: {shim}')
    # Keep workflow overrides explicit. Shell startup files, user Python
    # modules and inherited Git configuration can otherwise escape the fixture.
    env = {name: value for name, value in os.environ.items()
           if not name.startswith(('OKILUM_', 'MACHINE_LEASE_', 'GIT_', 'XDG_', 'DYLD_', 'BASH_FUNC_'))
           and name not in ('BASH_ENV', 'ENV', 'PYTHONPATH', 'PYTHONHOME', 'CARGO_TARGET_DIR')}
    env.update(HOME=str(root), TMPDIR=str(root), TMP=str(root), TEMP=str(root),
               XDG_CONFIG_HOME=str(root / 'config'), XDG_STATE_HOME=str(root / 'state'),
               XDG_CACHE_HOME=str(root / 'cache'), XDG_DATA_HOME=str(root / 'data'),
               MACHINE_LEASE_STORE=str(root / 'leases'), PYTHONNOUSERSITE='1',
               GIT_CONFIG_NOSYSTEM='1', PATH=str(tools) + os.pathsep + os.environ['PATH'])
    env.update(overrides)
    for name in ('HOME', 'TMPDIR', 'TMP', 'TEMP', 'MACHINE_LEASE_STORE', 'OKILUM_SPRINT_APP',
                 'OKILUM_SPRINT_HOME', 'OKILUM_CHECKOUT'):
        if name in env:
            fixture_path(root, env[name])
    return env


def stub_absolute_tools(source, root, tools):
    fixture_path(root, tools)
    return ABSOLUTE_TOOL.sub(lambda match: str(tools / Path(match[0]).name), source)


def fixture_run(root, command, *, env, **kwargs):
    home = fixture_path(root, env['HOME'])
    for tool in TOOLS:
        selected = shutil.which(tool, path=env['PATH'])
        if not selected:
            raise ValueError(f'Missing test shim for {tool}')
        fixture_path(root, selected)
    result = subprocess.run(command, cwd=root, env=env, **kwargs)
    violations = home / 'unexpected-sprint-tools'
    if violations.exists():
        raise AssertionError(f'Unstubbed Sprint test tools: {violations.read_text()}')
    return result


def sprint_fixture_script(source, root, tools):
    # Keep absolute commands in the production script. Only the scratch copy
    # can bind them to shims and redirect the legacy app fallback.
    if not re.search(r"^ENDPOINT = 'http://127\.0\.0\.1:[0-9]+/feedback'$", source, flags=re.M):
        raise ValueError('The Sprint test feedback endpoint must be on loopback')
    source = stub_absolute_tools(source, root, tools)
    for tool in ('lsregister', 'PlistBuddy'):
        path = str(tools / tool)
        source = source.replace(f'lsregister={path}\n', f'lsregister={shlex.quote(path)}\n')
        source = source.replace(f'$({path} ', f'$({shlex.quote(path)} ')
    source, count = re.subn(r'^legacy_app=.*$', 'legacy_app="$HOME/Legacy/Okilum.app"', source, flags=re.M)
    if count != 1:
        raise ValueError('Sprint legacy fallback must be redirected')
    guard = f'{shlex.quote(sys.executable)} -c {shlex.quote(PATH_GUARD)} {shlex.quote(str(root.resolve()))}'
    for anchor, paths in (
        ('umask 077', '"$HOME" "$TMPDIR" "$OKILUM_SPRINT_APP" "$OKILUM_SPRINT_HOME" '
         '"$OKILUM_CHECKOUT" "$MACHINE_LEASE_STORE"'),
        ('resolve_target_app || exit 1', '"$app" "$app_work_dir"'),
        ('    local lock=$1 owner pid since age', '"$lock"'),
    ):
        if source.count(anchor) != 1:
            raise ValueError(f'Sprint fixture cannot guard {anchor}')
        # Bash disables errexit inside functions called in a conditional.
        source = source.replace(anchor, f'{anchor}\n{guard} {paths} || {{ trap - EXIT; exit 98; }}', 1)
    return source
