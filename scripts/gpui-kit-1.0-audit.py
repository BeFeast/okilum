#!/usr/bin/env python3
"""Audit the vendor patch stack against GPUI Kit v1.0.0 and GPUI 0.3.0 (#1814).

Read-only with respect to the build: it never touches the vendor working tree,
Cargo files or generated `vendor/gpui-pre*` trees. Kit checks run in throwaway
git index files inside the vendor clone (it may fetch the two pinned commits
into that clone's object store). GPUI checks run on published crate archives
extracted into a temporary directory.

    python3 scripts/gpui-kit-1.0-audit.py --write-doc docs/upstream/gpui-kit-1.0-migration.md

The generated section of that document sits between the `audit:begin` and
`audit:end` markers; everything else in it is hand-written.
"""
import argparse
import collections
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

KIT_BASE = "928c3eb776a3d733d9b771f7dea27a6a79242ced"  # current pin (scripts/vendor-setup.sh)
KIT_TARGET = "9c586e3a6ee147841a75aed97a33dcc8f47a870f"  # gpui-kit v1.0.0
GPUI_TARGET_SHA = "531fd5df2f7fb9c6f8406f885c5254dfa5755ba9"  # crates published as GPUI 0.3.0
GPUI_TARGET_VERSION = "0.3.0"

# Okilum patches whose upstream PR merged after the 928c3eb7 pin. Each merge
# commit is checked to be an ancestor of v1.0.0 before the patch is reported as
# merged. 0001-0003 (#2945-#2947) landed before the pin and were dropped at #44.
MERGED_PRS = {
    "0004": (2948, "d2304b9063"),
    "0006": (2949, "48336016a3"),
    "0007": (2986, "d88fc05205"),
    "0021": (3365, "1269b7abc9"),
}
PRE_PIN_PRS = [(2945, "c3937a36db", "0001"), (2946, "65db562686", "0002"), (2947, "b0a1836b1e", "0003")]

# gpui-pre* package -> GPUI 0.3.0 crates that now hold its sources, tried in order.
GPUI_CRATES = {
    "gpui-pre": ["gpui"],
    "gpui-pre-apple": ["gpui_platform_apple"],
    "gpui-pre-linux": ["gpui_platform_linux"],
    "gpui-pre-macos": ["gpui_platform_macos"],
    "gpui-pre-windows": ["gpui_renderer_d3d11", "gpui_platform_windows"],
}
# Order of scripts/vendor-setup.sh.
GPUI_PACKAGES = ["gpui-pre-windows", "gpui-pre-apple", "gpui-pre-macos", "gpui-pre", "gpui-pre-linux"]

# API that Okilum code calls and that only our gpui-pre patches provide.
GPUI_API_PROBES = [
    ("gpui", "src/window.rs", r"fn set_ui_scale\b", "Window::set_ui_scale (0003-window-ui-scale)"),
    ("gpui", "src/interactive.rs", r"\bExternalData\b", "ExternalData payload (0002-external-data-drops)"),
    ("gpui", "src/interactive.rs", r"\bDataEntered\b", "FileDropEvent::DataEntered"),
    ("gpui", "src/interactive.rs", r"\bDataSubmit\b", "FileDropEvent::DataSubmit"),
    ("gpui_platform_linux", "src/linux/wayland/client.rs",
     r"keymap_state\s*\.as_ref\(\)\s*\.unwrap\(\)|keymap_state\.as_mut\(\)\.unwrap\(\)",
     "Wayland keyboard handler unwraps keymap_state (#3904 crash cause)"),
]

SUBSYSTEMS = [
    (r"/(input)/|/input\.rs", "input/editor"),
    (r"/highlighter/", "highlighter"),
    (r"/text/format/|/markdown", "markdown parsing"),
    (r"text_selection|text_boundary|/text/selection|window_selection", "selection"),
    (r"/text/", "text view (Read)"),
    (r"/menu/|popup", "menus"),
    (r"window_|title_bar|/root\.rs|/sheet\.rs|/dialog/|/shell/", "window chrome"),
    (r"notification|toast|tooltip", "overlays"),
    (r"scroll|/list", "lists/scrolling"),
    (r"/theme/", "theme"),
    (r"/button/", "buttons"),
]


def git(repo, *args, env=None, check=True, data=None):
    return subprocess.run(["git", "-C", str(repo), *args], env=env, check=check, input=data,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def ensure_commit(repo, sha):
    if git(repo, "cat-file", "-e", sha + "^{commit}", check=False).returncode:
        git(repo, "fetch", "--quiet", "origin", sha)


def index_env(path):
    return {**os.environ, "GIT_INDEX_FILE": str(path)}


def patch_paths(patch):
    paths = set()
    for line in patch.read_text(errors="replace").splitlines():
        m = re.match(r"^diff --git a/(\S+) b/(\S+)$", line)
        if m:
            paths.update({m.group(1), m.group(2)})
        m = re.match(r"^(?:---|\+\+\+) [ab]/(\S+)", line)
        if m:
            paths.add(m.group(1))
    return sorted(paths)


def first_error(stderr):
    for line in stderr.decode(errors="replace").splitlines():
        if line.startswith("error:"):
            return line[len("error: "):]
    return stderr.decode(errors="replace").strip().splitlines()[0] if stderr.strip() else ""


def blob(repo, tree, path):
    r = git(repo, "rev-parse", "--verify", "--quiet", f"{tree}:{path}", check=False)
    return r.stdout.decode().strip() or None


def subsystem(paths):
    for pattern, name in SUBSYSTEMS:
        if any(re.search(pattern, p) for p in paths):
            return name
    return "other"


def audit_kit(repo, root, work):
    for sha in (KIT_BASE, KIT_TARGET):
        ensure_commit(repo, sha)
    merged = {}
    for num, (pr, commit) in MERGED_PRS.items():
        ok = git(repo, "merge-base", "--is-ancestor", commit, KIT_TARGET, check=False).returncode == 0
        merged[num] = (pr, commit, ok)
    pre_pin = [(pr, c, num, git(repo, "merge-base", "--is-ancestor", c, KIT_BASE, check=False).returncode == 0)
               for pr, c, num in PRE_PIN_PRS]

    patches = sorted((root / "scripts/patches").glob("*.diff"))
    base_idx, target_idx, probe_idx = (work / n for n in ("base.idx", "target.idx", "probe.idx"))
    git(repo, "read-tree", KIT_BASE, env=index_env(base_idx))
    git(repo, "read-tree", KIT_TARGET, env=index_env(target_idx))
    git(repo, "read-tree", KIT_TARGET, env=index_env(probe_idx))  # pristine, only --check
    rows = []
    for patch in patches:
        git(repo, "apply", "--cached", str(patch), env=index_env(base_idx))  # the current stack must apply
        seq = git(repo, "apply", "--cached", str(patch), env=index_env(target_idx), check=False)
        rev = git(repo, "apply", "--cached", "--check", "-R", str(patch), env=index_env(probe_idx), check=False)
        alone = git(repo, "apply", "--cached", "--check", str(patch), env=index_env(probe_idx), check=False)
        rows.append({"patch": patch.name, "num": patch.name[:4], "paths": patch_paths(patch),
                     "seq_ok": seq.returncode == 0, "seq_error": first_error(seq.stderr) if seq.returncode else "",
                     "reverse_ok": rev.returncode == 0, "alone_ok": alone.returncode == 0,
                     "body": (root / "docs/upstream" / f"{patch.name[:4]}.md").exists()})
    ours = git(repo, "write-tree", env=index_env(base_idx)).stdout.decode().strip()

    renames = {}
    for line in git(repo, "diff", "-M", "--name-status", "--diff-filter=R", KIT_BASE, KIT_TARGET).stdout.decode().splitlines():
        _, old, new = line.split("\t")
        renames[old] = new
    files = {}
    changed = git(repo, "diff", "--no-renames", "--name-only", KIT_BASE, ours).stdout.decode().split()
    for path in changed:
        b, o = blob(repo, KIT_BASE, path), blob(repo, ours, path)
        tpath = path if blob(repo, KIT_TARGET, path) else renames.get(path, path)
        t = blob(repo, KIT_TARGET, tpath)
        info = {"target_path": tpath}
        if b is None and t is None:
            info["class"] = "local-only"
        elif o == t:
            info["class"] = "identical"
        elif b == t:
            info["class"] = "upstream-unchanged"
        elif t is None:
            info["class"] = "removed-upstream"
        elif o is None:
            info["class"] = "deleted-by-us"
        else:
            tmp = []
            for name, sha in (("ours", o), ("base", b), ("theirs", t)):
                f = work / f"m.{name}"
                f.write_bytes(git(repo, "cat-file", "blob", sha).stdout if sha else b"")
                tmp.append(str(f))
            r = subprocess.run(["git", "merge-file", "-p", "--quiet", *tmp], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            if r.returncode < 0 or r.returncode > 127:
                raise RuntimeError(f"merge-file failed for {path}")
            info["class"] = "clean-merge" if r.returncode == 0 else "conflict"
            info["conflicts"] = r.returncode
        files[path] = info

    for row in rows:
        own = [p for p in row["paths"] if p in files]
        classes = {files[p]["class"] for p in own}
        row["files"] = own
        row["subsystem"] = subsystem(own or row["paths"])
        m = merged.get(row["num"])
        if m and m[2]:
            row["fit"], row["status"] = f"merged upstream (PR #{m[0]}, `{m[1]}`)", "drop"
        elif row["reverse_ok"]:
            row["fit"], row["status"] = "already in v1.0.0 (reverse applies)", "drop"
        elif own and classes <= {"local-only"}:
            row["fit"] = "local-only files"
            row["status"] = "upstream-candidate" if row["body"] else "keep-local"
        elif "conflict" not in classes and "removed-upstream" not in classes:
            # Every file it touches merges without a conflict (or it applies as is).
            row["fit"] = "applies on v1.0.0" if row["seq_ok"] else "auto-merge"
            row["status"] = "upstream-candidate" if row["body"] else "keep-local"
        else:
            row["fit"] = "conflict"
            row["status"] = "upstream-candidate" if row["body"] else "rebase"
        row["file_classes"] = sorted(classes)
    return {"patches": rows, "files": files, "ours_tree": ours, "merged": merged, "pre_pin": pre_pin}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def fetch_crate(name, version, cache):
    url = f"https://static.crates.io/crates/{name}/{name}-{version}.crate"
    cached = sorted((Path.home() / ".cargo/registry/cache").glob(f"*/{name}-{version}.crate"))
    if cached:
        return cached[0].read_bytes(), url
    req = urllib.request.Request(url, headers={"User-Agent": "okilum-vendor-audit"})
    with urllib.request.urlopen(req, timeout=60) as response:
        return response.read(), url


def extract(data, dest, prefix):
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        for member in archive.getmembers():
            parts = Path(member.name).parts
            if not parts or parts[0] != prefix or ".." in parts:
                raise ValueError(f"unexpected archive path {member.name}")
            if member.isfile():
                target = dest.joinpath(*parts[1:])
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(archive.extractfile(member).read())
    return dest


def manifest_patches(root, package):
    spec = root / "scripts" / package
    manifest = json.loads((spec / "manifest.json").read_text())
    if "patches" in manifest:
        entries = [e["path"] for e in manifest["patches"]]
    else:
        entries = [manifest["patch"], manifest["external_data_drop"]["patch"]]
    return manifest, [(spec / e).resolve() for e in entries]


def apply_in(directory, patch, check):
    args = ["git", "apply", *(["--check"] if check else []), str(patch)]
    return subprocess.run(args, cwd=directory, stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def audit_gpui(root, work):
    rows, archives = [], {}
    new_dirs, old_dirs, plan = {}, {}, []
    for package in GPUI_PACKAGES:
        manifest, patches = manifest_patches(root, package)
        old_data, _ = fetch_crate(package, manifest["version"], work)
        if sha256(old_data) != manifest["archive_sha256"]:
            raise ValueError(f"{package}: archive checksum differs from manifest")
        old_dirs[package] = extract(old_data, work / "old" / package, f"{package}-{manifest['version']}")
        plan.append((package, patches))
        for crate in GPUI_CRATES[package]:
            if crate not in new_dirs:
                data, url = fetch_crate(crate, GPUI_TARGET_VERSION, work)
                d = extract(data, work / "new" / crate, f"{crate}-{GPUI_TARGET_VERSION}")
                vcs = json.loads((d / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
                if vcs != GPUI_TARGET_SHA:
                    raise ValueError(f"{crate} {GPUI_TARGET_VERSION} built from {vcs}, not {GPUI_TARGET_SHA}")
                new_dirs[crate] = d
                archives[crate] = sha256(data)
    probes = []
    for crate, path, pattern, label in GPUI_API_PROBES:
        f = new_dirs.get(crate, work / "none") / path
        found = bool(f.exists() and re.search(pattern, f.read_text(errors="replace")))
        probes.append({"label": label, "where": f"{crate}/{path}", "present": found})
    for package, patches in plan:
        old = old_dirs[package]
        for patch in patches:
            old_ok = apply_in(old, patch, check=False).returncode == 0
            target = None
            for crate in GPUI_CRATES[package]:
                if any((new_dirs[crate] / p).exists() for p in patch_paths(patch)):
                    target = crate
                    break
            target = target or GPUI_CRATES[package][-1]
            created = set(re.findall(r"^--- /dev/null\n\+\+\+ b/(\S+)", patch.read_text(), re.M))
            missing = [p for p in patch_paths(patch) if p not in created and not (new_dirs[target] / p).exists()]
            r = apply_in(new_dirs[target], patch, check=False)
            rows.append({"package": package, "patch": f"{package}/{patch.name}", "old_ok": old_ok, "crate": target,
                         "ok": r.returncode == 0, "error": first_error(r.stderr) if r.returncode else "",
                         "missing": missing})
    return {"patches": rows, "archives": archives, "probes": probes}


def render(kit, gpui, root):
    out = []
    P = kit["patches"]
    status = collections.Counter(r["status"] for r in P)
    fit = collections.Counter(r["fit"].split(" (")[0] for r in P)
    fclass = collections.Counter(f["class"] for f in kit["files"].values())
    out.append(f"Generated by `scripts/gpui-kit-1.0-audit.py`: {len(P)} `scripts/patches/*.diff` on `{KIT_BASE[:8]}` → "
               f"v1.0.0 `{KIT_TARGET[:8]}`; GPUI `gpui-pre*` 0.3.3 → GPUI {GPUI_TARGET_VERSION} `{GPUI_TARGET_SHA[:8]}`.\n")
    out.append("### Kit summary\n")
    out.append("| Measure | Count |\n|---|---|")
    for k, v in sorted(status.items()):
        out.append(f"| status `{k}` | {v} |")
    for k, v in sorted(fit.items()):
        out.append(f"| fit: {k} | {v} |")
    out.append(f"| files changed by the whole stack | {len(kit['files'])} |")
    for k, v in sorted(fclass.items()):
        out.append(f"| file 3-way: {k} | {v} |")
    out.append("")
    out.append("### Upstream PRs\n")
    out.append("| PR | Merge commit | Okilum patch | Contained in |\n|---|---|---|---|")
    for pr, c, num, ok in kit["pre_pin"]:
        out.append(f"| [#{pr}](https://github.com/longbridge/gpui-kit/pull/{pr}) | `{c}` | {num} (dropped at #44) | "
                   f"{'pin `928c3eb7`' if ok else '**not in pin**'} |")
    for num, (pr, c, ok) in sorted(kit["merged"].items()):
        out.append(f"| [#{pr}](https://github.com/longbridge/gpui-kit/pull/{pr}) | `{c}` | {num} | "
                   f"{'v1.0.0, not the pin' if ok else '**not in v1.0.0**'} |")
    out.append("")
    out.append("### Conflicting files by subsystem\n")
    by_sub = collections.defaultdict(list)
    for path, f in sorted(kit["files"].items()):
        if f["class"] == "conflict":
            by_sub[subsystem([path])].append(f"`{path}` ({f['conflicts']})")
    out.append("| Subsystem | Files (conflict hunks) |\n|---|---|")
    for sub in sorted(by_sub):
        out.append(f"| {sub} ({len(by_sub[sub])}) | {', '.join(by_sub[sub])} |")
    out.append("")
    out.append("### Files that need no merge\n")
    out.append("| Class | Files |\n|---|---|")
    for cls in ("local-only", "upstream-unchanged", "identical", "clean-merge", "removed-upstream", "deleted-by-us"):
        names = [f"`{p}`" + (f" → `{f['target_path']}`" if f["target_path"] != p else "")
                 for p, f in sorted(kit["files"].items()) if f["class"] == cls]
        if names:
            out.append(f"| {cls} ({len(names)}) | {', '.join(names)} |")
    out.append("")
    out.append("### Every Kit patch\n")
    out.append("`Alone` = the diff applies as is to pristine v1.0.0. `Seq` = it applies as is, in order, on v1.0.0 (failed ones skipped, so a failure cascades to "
               "later patches on the same lines). `Files` = 3-way classes of the stack's final versions of the files the "
               "patch touches (base `928c3eb7`, ours = whole stack, theirs = v1.0.0). `Fit` follows `Files`, not `Seq`.\n")
    out.append("| Patch | Subsystem | Alone | Seq | Files | Fit | Status |\n|---|---|---|---|---|---|---|")
    for r in P:
        body = f" ([body]({r['num']}.md))" if r["body"] else ""
        out.append(f"| `{r['patch']}`{body} | {r['subsystem']} | {'yes' if r['alone_ok'] else 'no'} | "
                   f"{'yes' if r['seq_ok'] else 'no'} | "
                   f"{', '.join(r['file_classes']) or '—'} | {r['fit']} | `{r['status']}` |")
    out.append("")
    G = gpui["patches"]
    out.append("### GPUI core and platform patches\n")
    ok = sum(r["ok"] for r in G)
    out.append(f"{ok} of {len(G)} apply to the GPUI {GPUI_TARGET_VERSION} crates without edits; {len(G) - ok} do not. "
               "Each is applied in manifest order, a failed one skipped.\n")
    out.append("| Patch | 0.3.3 | GPUI 0.3.0 crate | 0.3.0 | Reason |\n|---|---|---|---|---|")
    for r in G:
        reason = r["error"]
        if r["missing"]:
            reason = "missing in 0.3.0: " + ", ".join(f"`{m}`" for m in r["missing"]) + (f"; {reason}" if reason else "")
        out.append(f"| `{r['patch']}` | {'yes' if r['old_ok'] else 'no'} | `{r['crate']}` | "
                   f"{'applies' if r['ok'] else '**fails**'} | {reason.replace('|', '/') or '—'} |")
    out.append("")
    out.append("| API in GPUI 0.3.0 | Where | Present |\n|---|---|---|")
    for p in gpui["probes"]:
        out.append(f"| {p['label']} | `{p['where']}` | {'yes' if p['present'] else 'no'} |")
    out.append("")
    out.append("| GPUI 0.3.0 archive | sha256 |\n|---|---|")
    for crate, digest in sorted(gpui["archives"].items()):
        out.append(f"| `{crate}-{GPUI_TARGET_VERSION}.crate` | `{digest}` |")
    return "\n".join(out) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--repo", type=Path, help="gpui-kit clone (default vendor/gpui-component)")
    parser.add_argument("--json", type=Path, help="also write raw results here")
    parser.add_argument("--write-doc", type=Path, help="replace the generated section of this document")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    repo = args.repo or root / "vendor/gpui-component"
    with tempfile.TemporaryDirectory(prefix="gpui-kit-audit-") as tmp:
        work = Path(tmp)
        kit = audit_kit(repo, root, work)
        gpui = audit_gpui(root, work)
    text = render(kit, gpui, root)
    if args.json:
        args.json.write_text(json.dumps({"kit": kit, "gpui": gpui}, indent=1, default=str))
    if args.write_doc:
        doc = args.write_doc.read_text()
        begin, end = "<!-- audit:begin -->\n", "<!-- audit:end -->"
        if begin not in doc or end not in doc:
            sys.exit(f"{args.write_doc}: audit markers missing")
        head, rest = doc.split(begin, 1)
        args.write_doc.write_text(head + begin + text + end + rest.split(end, 1)[1])
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
