#!/usr/bin/env bash
# Build and stage the separately invoked Linux video decoder and corresponding source.
set -euo pipefail
script=$(realpath "${BASH_SOURCE[0]}")
appdir=$(realpath -m "${1:?AppDir destination required}")
version=8.1.4
archive="ffmpeg-$version.tar.xz"
url="https://ffmpeg.org/releases/$archive"
digest=8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
jobs=${CARGO_BUILD_JOBS:-2}

# The hosted build already uses this baseline. Keep it for local AppImages too.
# shellcheck disable=SC1091
if [[ $(. /etc/os-release; echo "$ID:$VERSION_ID") != ubuntu:22.04 ]]; then
    image=okilum-ffmpeg-builder:ubuntu-22.04
    docker build --tag "$image" - <<'DOCKERFILE'
FROM ubuntu:22.04
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential ca-certificates curl libva-dev nasm pkg-config xz-utils && rm -rf /var/lib/apt/lists/*
DOCKERFILE
    mkdir -p "$appdir"
    source_mount=()
    source_arg=()
    if [[ -n ${2:-} ]]; then
        source_mount=(--volume "$(realpath "$2"):/source/$archive:ro")
        source_arg=("/source/$archive")
    fi
    docker run --rm --user "$(id -u):$(id -g)" --cpus "$jobs" \
        --volume "$script:/build-ffmpeg.sh:ro" --volume "$appdir:/appdir" \
        --env "CARGO_BUILD_JOBS=$jobs" "${source_mount[@]}" "$image" \
        bash /build-ffmpeg.sh /appdir "${source_arg[@]}"
    exit
fi

# FFmpeg's x86 assembly makes HEVC decode about 3x faster; without it 4K and
# 1080p60 camera clips decode slower than real time (#3583).
command -v nasm >/dev/null || { echo 'build-ffmpeg.sh: nasm is required' >&2; exit 1; }
pkg-config --exists libva libva-drm || { echo 'build-ffmpeg.sh: pkg-config and libva-dev are required' >&2; exit 1; }
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
if [[ -n ${2:-} ]]; then
    cp -- "$2" "$scratch/$archive"
else
    curl --fail --silent --show-error --location --retry 3 --retry-all-errors --max-time 120 "$url" -o "$scratch/$archive"
fi
cd "$scratch"
printf '%s  %s\n' "$digest" "$archive" | sha256sum --check
tar -xJf "$archive"
cd "ffmpeg-$version"

# Link FFmpeg's own libraries into its CLI. Disable host codec autodetection
# and keep only the input, conversion and output paths used by the player.
options=(
    --disable-gpl --disable-version3 --disable-nonfree
    --disable-autodetect --disable-network --disable-doc --disable-debug
    --disable-shared --enable-static --enable-small --enable-x86asm
    --disable-avdevice --disable-ffplay --disable-ffprobe --disable-everything
    --enable-demuxer=mov,avi,matroska
    --enable-decoder=h264,hevc,mpeg4,vp8,vp9,aac,opus,vorbis,pcm_s16le
    --enable-parser=h264,hevc,mpeg4video,vp8,vp9,aac,opus,vorbis
    --enable-protocol=file,pipe
    --enable-filter=fps,scale,setsar,pad,aresample,transpose,hflip,vflip,rotate
    --enable-encoder=rawvideo,pcm_f32le
    --enable-muxer=rawvideo,pcm_f32le
)
# A second executable decodes on the GPU (#4128). It needs the system's libva,
# which not every desktop has, so the main decoder must not link to it.
mkdir vaapi
(
    cd vaapi
    ../configure "${options[@]}" --enable-vaapi \
        --enable-hwaccel=h264_vaapi,hevc_vaapi,vp8_vaapi,vp9_vaapi \
        --enable-filter=scale_vaapi,hwdownload,format
    make -j "$jobs" ffmpeg
    strip --strip-unneeded ffmpeg
)
./configure "${options[@]}"
make -j "$jobs" ffmpeg
strip --strip-unneeded ffmpeg
license=$(./ffmpeg -hide_banner -L)
if [[ $license != *'GNU Lesser General Public'* || $license != *'version 2.1 of the License'* ]]; then
    printf 'Expected an LGPL 2.1-or-later FFmpeg build:\n%s\n' "$license" >&2
    exit 1
fi

notice="$appdir/usr/share/licenses/ffmpeg"
decoder="$appdir/usr/libexec/okilum/ffmpeg"
mkdir -p "$notice"
install -m755 -D ffmpeg "$decoder"
install -m755 -D vaapi/ffmpeg "$decoder-vaapi"
install -m644 COPYING.LGPLv2.1 LICENSE.md "$scratch/$archive" "$script" "$notice/"
cat > "$notice/README.txt" <<EOF
Okilum invokes FFmpeg $version as a separate program.
The packaged FFmpeg is licensed under LGPL 2.1 or later.
The original source archive accompanies this executable and is unmodified.
Source: $url
Source SHA-256: $digest

To rebuild into a fresh AppDir on Ubuntu 22.04 with build-essential, libva-dev, nasm, pkg-config and xz-utils installed:
  bash build-ffmpeg.sh /path/to/AppDir $archive

The executable is in usr/libexec/okilum/ffmpeg. The same source built with
VA-API is in usr/libexec/okilum/ffmpeg-vaapi; it loads the system's libva.
Its FFmpeg libraries are statically linked into the FFmpeg CLI.
Okilum does not link to those libraries.
EOF
{
    printf '%s\n' 'Build base: Ubuntu 22.04 x86_64'
    cc --version
    ./ffmpeg -version
    ./ffmpeg -hide_banner -buildconf
    printf '\n%s\n' "$license"
    printf '%s  ffmpeg\n' "$(sha256sum ffmpeg | cut -d ' ' -f 1)"
    ./vaapi/ffmpeg -hide_banner -buildconf
    printf '%s  ffmpeg-vaapi\n' "$(sha256sum vaapi/ffmpeg | cut -d ' ' -f 1)"
} > "$notice/build-info.txt" 2>&1
