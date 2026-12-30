#!/usr/bin/env bash
# Check that the proposed GPUI 0.3.0 core patches (#3938) apply to the exact
# published crates. Nothing here touches the build: the diffs live in
# docs/upstream/gpui-0.3.0-proposed-diffs/ until each one is approved.
#
# For every crate in the series it downloads the crates.io archive (or takes
# it from the local Cargo cache), checks its sha256 and that it was built from
# zed-industries/gpui 531fd5df, then applies that crate's diffs in series
# order: `git apply --check`, then `git apply`, so each diff is checked on top
# of the ones before it. The scratch directory is removed on exit.
#
# Usage: scripts/gpui-0.3.0-proposal-check.sh
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
dir="$root/docs/upstream/gpui-0.3.0-proposed-diffs"
version=0.3.0
source_sha=531fd5df2f7fb9c6f8406f885c5254dfa5755ba9

declare -A archive_sha=(
  [gpui]=92c8921628e3982138048a3f759d156040a440ca299c99977a8472e4c311035c
  [gpui_platform_apple]=40c66e5c761edd470af0006b280667165bc660767e4baf1f426eed6315ee7c52
  [gpui_platform_linux]=661f1ddbc3dd778f083f4bdffc931dfc13ad02c6d4c1b6b434c4b85dbcf12f51
  [gpui_platform_macos]=c824aeadb7d718d6407c7cb61912844a89e948085419446b641af737657d3afd
  [gpui_platform_windows]=95287a8a84146797f782a341fabb59650cb433cb24c5b02711406c3a5b30b700
  [gpui_renderer_d3d11]=45d177a9bb51b2ce8ec40209b89bee463d9571e4cb6844546ee8455512e07447
)

scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

fetch() {
  local crate=$1 archive="$scratch/$1-$version.crate" cached
  cached=$(find "$HOME/.cargo/registry/cache" -name "$crate-$version.crate" -print -quit 2>/dev/null || true)
  if [[ -n "$cached" ]]; then
    cp "$cached" "$archive"
  else
    curl -fsSL -A "okilum-vendor-check" -o "$archive" \
      "https://static.crates.io/crates/$crate/$crate-$version.crate"
  fi
  echo "${archive_sha[$crate]}  $archive" | sha256sum -c --quiet -
  tar -xzf "$archive" -C "$scratch"
  grep -q "\"sha1\": \"$source_sha\"" "$scratch/$crate-$version/.cargo_vcs_info.json" || {
    echo "$crate $version was not built from $source_sha" >&2
    return 1
  }
}

fail=0
count=0
declare -A fetched=()
while read -r crate path sha replaces; do
  [[ -z "$crate" || "$crate" == \#* ]] && continue
  if [[ -z "${fetched[$crate]:-}" ]]; then
    fetch "$crate"
    fetched[$crate]=1
  fi
  diff="$dir/$path"
  if ! echo "$sha  $diff" | sha256sum -c --quiet - 2>/dev/null; then
    echo "FAIL $path: sha256 differs from series" >&2
    fail=1
    continue
  fi
  if (cd "$scratch/$crate-$version" && git apply --check "$diff" && git apply "$diff"); then
    echo "ok   $path (replaces $replaces)"
    count=$((count + 1))
  else
    echo "FAIL $path does not apply on $crate $version" >&2
    fail=1
  fi
done < "$dir/series"

if [[ $fail -ne 0 ]]; then
  echo "proposal check failed" >&2
  exit 1
fi
echo "all $count proposed diffs apply to GPUI $version ($source_sha)"
