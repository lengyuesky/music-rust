#!/bin/sh
# 静态 FFmpeg 仅供音频内容验证：管道输入、白名单容器解复用、音频解码和 PCM 输出。
# 不含视频、图形、网络、硬件加速及 GPL/nonfree 组件，许可为 LGPL-2.1-or-later。
# 与 crates/lxsc-host/src/media/probe.rs 的 FORMATS 及解码参数保持一致。
# 修改组件后必须运行 scripts/check-image-audio.sh 验证实际镜像。
set -eu
src=${1:?需要 FFmpeg 源码目录}
out=${2:?需要输出目录}
script=$(CDPATH= cd -P -- "$(dirname -- "$0")" && pwd -P)/$(basename -- "$0")
# 输出目录先转为绝对路径，随后切入已经校验摘要的 FFmpeg 源码。
mkdir -p "$out/legal"
out=$(CDPATH= cd -P -- "$out" && pwd -P)

demuxers=mp3,flac,ogg,wav,aac,mov,ape,wv,aiff,au
decoders='mp1,mp1float,mp2,mp2float,mp3,mp3float,flac,alac,aac,aac_fixed,aac_latm,vorbis,opus,ape,wavpack,ac3,ac3_fixed,eac3,pcm_*,adpcm_ms,adpcm_ima_wav,gsm_ms'
parsers=mpegaudio,flac,aac,aac_latm,vorbis,opus,ac3
set -- \
  --prefix=/usr/local --enable-static --disable-shared --extra-ldflags=-static \
  --disable-autodetect --disable-everything --disable-filters --disable-doc --disable-debug --disable-network \
  --disable-ffplay --disable-ffprobe --disable-avdevice --disable-swscale --disable-asm \
  --enable-swresample \
  --enable-protocol=pipe \
  --enable-demuxer="$demuxers" \
  --enable-decoder="$decoders" \
  --enable-parser="$parsers" \
  --enable-muxer=pcm_s16le --enable-encoder=pcm_s16le \
  --enable-filter=aresample,aformat,anull,atrim

cd "$src"
./configure "$@"
make -j"${FFMPEG_BUILD_JOBS:-4}" ffmpeg
strip ffmpeg
# 两种目标架构都必须没有解释器或动态库依赖；先检查 readelf 成功，避免负管道吞掉错误。
readelf -l ffmpeg > "$out/program-headers"
readelf -d ffmpeg > "$out/dynamic-section"
if grep -q INTERP "$out/program-headers" || grep -q NEEDED "$out/dynamic-section"; then
  printf '%s\n' '最小 FFmpeg 必须静态链接' >&2
  exit 1
fi
rm "$out/program-headers" "$out/dynamic-section"
cp ffmpeg "$out/ffmpeg"
cp COPYING.LGPLv2.1 LICENSE.md "$out/legal/"
cp "$script" "$out/legal/build-ffmpeg.sh"
{
  ./ffmpeg -version
  printf 'source: %s\nsha256: %s\n' "${FFMPEG_SOURCE_URL:-unknown}" "${FFMPEG_SHA256:-unknown}"
  printf '%s\n' 'license: LGPL-2.1-or-later（未启用 --enable-gpl / --enable-nonfree）' \
    'build script: scripts/build-ffmpeg.sh' 'configure:'
  printf '  %s\n' "$@"
} > "$out/legal/BUILD.txt"
