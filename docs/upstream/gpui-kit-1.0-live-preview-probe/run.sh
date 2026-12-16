#!/usr/bin/env bash
# Live Preview contract probe on GPUI Kit v1.0.0 + GPUI 0.3.0 (#3939).
#
# Run from the repository root, in a build slot only:
#   okilum-slot run --label lp-probe --source-dir "$PWD" -- \
#     bash docs/upstream/gpui-kit-1.0-live-preview-probe/run.sh
#
# It clones pristine Kit v1.0.0 into a temporary directory, adds
# lp_contract.rs as crates/kit/tests/lp_contract.rs and runs it with the Kit's
# own lock file. Okilum's Cargo files and vendor tree are not touched.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
KIT_REV=9c586e3a6ee147841a75aed97a33dcc8f47a870f
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
git init --quiet "$WORK/kit"
git -C "$WORK/kit" fetch --quiet --depth 1 https://github.com/longbridge/gpui-kit "$KIT_REV"
git -C "$WORK/kit" checkout --quiet FETCH_HEAD
test "$(git -C "$WORK/kit" rev-parse HEAD)" = "$KIT_REV"
cp "$HERE/lp_contract.rs" "$WORK/kit/crates/kit/tests/lp_contract.rs"
# Kit has no toolchain file; outside the repository rustup would pick the
# host default. Use Okilum's pin (gpui-macros 0.3.0 needs a recent stable).
RUSTUP_TOOLCHAIN="$(sed -n 's/^channel = "\(.*\)"/\1/p' "$HERE/../../../rust-toolchain.toml")"
export RUSTUP_TOOLCHAIN
# Own target subdirectory: the Kit workspace must not reuse Okilum's artifacts.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$WORK/target}/gpui-kit-1.0-probe"
cd "$WORK/kit"
cargo test --locked -p gpui-kit --features test-support --test lp_contract -- --nocapture --test-threads 1
