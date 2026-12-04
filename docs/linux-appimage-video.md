# Video in the Linux AppImage

The Okilum AppImage runs its private FFmpeg executable from
`usr/libexec/okilum/ffmpeg`. Linux builds without that helper use the user's
`PATH`. The viewer keeps **Open with default app** available when a file cannot
be decoded.

The bundle includes H.264, HEVC, MPEG-4 Part 2, VP8 and VP9 video decoders,
plus AAC, Opus, Vorbis and signed 16-bit PCM audio decoders. FFmpeg applies
the file's display rotation before fitting the frame into the viewer.
Container extensions alone do not identify the codecs in a file.

## Source and notices

`scripts/appimage/build-ffmpeg.sh` builds FFmpeg 8.1.4 on the Ubuntu 22.04
AppImage baseline. The script pins the SHA-256 of the unmodified
[upstream archive](https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz),
disables GPL, version 3 and nonfree components, and disables detection of
external codec libraries. FFmpeg's own libraries are statically linked into
its standalone CLI.

The AppImage includes `usr/share/licenses/ffmpeg/` with the exact source
archive, LGPL 2.1 terms, upstream license notes, build script and build
information. To inspect those files, run `./Okilum-x86_64.AppImage
--appimage-extract 'usr/share/licenses/ffmpeg/*'`. The bundled README gives
the command to rebuild into a fresh AppDir.

## Verification

`scripts/verify video-appimage` builds and tests a temporary QA AppImage on
a rig with the AppImage build prerequisites. To exercise an existing artifact,
run `scripts/verify video-appimage --binary /path/to/Okilum-x86_64.AppImage`
on the Linux Wayland rig. Fixture generation uses the rig's FFmpeg. The
application launches with a private PATH and the scenario records the bundled
decoder's path and SHA-256 while each of the three clips plays.
