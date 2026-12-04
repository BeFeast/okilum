"""Compare the macOS Reader's HEIF asset frames to the existing FFmpeg references."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

import imageio_ffmpeg
import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parents[2]
REFERENCE = runpy.run_path(str(ROOT / "scripts/appimage/heif-reference.py"))
HEIF = REFERENCE["hb"]
SAMPLE_IMAGES = ROOT / "crates/okilum-core/tests/fixtures/viewers/images"
PUBLIC_FIXTURES = ("nokia-C013.heic", "nokia-MIAF007.heic", "clap_cropped.heic")
# Keep known-good fixtures from silently moving into the unsupported column.
REQUIRED_PREVIEWS = {*PUBLIC_FIXTURES, "primary-second.heic", "still.heic"}
MALFORMED = "Broken.heic"
UNREADABLE = "This image couldn’t be read."
# Allow small chroma upsampling differences at edges, with exact dimensions.
NEAR_SHARE = 0.995


def command_text(*command):
    return subprocess.check_output(command, text=True).strip()


def prepare(corpus):
    entries = {entry["name"]: entry for entry in
               json.loads(REFERENCE["DEFAULT_FIXTURES"].read_text())}
    sources = {name: REFERENCE["fetch"](entries[name], corpus) for name in PUBLIC_FIXTURES}
    for name in ("primary-second.heic", "still.heic"):
        sources[name] = (SAMPLE_IMAGES / name).read_bytes()
        (corpus / name).write_bytes(sources[name])
    # Match the malformed input in acceptance/heif-transformed-primary.yaml.
    # It passes the ftyp check and has no decodable image items.
    (corpus / MALFORMED).write_bytes(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic")
    (corpus / "fixtures.json").write_text(json.dumps([*sources, MALFORMED]))
    return sources


def compare(actual, expected):
    return REFERENCE["compare"](actual, expected, near_share=NEAR_SHARE)


def check(corpus, sources):
    subprocess.run([
        "cargo", "test", "--locked", "-p", "okilum-shell",
        "reader_files::sips_reference::production_sips_pixels",
        "--", "--exact", "--ignored", "--nocapture",
    ], cwd=ROOT, check=True, env={**os.environ, "OKILUM_SIPS_CORPUS": str(corpus)})

    report = {
        "macos": command_text("sw_vers").splitlines(),
        "sips": command_text("/usr/bin/sips", "--version"),
        "ffmpeg": command_text("ffmpeg", "-version").splitlines()[0],
        "thresholds": {
            "dimensions": "exact",
            "rgb_mean_absolute_delta_max": REFERENCE["MEAN_LIMIT"],
            "rgb_near_delta": REFERENCE["NEAR_LEVELS"],
            "rgb_near_share_min": NEAR_SHARE,
            "alpha_max_absolute_delta_max": REFERENCE["ALPHA_LIMIT"],
        },
        "fixtures": [],
    }
    failed = False
    for name, source in sources.items():
        h = HEIF.Heif(source)
        expected = REFERENCE["reference"](h)
        row = {
            "fixture": name,
            "sha256": hashlib.sha256(source).hexdigest(),
            "primary_item": h.primary,
            "transforms": [kind for kind, _ in HEIF.transforms(h, h.primary)],
            "reference_size": [expected.shape[1], expected.shape[0]],
        }
        png = (corpus / name).with_suffix(".png")
        error = (corpus / name).with_suffix(".error")
        if error.is_file():
            row.update(status="unsupported", reader_error=error.read_text())
            failed |= png.exists() or row["reader_error"] != UNREADABLE or name in REQUIRED_PREVIEWS
        else:
            with Image.open(png) as preview:
                actual = np.asarray(preview.convert("RGBA"))
            if expected.shape[2] == 3 and (actual[:, :, 3] == 255).all():
                actual = actual[:, :, :3]
            result = compare(actual, expected)
            wrong = compare(actual, expected[:, ::-1])
            row.update(status="supported" if result["verdict"] == "PASS" else "wrong-pixels",
                       preview_size=[actual.shape[1], actual.shape[0]], comparison=result,
                       mirrored_reference_control=wrong)
            failed |= result["verdict"] != "PASS" or wrong["verdict"] != "FAIL"
        controls = {
            f"{kind}#{index}": compare(expected, REFERENCE["reference"](h, (index, kind)))
            for index, kind in REFERENCE["perturbations"](h)
        }
        if name == "primary-second.heic":
            controls["first-item"] = compare(expected, REFERENCE["render"](h, h.order[0]))
        row["reference_controls"] = controls
        failed |= any(control["verdict"] != "FAIL" for control in controls.values())
        report["fixtures"].append(row)
    error = (corpus / MALFORMED).with_suffix(".error")
    message = error.read_text() if error.is_file() else None
    failed |= message != UNREADABLE or (corpus / MALFORMED).with_suffix(".png").exists()
    report["fixtures"].append({"fixture": MALFORMED, "status": "malformed", "reader_error": message})
    report["verdict"] = "FAIL" if failed else "PASS"
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="okilum-sips-reference-") as directory:
        work = Path(directory)
        (work / "ffmpeg").symlink_to(imageio_ffmpeg.get_ffmpeg_exe())
        os.environ["PATH"] = f"{work}{os.pathsep}{os.environ['PATH']}"
        corpus = work / "corpus"
        corpus.mkdir()
        report = check(corpus, prepare(corpus))
        output = json.dumps(report, indent=2, ensure_ascii=False) + "\n"
        args.json.write_text(output, encoding="utf-8")
        print(output, end="")
    return int(report["verdict"] != "PASS")


if __name__ == "__main__":
    sys.exit(main())
