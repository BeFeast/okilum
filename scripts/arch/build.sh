#!/usr/bin/env bash
set -euo pipefail
: "${OKILUM_BUILD_VERSION:?}"
[[ $OKILUM_BUILD_VERSION =~ ^[1-9][0-9]*$ ]]
export OKILUM_SOURCE="$PWD"
export OKILUM_RELEASE_VERSION="0.1.$OKILUM_BUILD_VERSION"
export OKILUM_SOURCE_COMMIT="$(git rev-parse HEAD)"
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_INCREMENTAL=0
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
export RUSTFLAGS='-C link-arg=-fuse-ld=mold'
if ! command -v rustup >/dev/null; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
fi
rustc --version
source scripts/ci/release-cache.sh
case "${1:-okilum}" in
  okilum)
    mkdir -p dist/arch
    cp scripts/arch/PKGBUILD dist/arch/PKGBUILD
    cp scripts/arch/okilum.install dist/arch/okilum.install
    cd dist/arch
    ;;
  okilum-pdf)
    : "${OKILUM_PDF_VERSION:?}"
    [[ $OKILUM_PDF_VERSION =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]
    export OKILUM_RELEASE_VERSION="$OKILUM_PDF_VERSION"
    mkdir -p dist/pdf-arch
    cp scripts/arch/PKGBUILD.pdf dist/pdf-arch/PKGBUILD
    cd dist/pdf-arch
    ;;
  *) echo "Unknown Arch application: $1" >&2; exit 2 ;;
esac
sed -i "s/^pkgver=.*/pkgver=$OKILUM_RELEASE_VERSION/" PKGBUILD
makepkg --cleanbuild --noconfirm

release_cache_stats
