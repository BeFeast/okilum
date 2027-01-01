"""Hosted fast execution/reporting controls; no Cargo or build-slot runs."""
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import yaml

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
spec = importlib.util.spec_from_file_location("hosted_pre_merge", HERE / "hosted-pre-merge.py")
hosted = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hosted)


class HostedCase(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        script = self.root / "scripts/ci/pool-pre-merge.sh"
        script.parent.mkdir(parents=True)
        script.write_text('''#!/usr/bin/env bash
python3 - <<'PY'
import os,pathlib
if os.environ['PHASES'] != 'MISSING':
    pathlib.Path(os.environ['OKILUM_POOL_RECEIPT']).write_text(os.environ['PHASES'])
PY
exit "$PHASE_EXIT"
''')
        # This suite itself runs inside a part, whose name must not leak in.
        self.env = dict(OKILUM_PRE_MERGE_PART="all",
                        GITHUB_ACTIONS="true", RUNNER_ENVIRONMENT="github-hosted",
                        OKILUM_SOURCE_COMMIT="a" * 40, RUNNER_TEMP=str(self.root),
                        GITHUB_ENV=str(self.root / "environment"),
                        GITHUB_OUTPUT=str(self.root / "outputs"))

    def execute(self, phases, status=0):
        data = phases if isinstance(phases, str) else json.dumps(phases)
        with patch.dict(os.environ, dict(self.env, PHASES=data, PHASE_EXIT=str(status))), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return hosted.main(self.root)

    def phase_result(self, name):
        outputs = dict(line.split("=", 1) for line in (self.root / "environment").read_text().splitlines())
        return subprocess.run(["bash", str(HERE / "pool-phase.sh"), name],
                              env=dict(os.environ, **outputs), capture_output=True, text=True, timeout=5)


@unittest.skipUnless(sys.platform == "linux", "Linux hosted execution")
class HostedPreMerge(HostedCase):
    def test_outside_hosted_runner_is_rejected_before_execution(self):
        for env in ({"GITHUB_ACTIONS": "false"}, {"RUNNER_ENVIRONMENT": "self-hosted"},
                    {"OKILUM_SOURCE_COMMIT": "not-a-sha"}):
            with self.subTest(env=env), patch.dict(os.environ, dict(self.env, **env)), \
                    patch.object(hosted.subprocess, "run") as execute, \
                    contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(hosted.main(self.root), 75)
                execute.assert_not_called()

    def test_pass_receipt_retains_source_and_named_phase_reporting(self):
        phases = [{"name": "Check formatting", "code": 0},
                  {"name": "Pool shard complete", "code": 0}]
        self.assertEqual(self.execute(phases), 0)
        self.assertEqual((self.root / "outputs").read_text(), "kind=verdict\n")
        self.assertEqual(self.phase_result("Check formatting").returncode, 0)
        self.assertEqual(self.phase_result("--overall").returncode, 0)
        env = dict(line.split("=", 1) for line in (self.root / "environment").read_text().splitlines())
        execution = json.loads(Path(env["OKILUM_POOL_SHARDS"]).read_text())
        self.assertEqual(execution[0]["shard"], "github-hosted")
        self.assertEqual(execution[0]["source"], "a" * 40)

    def test_failed_or_missing_phase_cannot_be_reported_as_pass(self):
        for phases, status in (([{"name": "Check formatting", "code": 1},
                                 {"name": "Pool shard complete", "code": 1}], 1),
                               ([{"name": "Check formatting", "code": None, "skipped": True},
                                 {"name": "Pool shard complete", "code": 1}], 1),
                               ([{"name": "Pool shard complete", "code": 0}], 0)):
            with self.subTest(phases=phases):
                self.assertEqual(self.execute(phases, status), 0)
                self.assertNotEqual(self.phase_result("Check formatting").returncode, 0)
                if status:
                    self.assertNotEqual(self.phase_result("--overall").returncode, 0)

    def test_missing_malformed_truncated_or_inconsistent_receipts_are_infrastructure(self):
        for phases, status in (("MISSING", 0), ("{bad", 0),
                               ([{"name": "Check formatting", "code": 0}], 0),
                               ([{"name": "Pool shard complete", "code": 1}], 0)):
            with self.subTest(phases=phases):
                self.assertEqual(self.execute(phases, status), 75)
                self.assertFalse((self.root / "outputs").exists())

    def test_timeout_cannot_pass_even_with_a_preexisting_complete_receipt(self):
        def timed_out(command, **options):
            Path(options["env"]["OKILUM_POOL_RECEIPT"]).write_text(
                '[{"name":"Pool shard complete","code":0}]')
            self.assertEqual(command[2:4], ["hosted-pre-merge", "1800"])
            return subprocess.CompletedProcess(command, 124)
        with patch.dict(os.environ, self.env), patch.object(hosted.subprocess, "run", side_effect=timed_out), \
                contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(hosted.main(self.root), 75)
        self.assertFalse((self.root / "outputs").exists())


def full_receipt(part, code=0, source="a" * 40, drop=None):
    phases = [{"name": name, "code": 0} for name in hosted.PARTS[part] if name != drop]
    phases[-1]["code"] = code
    return json.dumps({"execution": {"shard": part, "state": "fail" if code else "pass",
                                     "rc": int(bool(code)), "source": source},
                       "phases": [*phases, {"name": hosted.COMPLETE, "code": code}]})


@unittest.skipUnless(sys.platform == "linux", "Linux hosted execution")
class PreMergeParts(HostedCase):
    def collect(self, outputs, **needed):
        for name in ("environment", "outputs"):
            (self.root / name).unlink(missing_ok=True)
        needs = json.dumps({"pre-merge-part": {"result": "success", "outputs": outputs, **needed}})
        with patch.dict(os.environ, dict(self.env, NEEDS_JSON=needs)), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return hosted.collect()

    def green(self, **changes):
        return {**{part: full_receipt(part) for part in hosted.PARTS}, **changes}

    def test_part_output_round_trips_into_the_required_job(self):
        outputs = {}
        for part in hosted.PARTS:
            self.env["OKILUM_PRE_MERGE_PART"] = part
            self.assertEqual(self.execute(json.loads(full_receipt(part))["phases"]), 0)
            lines = dict(line.split("=", 1) for line in (self.root / "outputs").read_text().splitlines())
            outputs[part] = lines[part]
            (self.root / "outputs").unlink()
        self.assertEqual(self.collect(outputs), 0)
        self.assertEqual(self.phase_result("--overall").returncode, 0)
        gate = yaml.safe_load((ROOT / ".github/workflows/agent-checks.yml").read_text())["jobs"]["pre-merge"]
        named = [step["run"].split('"')[1] for step in gate["steps"] if 'pool-phase.sh "' in step.get("run", "")]
        self.assertGreaterEqual(len(named), 8)
        for name in named:
            self.assertEqual(self.phase_result(name).returncode, 0, name)

    def test_a_failure_in_any_part_fails_its_reporter_and_the_overall_step(self):
        for part, phases in hosted.PARTS.items():
            with self.subTest(part=part):
                self.assertEqual(self.collect(self.green(**{part: full_receipt(part, code=101)})), 0)
                self.assertNotEqual(self.phase_result(phases[-1]).returncode, 0)
                self.assertNotEqual(self.phase_result("--overall").returncode, 0)

    def test_passing_receipts_need_a_successful_job_result(self):
        self.assertEqual(self.collect(self.green()), 0)
        for result in ("failure", "cancelled", "skipped", "", None):
            with self.subTest(result=result):
                self.assertEqual(self.collect(self.green(), result=result), 75)
                self.assertFalse((self.root / "outputs").exists())
                # A phase that really failed is still named beside that result.
                self.assertEqual(self.collect(self.green(lint=full_receipt("lint", code=1)), result=result), 0)
                self.assertNotEqual(self.phase_result(hosted.PARTS["lint"][-1]).returncode, 0)
                self.assertEqual(self.phase_result("Check formatting").returncode, 0)
                self.assertNotEqual(self.phase_result("--overall").returncode, 0)

    def test_seed_saves_only_after_a_full_passing_receipt(self):
        def saved(receipt, part="lint"):
            env = dict(self.env, OKILUM_PRE_MERGE_PART=part, PART_RECEIPT=receipt)
            with patch.dict(os.environ, env), contextlib.redirect_stdout(io.StringIO()):
                return hosted.require_pass() == 0
        self.assertTrue(saved(full_receipt("lint")))
        self.assertFalse(saved(full_receipt("lint"), part="release"))
        self.assertFalse(saved(full_receipt("release"), part="unknown"))
        for receipt in ("", "{bad", full_receipt("lint", code=1), full_receipt("lint", source="b" * 40),
                        *(full_receipt("lint", drop=phase) for phase in hosted.PARTS["lint"])):
            self.assertFalse(saved(receipt), receipt)

    def test_a_lost_part_is_never_green(self):
        for part, phases in hosted.PARTS.items():
            for lost in (None, "", "{bad", full_receipt(part, source="b" * 40),
                         full_receipt("lint" if part != "lint" else "checks"),
                         *(full_receipt(part, drop=phase) for phase in phases)):
                with self.subTest(part=part, lost=lost):
                    self.assertEqual(self.collect(self.green(**{part: lost})), 75)
                    self.assertFalse((self.root / "outputs").exists())
        # Beside a real failure it stays a code verdict, and still not a pass.
        self.assertEqual(self.collect(self.green(lint=full_receipt("lint", code=1), release=None)), 0)
        self.assertNotEqual(self.phase_result("--overall").returncode, 0)
        with patch.dict(os.environ, dict(self.env, NEEDS_JSON="{}")), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(hosted.collect(), 75)

    def phases_of(self, part):
        """The phase names and commands pool-pre-merge.sh runs for one part."""
        library = self.root / "pool-phase-lib.sh"
        library.write_text("""pool_receipt_init() { :; }; pool_ensure_git() { :; }; pool_finish() { :; }
pool_phase() { printf '%s\\t%s\\n' "$1" "$(tr '\\n' ' ' <<<"${*:2}")"; }
""")
        script = (HERE / "pool-pre-merge.sh").read_text().replace(
            '"$(dirname "${BASH_SOURCE[0]}")/pool-phase-lib.sh"', str(library), 1)
        result = subprocess.run(["bash", "-c", script], env=dict(os.environ, OKILUM_PRE_MERGE_PART=part),
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0 if part != "unknown" else 64, result.stderr)
        return dict(line.split("\t", 1) for line in result.stdout.splitlines())

    def test_parts_together_run_every_phase_with_its_command(self):
        everything = self.phases_of("all")
        parts = {part: self.phases_of(part) for part in hosted.PARTS}
        for part, phases in parts.items():
            self.assertEqual(tuple(phases), hosted.PARTS[part])
            for name, command in phases.items():
                if name != hosted.COMBOS:
                    self.assertEqual(command, everything[name], name)
        self.assertEqual(set().union(*parts.values()), set(everything))
        self.assertEqual({part: phases[hosted.COMBOS].split()[2:] for part, phases in parts.items()
                          if hosted.COMBOS in phases}, {"lint": ["--group", "tests"], "release": ["--group", "bins"]})
        self.assertEqual(everything[hosted.COMBOS].split()[2:], [])
        self.phases_of("unknown")

    def test_combination_groups_are_a_partition(self):
        def names(*group):
            return subprocess.run(["bash", str(HERE / "shell-feature-combos.sh"), *group, "--list"],
                                  capture_output=True, text=True, check=True).stdout.split()
        tests, bins = names("--group", "tests"), names("--group", "bins")
        self.assertTrue(tests and bins)
        self.assertCountEqual(tests + bins, names())

    def test_cache_seed_builds_what_the_parts_restore(self):
        load = lambda name: yaml.safe_load((ROOT / ".github/workflows" / name).read_text())
        part = load("agent-checks.yml")["jobs"]["pre-merge-part"]
        seed = load("pre-merge-cache.yml")["jobs"]["seed"]
        step = lambda job, prefix: next(s for s in job["steps"] if str(s.get("uses", "")).startswith(prefix)
                                        or s.get("name") == prefix)
        restore, look = step(part, "actions/cache/restore@"), step(seed, "actions/cache/restore@")
        save = step(seed, "actions/cache/save@")
        self.assertEqual(restore["with"]["key"], look["with"]["key"])
        for used in (look, save):
            self.assertEqual(restore["with"]["path"], used["with"]["path"])
        self.assertNotIn("restore-keys", {**restore["with"], **look["with"]}, "exact dependency set only")
        self.assertIn("${{ steps.key.outputs.digest }}", restore["with"]["key"])
        keys = [step(job, "Identify the dependency set") for job in (part, seed)]
        self.assertEqual(keys[0]["run"], keys[1]["run"])
        self.assertIn("pre-merge-cache-key.py", keys[0]["run"])
        for job in (part, seed):
            names = [entry.get("name") for entry in job["steps"]]
            self.assertLess(names.index("Install system libraries"), names.index("Identify the dependency set"))
            self.assertIn("$(cat scripts/ci/pre-merge-native-packages.txt)",
                          step(job, "Install system libraries")["run"])
        self.assertNotIn("if", step(seed, "Install system libraries"))
        require = step(seed, "Require every phase, then drop this workspace's own crates")
        self.assertEqual(require["env"], {"PART_RECEIPT": "${{ steps.pool.outputs[matrix.part] }}"})
        self.assertTrue(require["run"].startswith("python3 scripts/ci/hosted-pre-merge.py --require-pass\n"))
        self.assertEqual(part["runs-on"], seed["runs-on"])
        self.assertEqual(part["env"], seed["env"])
        packages = lambda job: step(job, "Install system libraries")["run"].replace("${{ matrix.packages }}", "").split()
        self.assertEqual(packages(part), packages(seed))
        cached = [leg["part"] for leg in part["strategy"]["matrix"]["include"] if leg["part"] != "checks"]
        self.assertEqual(cached, seed["strategy"]["matrix"]["part"])
        self.assertNotIn("${{ secrets.", (ROOT / ".github/workflows/pre-merge-cache.yml").read_text())


class PruneWorkspaceArtifacts(unittest.TestCase):
    def test_only_workspace_artifacts_are_removed(self):
        prune_spec = importlib.util.spec_from_file_location("prune", HERE / "prune-workspace-artifacts.py")
        prune = importlib.util.module_from_spec(prune_spec)
        prune_spec.loader.exec_module(prune)
        names = prune.member_names({"packages": [{"name": "okilum-shell", "targets": [
            {"name": "okilum"}, {"name": "build-script-build"}]}]})
        h = "-0123456789abcdef"
        own = [f"debug/.fingerprint/okilum-shell{h}/lib", f"debug/deps/libokilum_shell{h}.rmeta",
               f"debug/deps/okilum{h}.d", f"debug/build/okilum-shell{h}/out/x", "debug/incremental/a/b"]
        kept = [f"debug/.fingerprint/gpui{h}/lib", f"debug/deps/libgpui{h}.rmeta",
                f"debug/build/serde{h}/build-script-build", f"debug/deps/libokilum_other{h}.rmeta"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in own + kept:
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text("")
            self.assertGreater(prune.prune(root, names), 0)
            self.assertEqual([name for name in own if (root / name).exists()], [])
            self.assertEqual([name for name in kept if not (root / name).exists()], [])
            self.assertEqual(prune.prune(root, names), 0, "a second pass finds nothing")
            metadata = {"packages": [{"name": "okilum-shell", "targets": [
                {"name": "okilum", "kind": ["bin"]}, {"name": "text", "kind": ["test"]}]}]}
            (root / f"debug/build/serde{h}/out").mkdir()
            (root / f"debug/build/serde{h}/out/text.rs").write_text("")
            self.assertEqual(prune.leftovers(root, metadata), [])
            # A directory that prune() does not know, as after a Cargo layout change.
            for name in (f"debug/new/deep/libokilum_shell{h}.rmeta", "debug/new/okilum-shell/0123/out",
                         f"debug/new/text{h}", f"debug/new/text{h}.d", "debug/new/examples/text"):
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text("")
                self.assertEqual(len(prune.leftovers(root, metadata)), 1, name)
                shutil.rmtree(root / "debug/new")


class CacheKey(unittest.TestCase):
    # Written out, not taken from the script: dropping an input there must fail here.
    REQUIRED = ("rust-toolchain.toml", "Cargo.lock", "Cargo.toml", "scripts/vendor-setup.sh",
                "scripts/markdown-parsers-setup.py", "scripts/velopack-setup.py", "scripts/gpui-0.3.0-setup.py",
                "scripts/patches/0001-a.diff", "scripts/comrak/manifest.json", "scripts/comrak/reference-audit.diff",
                "scripts/markdown/manifest.json", "scripts/markdown/tokenizer-runs.diff",
                "scripts/velopack/manifest.json", "scripts/velopack/hidden-delta.diff",
                "scripts/gpui-0.3.0/manifest.json", "scripts/ci/pool-pre-merge.sh",
                "scripts/ci/shell-feature-combos.sh", "scripts/ci/prune-workspace-artifacts.py",
                "scripts/ci/pre-merge-cache-key.py", "scripts/ci/pre-merge-native-packages.txt",
                ".cargo/config.toml", "crates/a/.cargo/config")
    MANIFEST = "crates/a/Cargo.toml"
    BASE = '[package]\nname = "a"\nversion = "1.0.0"\n[dependencies]\nx = "1"\n[features]\nf = []\n'

    def setUp(self):
        key_spec = importlib.util.spec_from_file_location("cache_key", HERE / "pre-merge-cache-key.py")
        self.key = importlib.util.module_from_spec(key_spec)
        key_spec.loader.exec_module(self.key)
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root, tools = Path(temp.name) / "tree", Path(temp.name) / "tools"
        tools.mkdir()
        files = {name: "mold\ncmake\n" for name in self.REQUIRED}
        for name, text in {**files, self.MANIFEST: self.BASE, "crates/a/src/lib.rs": "1",
                           "scripts/pdfium-setup.py": "1"}.items():
            (self.root / name).parent.mkdir(parents=True, exist_ok=True)
            (self.root / name).write_text(text)
        self.git("init", "-q")
        self.git("-c", "core.excludesFile=/dev/null", "add", "-A")
        for name, body in (("cc", 'echo "cc $CC_VERSION"'), ("dpkg-query", 'printf "$DPKG"')):
            (tools / name).write_text(f"#!/bin/sh\n{body}\n")
            (tools / name).chmod(0o755)
        self.env = {"PATH": f"{tools}:{os.environ['PATH']}", "RUNNER_ENVIRONMENT": "github-hosted",
                    "ImageOS": "ubuntu24", "ImageVersion": "1",
                    "CC_VERSION": "13", "DPKG": "mold amd64 2 installed\\ncmake amd64 3 installed\\n"}

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True)

    def digest(self, **changes):
        return self.key.digest(self.root, {**self.env, **changes})

    def test_every_required_file_changes_the_key_alone(self):
        first = self.digest()
        for name in self.REQUIRED:
            with self.subTest(name=name):
                before = (self.root / name).read_text()
                (self.root / name).write_text(before + "# changed\n" if not name.endswith(".txt") else "mold cmake")
                self.assertNotEqual(self.digest(), first)
                (self.root / name).write_text(before)
        self.assertEqual(self.digest(), first)

    def test_manifests_count_by_dependencies_and_features_only(self):
        first = self.digest()

        def changed(name, text):
            before = (self.root / name).read_text()
            (self.root / name).write_text(text)
            try:
                return self.digest() != first
            finally:
                (self.root / name).write_text(before)

        for text in (self.BASE.replace('x = "1"', 'x = "2"'), self.BASE.replace("f = []", 'f = ["x/std"]'),
                     self.BASE + "[target.'cfg(unix)'.dev-dependencies]\ny = \"1\"\n"):
            self.assertTrue(changed(self.MANIFEST, text), text)
        self.assertFalse(changed(self.MANIFEST, self.BASE + '# note\n[[test]]\nname = "t"\n'))
        self.assertFalse(changed("crates/a/src/lib.rs", "2"))
        self.assertFalse(changed("scripts/pdfium-setup.py", "2"))

    def test_every_native_input_changes_the_key_alone(self):
        first = self.digest()
        for change in ({"ImageOS": "ubuntu26"}, {"ImageVersion": "2"}, {"CC_VERSION": "14"},
                       {"DPKG": self.env["DPKG"].replace("mold amd64 2", "mold amd64 2.1")},
                       {"DPKG": self.env["DPKG"].replace("cmake amd64 3", "cmake amd64 3.1")},
                       *({name: "x"} for name in (
                           "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC", "RUSTC_WRAPPER", "RUSTUP_TOOLCHAIN",
                           "CARGO_INCREMENTAL", "CARGO_BUILD_RUSTFLAGS", "CARGO_BUILD_TARGET",
                           "CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_RELEASE_LTO",
                           "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER", "CC", "CXX", "CFLAGS", "CXXFLAGS",
                           "LDFLAGS", "CC_x86_64_unknown_linux_gnu", "TARGET_CFLAGS", "PKG_CONFIG_PATH",
                           "AR", "HOST_CC", "CXX_x86_64-unknown-linux-gnu", "AR_x86_64_unknown_linux_gnu",
                           "CFLAGS_x86_64-unknown-linux-gnu", "CPATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH",
                           "LIBRARY_PATH", "LD_LIBRARY_PATH", "PKG_CONFIG", "PKG_CONFIG_SYSROOT_DIR",
                           "PKG_CONFIG_ALLOW_CROSS", "TARGET_PKG_CONFIG_PATH", "CMAKE_GENERATOR",
                           "OPENSSL_NO_VENDOR", "OPENSSL_LIB_DIR"))):
            with self.subTest(change=change):
                self.assertNotEqual(self.digest(**change), first)
        # What differs between two runs of the same commit must not count.
        self.assertEqual(self.digest(GITHUB_RUN_ID="7", RUNNER_TEMP="/x", CARGO_HOME="/y", HOME="/z",
                                     GITHUB_ENV="/e", INVOCATION_ID="8", SYSTEMD_EXEC_PID="9"), first)

    def test_an_incomplete_input_is_an_error_not_a_key(self):
        for change in ({"DPKG": "mold amd64 2 installed\\n"}, {"ImageVersion": ""}, {"ImageOS": ""}, {"CC_VERSION": "", "PATH": "/nonexistent"},
                       {"DPKG": self.env["DPKG"].replace("3 installed", "3 config-files")}):
            with self.subTest(change=change), self.assertRaises(SystemExit):
                self.digest(**change)
        # Outside a hosted runner the environment is recorded as far as it exists.
        self.assertTrue(self.digest(RUNNER_ENVIRONMENT="self-hosted", ImageOS="", ImageVersion="", DPKG=""))
        self.git("rm", "-q", "--cached", "Cargo.lock")
        with self.assertRaises(SystemExit):
            self.digest()


class ReclaimHostedDisk(unittest.TestCase):
    def test_deletes_only_below_the_required_free_space(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, body in (("df", 'printf "Avail\\n%s\\n" "$FREE_KB"'), ("sudo", 'echo "$@" >> "$CALLS"')):
                (root / name).write_text(f"#!/bin/sh\n{body}\n")
                (root / name).chmod(0o755)
            for free, calls in ((20, 0), (14, 0), (13, 1)):
                log = root / f"calls-{free}"
                env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", CALLS=str(log),
                           FREE_KB=str(free * 1024 * 1024))
                subprocess.run(["bash", str(HERE / "reclaim-hosted-disk.sh"), "14"], env=env, check=True,
                               capture_output=True, timeout=10)
                self.assertEqual(len(log.read_text().splitlines()) if log.exists() else 0, calls, free)
