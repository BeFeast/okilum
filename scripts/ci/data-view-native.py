#!/usr/bin/env python3
"""Native inventory, full regressions and compiled runtime negative controls."""
import os
import pathlib
import platform
import subprocess
import sys

CONTROL = 'OKILUM_DATA_VIEW_NATIVE_CONTROL'
SHELL = ['cargo', 'test', '--locked', '-p', 'okilum-shell', '--lib', '--features', 'data-view-native-harness']
VIEWERS = ['cargo', 'test', '--locked', '-p', 'okilum-shell-viewers', '--lib', '--features', 'data-view-native-harness']
# Reader tests that run from the reader-test-support integration targets (#3241, #4016).
def harness(target):
    return ['cargo', 'test', '--locked', '-p', 'okilum-shell', '--test', target,
            '--features', 'data-view-native-harness,reader-test-support']
READER = harness('reader')
INCREMENTAL = harness('reader_incremental')
# The shaped-line cache and bidi geometry moved out of the shell (#3233, #3234).
PLATFORM = ['cargo', 'test', '--locked', '-p', 'okilum-shell-platform', '--lib']
KIT = ['cargo', 'test', '--locked', '-p', 'okilum-shell-kit', '--lib']
STRUCTURED_TREE_FILTERS = ('data2813_', 'xml2813_', 'toml2813_', 'yaml2813_', 'verdicts2813_', 'corpus2813_')


def run(*args, control=None):
    env = dict(os.environ)
    env.pop(CONTROL, None)
    if control:
        env[CONTROL] = control
    result = subprocess.run(args, env=env, text=True, encoding='utf-8',
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    print(result.stdout, flush=True)
    return result


def suite(filter_, expected=None, *, base=SHELL):
    inventory = run(*base, filter_, '--', '--list')
    assert inventory.returncode == 0
    names = [line for line in inventory.stdout.splitlines() if line.endswith(': test')]
    assert names and (expected is None or len(names) == expected), (filter_, names)
    assert run(*base, filter_, '--', '--nocapture', '--test-threads=1').returncode == 0, filter_


# The Reader suites open real PDF files (#4058).
if 'OKILUM_PDFIUM_TEST_LIBRARY' not in os.environ:
    pdfium, library = {
        ('Linux', 'x86_64'): ('linux-x64', 'libpdfium.so'), ('Linux', 'aarch64'): ('linux-arm64', 'libpdfium.so'),
        ('Darwin', 'arm64'): ('mac-arm64', 'libpdfium.dylib'), ('Darwin', 'x86_64'): ('mac-x64', 'libpdfium.dylib'),
        ('Windows', 'AMD64'): ('win-x64', 'pdfium.dll'),
    }[(platform.system(), platform.machine())]
    directory = pathlib.Path('target/data-view-pdfium').resolve()
    subprocess.run([sys.executable, 'scripts/pdfium-setup.py', pdfium, str(directory),
                    str(directory / 'licenses')], check=True)
    os.environ['OKILUM_PDFIUM_TEST_LIBRARY'] = str(directory / library)

# Compile the three controls together rather than rebuilding the large UI crate
# for each mutation. Every default-positive suite and fired negative uses that
# same instrumented binary. No compilation failure counts as a fired control.
paths = {
    'lib.rs': pathlib.Path('crates/okilum-shell-viewers/src/lib.rs'),
    'reader_delimited.rs': pathlib.Path('crates/okilum-shell-viewers/src/reader_delimited.rs'),
    'reader_code_file.rs': pathlib.Path('crates/okilum-shell-viewers/src/reader_code_file.rs'),
    'reader_code_file/toolbar.rs': pathlib.Path('crates/okilum-shell-viewers/src/reader_code_file/toolbar.rs'),
}
original = {name: path.read_bytes() for name, path in paths.items()}
mutations = {
    'reader_delimited.rs': (b'this.sort_column(column, cx);',
                           b'if !crate::data_view_native_control("sort") { this.sort_column(column, cx); }'),
    'reader_code_file.rs': (b'.folding(true)', b'.folding(!crate::data_view_native_control("fold"))'),
    'reader_code_file/toolbar.rs': (b'if self.view != View::Table || self.table.is_some() {',
                                  b'if (self.view != View::Table || self.table.is_some()) && !crate::data_view_native_control("find") {'),
}
try:
    for name, (before, after) in mutations.items():
        assert original[name].count(before) == 1, name
        paths[name].write_bytes(original[name].replace(before, after))
    paths['lib.rs'].write_bytes(original['lib.rs'] + b'''
#[allow(dead_code)]
pub(crate) fn data_view_native_control(name: &str) -> bool {
    std::env::var("OKILUM_DATA_VIEW_NATIVE_CONTROL").is_ok_and(|value| value == name)
}
''')
    suite('data_view_2669_', 2, base=READER)
    suite('data_view_2669_', 6, base=VIEWERS)
    suite('code2771_', 2, base=VIEWERS)
    suite('data_table_2735_', 2, base=VIEWERS)
    for regression in ('code2810_', *STRUCTURED_TREE_FILTERS):
        suite(regression, base=VIEWERS)
    # Keep the existing selection/edit/recovery/image coverage unchanged.
    suite('table2812_', base=READER)
    suite('reader_viewer_chrome::', base=READER)
    # The incremental reconcile edit2803_ Reader tests (Unix only) run from the
    # reader_incremental integration target (#4001).
    if sys.platform != 'win32':
        suite('edit2803_', base=INCREMENTAL)
    suite('edit2803_', base=PLATFORM)
    suite('edit2803_', base=KIT)
    # The remaining shell unit test of the header Find series.
    suite('code2810_')
    suite('reader_files::tests::delimited_attachment_edit_saves_only_changed_bytes_and_conflicts_keep_drafts',
          1, base=READER)
    suite('reader_files::live::native_tests::native_image_notifications_evict_cached_pixels_and_recover',
          1, base=READER)
    for regression in [
        'edit2803_',
        'file2811_',
        'code2810_',
        'reader_shortcuts::tests::markdown_copy_shortcut_has_no_reader_or_toolkit_collision',
        'reader_shortcuts::tests::listed_actions_are_bound_and_unique',
        'reader_shortcuts::tests::every_bound_reader_action_is_listed',
        'reader_editor::mode_navigation_tests::',
        'reader_loading::quick_view_tests::window_mode_switch_keeps_typed_preview_entities_in_both_directions',
    ]:
        suite(regression, base=READER)
    for control, test, assertion, marker in [
        ('sort', 'data_table_2735_native_sort_filter_copy_and_wide_virtualization',
         'native header click sorted numerically', 'DATA_TABLE_2735_COMPILED_DISABLED_SORT_CONTROL_FIRED'),
        ('fold', 'data_view_2669_native_fold_copy_find_and_readonly_source',
         'native XML grammar supplies folds', 'DATA_VIEW_2669_COMPILED_DISABLED_FOLD_CONTROL_FIRED'),
        ('find', 'code2810_every_read_format_uses_header_field_and_unfolds_first_hit',
         'shared field', 'CODE2810_COMPILED_MISSING_HEADER_FIND_CONTROL_FIRED'),
    ]:
        negative = run(*VIEWERS, test, '--', '--nocapture', '--test-threads=1', control=control)
        assert negative.returncode != 0
        assert 'running 1 test' in negative.stdout
        assert 'test result: FAILED' in negative.stdout and 'panicked at' in negative.stdout
        assert assertion in negative.stdout, (control, negative.stdout)
        print(marker, flush=True)
finally:
    for name, data in original.items():
        paths[name].write_bytes(data)
assert all(path.read_bytes() == original[name] for name, path in paths.items())
# Rebuild the actual restored source once, retaining all three restoration
# positives. The native app above was built before any test instrumentation.
for filter_, marker in [
    ('data_table_2735_', 'DATA_TABLE_2735_RESTORED_NATIVE_SUITE_PASS'),
    ('data_view_2669_', 'DATA_VIEW_2669_RESTORED_NATIVE_SUITE_PASS'),
    ('code2810_', 'CODE2810_RESTORED_NATIVE_SUITE_PASS'),
]:
    suite(filter_, base=VIEWERS)
    if filter_ == 'code2810_':
        suite(filter_)
    if filter_ != 'data_table_2735_':
        suite(filter_, base=READER)
    print(marker, flush=True)
