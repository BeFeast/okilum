#!/usr/bin/env bash
# Unsigned exact-source QA artifact. No feed, signing or installation side effects.
#
# OKILUM_LOCAL_DEV=1 is for scripts/dev/okilum-dev-linux.sh only: a dev AppImage
# for the machine that builds it. It takes OKILUM_BUILD_VERSION from the caller,
# skips the Ubuntu 22.04 base check, linuxdeploy stripping (its bundled strip
# rejects newer distribution libraries) and the CI provenance record, and may use
# OKILUM_CARGO_PROFILE. The result is never a release or beta artifact.
set -euo pipefail
app=${1:-okilum}
case "$app" in
    okilum) distribution=appimage; artifact=Okilum-x86_64.AppImage ;;
    okilum-pdf) distribution=pdf-appimage; artifact=Okilum-PDF-x86_64.AppImage ;;
    *) echo "Unknown AppImage application: $app" >&2; exit 2 ;;
esac
work_dir="dist/$distribution"
local_dev=${OKILUM_LOCAL_DEV:-0}
qa_dir=${OKILUM_APPIMAGE_QA_DIR:-}
if [[ -n $qa_dir ]]; then
    # scripts/verify streams a working tree into the build slot without .git.
    # This unsigned QA image has no CI provenance or fixture trust.
    [[ $app == okilum && ${BUILD_SLOT_PROJECT:-} == okilum && $qa_dir == dist/verify-* &&
        $(dirname "$qa_dir") == dist && -d $qa_dir ]]
    work_dir=$qa_dir
    source_sha=${OKILUM_SOURCE_COMMIT:?}
    [[ $source_sha =~ ^[0-9a-f]{40}$ ]]
    local_dev=1
    cargo_profile=release
    export OKILUM_BUILD_VERSION=1
elif [[ $local_dev == 1 ]]; then
    : "${OKILUM_BUILD_VERSION:?OKILUM_LOCAL_DEV=1 needs OKILUM_BUILD_VERSION}"
    [[ $OKILUM_BUILD_VERSION =~ ^[1-9][0-9]*$ ]] || { echo 'OKILUM_BUILD_VERSION must be a number' >&2; exit 2; }
    # SOURCE_SHA must describe the bytes: committed, unmodified tracked files only.
    git diff --quiet HEAD -- || { echo 'Local dev build needs a clean checkout' >&2; exit 1; }
    source_sha=$(git rev-parse HEAD)
    cargo_profile=${OKILUM_CARGO_PROFILE:-release}
    rm -rf "$work_dir/AppDir" "$work_dir/$artifact"
else
    : "${GITHUB_SHA:?}"
    test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
    test "$(. /etc/os-release; echo "$VERSION_ID")" = 22.04
    source_sha=$GITHUB_SHA
    cargo_profile=release
    export OKILUM_BUILD_VERSION="$((5000 + GITHUB_RUN_NUMBER))"
fi
if [[ $local_dev == 1 ]]; then
    # Never enable the PR acceptance harness for local or streamed QA builds.
    unset GITHUB_REF_NAME
    export NO_STRIP=1
    # check-elf.py needs the DT_RELACOUNT written by GNU bfd.
    export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=-fuse-ld=bfd"
fi
export CC=/usr/bin/cc
export OKILUM_SOURCE_COMMIT="$source_sha"
export OKILUM_RELEASE_VERSION="0.1.$OKILUM_BUILD_VERSION"
scripts/vendor-setup.sh
scripts/vendor-setup.sh --verify
python3 scripts/brand-assets.py verify
# Only PR artifacts expose an explicit local-fixture QA entry. Main/release
# artifacts cannot accept fixture trust, even with the QA CLI arguments.
# forgejo-linux-pr/hourly-<sha> is the write-once beta producer ref: production.
build_features=()
if [[ -n $qa_dir ]]; then
    build_features=(--features on-call-ui-harness)
elif [[ "${GITHUB_REF_NAME:-}" == forgejo-linux-pr/* && "${GITHUB_REF_NAME}" != forgejo-linux-pr/hourly-* ]]; then
    build_features=(--features appimage-acceptance-harness)
fi
if [[ $app == okilum-pdf ]]; then
    cargo build --profile "$cargo_profile" --locked -p okilum-pdf-app --bin okilum-pdf
else
    cargo build --profile "$cargo_profile" --locked -p okilum-shell -p okilum-sync-controller --bin okilum --bin okilum-sync-launch ${build_features[@]+"${build_features[@]}"}
fi
# Cargo names the dev profile's directory "debug"; others use the profile name.
profile_dir=$cargo_profile
[[ $cargo_profile != dev ]] || profile_dir=debug
binary="$(realpath -m "${CARGO_TARGET_DIR:-target}")/$profile_dir/$app"
launch_binary="$(realpath -m "${CARGO_TARGET_DIR:-target}")/$profile_dir/okilum-sync-launch"
mkdir -p "$work_dir/evidence"
python3 scripts/appimage/check-elf.py "$binary" \
    2>&1 | tee "$work_dir/evidence/elf-before-deploy.log"
"$binary" --help
mkdir -p "$work_dir/tools"
cd "$work_dir"
# URLs may move, but a changed tool/runtime fails closed against these byte pins.
# A pinned copy from an earlier local build is reused; CI always starts empty.
fetch() {
    if ! echo "$3  tools/$1" | sha256sum -c --status - 2>/dev/null; then
        rm -f "tools/$1"
        python3 ../../scripts/pinned_download.py --url "$2" --sha256 "$3" \
            --fallback "$4" --destination "tools/$1"
    fi
    echo "$3  tools/$1" | sha256sum -c -
    chmod +x "tools/$1"
}
fetch linuxdeploy https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-x86_64.AppImage c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d https://api.github.com/repos/linuxdeploy/linuxdeploy/releases/assets/313839329
# Upstream release 1.9.1 publishes this SHA256 in its release asset digest:
# https://github.com/AppImage/appimagetool/releases/expanded_assets/1.9.1
fetch appimagetool https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 https://api.github.com/repos/AppImage/appimagetool/releases/assets/324406736
# A content-only extraction cache in the upstream runtime collides across users.
bash ../../scripts/appimage/build-runtime.sh tools/runtime
# Prove the pinned runtime needs no host libfuse (or any other shared library).
# Positive control: the same inspection must detect the system shell's loader.
readelf -lW /bin/sh > evidence/runtime-positive-control.log
grep -q INTERP evidence/runtime-positive-control.log
{ readelf -lW tools/runtime; readelf -dW tools/runtime; } > evidence/runtime-elf.log
cat evidence/runtime-elf.log
if grep -Eq 'INTERP|\(NEEDED\)' evidence/runtime-elf.log; then
    echo 'Pinned AppImage runtime unexpectedly requires dynamic loading' >&2
    exit 1
fi
echo 'APPIMAGE_STATIC_RUNTIME_PASS (dynamic shell positive control passed)'
# Extraction mode avoids any FUSE requirement on the build runner.
export APPIMAGE_EXTRACT_AND_RUN=1
if [[ $app == okilum-pdf ]]; then
    rm -rf AppDir
    ./tools/linuxdeploy --appdir AppDir --executable "$binary" \
        --desktop-file ../../scripts/pdf-app/com.befeast.okilum.pdf.desktop \
        --icon-file ../../crates/okilum-shell/assets/brand/app-icon-light.svg \
        --icon-filename okilum-pdf
    rm -f AppDir/AppRun
    install -m755 ../../scripts/pdf-app/AppRun AppDir/AppRun
    (cd ../.. && bash scripts/pdf-app/stage-linux.sh "$work_dir/AppDir")
    python3 ../../scripts/appimage/check-elf.py AppDir/usr/bin/okilum-pdf
    printf '%s\n' "$source_sha" > AppDir/SOURCE_SHA
    ARCH=x86_64 ./tools/appimagetool --runtime-file tools/runtime AppDir "$artifact"
    sha256sum "$artifact" > SHA256SUMS
    exit 0
fi
./tools/linuxdeploy --appdir AppDir --executable "$binary" \
    --executable "$launch_binary" \
    --executable /usr/bin/gpgv \
    --executable /usr/bin/heif-convert \
    --executable /usr/bin/prlimit \
    --library "$(pkg-config --variable=libdir alsa)/libasound.so.2" \
    --desktop-file ../../scripts/arch/okilum.desktop \
    --icon-file ../../crates/okilum-shell/assets/brand/app-icon-light.svg \
    --icon-filename okilum
# linuxdeploy excludes ALSA by default. The audio viewer links it at startup,
# so force the loader library into the image; device configuration stays native.
test -e AppDir/usr/lib/libasound.so.2
# Ubuntu 22.04 libheif has a built-in HEVC decoder (no host plugin discovery).
# Keep its CLI and codec libraries together, including on hosts without libheif.
test -e AppDir/usr/lib/libheif.so.1
test -e AppDir/usr/lib/libde265.so.0
python3 ../../scripts/appimage/heic-control.py AppDir
# A newer host's PipeWire/Pulse plugin may require newer ALSA symbols and a
# different plugin directory. Prefer its matching host loader when available.
rm -f AppDir/AppRun
install -m755 ../../scripts/appimage/apprun.sh AppDir/AppRun
if [[ $local_dev != 1 ]]; then
    install -Dm644 /usr/share/doc/libasound2/copyright AppDir/usr/share/licenses/alsa-lib/copyright
    # Keep distribution copyright/source references and complete GPL/LGPL terms
    # beside the separately executed decoder and its dynamically linked codecs.
    test -s /usr/share/doc/libheif1/copyright
    test -s /usr/share/doc/libde265-0/copyright
    for notice in /usr/share/doc/libheif*/copyright /usr/share/doc/libde265*/copyright \
        /usr/share/doc/libx265*/copyright /usr/share/doc/libaom*/copyright \
        /usr/share/doc/libdav1d*/copyright /usr/share/doc/libjpeg*/copyright \
        /usr/share/doc/libpng*/copyright /usr/share/doc/util-linux/copyright \
        /usr/share/doc/libsmartcols*/copyright; do
        [[ -f $notice ]] || continue
        package=$(basename "$(dirname "$notice")")
        install -Dm644 "$notice" "AppDir/usr/share/licenses/heif/$package/copyright"
    done
    for license in GPL-2 GPL-3 LGPL-2 LGPL-2.1 LGPL-3; do
        install -Dm644 "/usr/share/common-licenses/$license" "AppDir/usr/share/licenses/heif/$license"
    done
fi
python3 ../../scripts/appimage/check-elf.py AppDir/usr/bin/okilum \
    2>&1 | tee evidence/elf-after-deploy.log
install -Dm644 ../../LICENSE AppDir/usr/share/licenses/okilum/LICENSE
install -Dm644 ../../THIRD_PARTY_NOTICES.md AppDir/usr/share/licenses/okilum/THIRD_PARTY_NOTICES.md
# Stage the separately invoked LGPL decoder after linuxdeploy. Its only shared
# dependencies are system libraries from the Ubuntu 22.04 build baseline.
bash ../../scripts/appimage/build-ffmpeg.sh AppDir
python3 ../../scripts/pdfium-setup.py linux-x64 AppDir/usr/lib AppDir/usr/share/licenses/okilum/PDFium
printf '%s\n' "$source_sha" > AppDir/SOURCE_SHA
# Stage after linuxdeploy stripping so the checksum-pinned Go ELF stays exact.
# An explicit local archive supports offline fixture/build inputs with the same pins.
syncthing_bundle_args=(--appdir AppDir)
if [[ -n "${OKILUM_SYNCTHING_ARCHIVE:-}" ]]; then
    syncthing_bundle_args+=(--archive "$OKILUM_SYNCTHING_ARCHIVE")
fi
python3 ../../scripts/syncthing/linux_bundle.py "${syncthing_bundle_args[@]}"
# Keep the dependency inventory beside the immutable source marker.
find AppDir/usr/lib -type f -printf '%f\n' | sort > bundled-libraries.txt
ARCH=x86_64 ./tools/appimagetool --runtime-file tools/runtime AppDir Okilum-x86_64.AppImage
sha256sum Okilum-x86_64.AppImage > SHA256SUMS
# The provenance record describes a CI run; a local dev build has none.
[[ $local_dev == 1 ]] || python3 ../../scripts/appimage/provenance.py
