#!/bin/sh
# 用完整 FFmpeg 生成本地合成样本，在真实目标架构生产镜像中验证最小解码器和许可。
# 只使用自动删除的临时容器/目录，不删除调用方镜像或任何共享构建资源。
set -eu
image=${1:?用法：scripts/check-image-audio.sh <镜像名称或 digest>}
root=$(CDPATH= cd -P -- "$(dirname -- "$0")/.." && pwd -P)
export LXSC_DX_SLOT=${LXSC_DX_SLOT:-p1}
temp=$(mktemp -d "${TMPDIR:-/tmp}/lxsc-image-audio.XXXXXXXX")
trap 'rm -rf "$temp"' EXIT
trap 'exit 1' HUP INT TERM

# 合成测试音，不需要下载媒体、真实账号或网络访问；Node/Cargo 同样不得在本机执行。
"$root/scripts/dx" ffmpeg -hide_banner -loglevel error -nostdin \
    -f lavfi -i 'sine=frequency=440:sample_rate=44100:duration=0.2' \
    -c:a libmp3lame -b:a 128k -f mp3 pipe:1 > "$temp/tone.mp3"
"$root/scripts/dx" ffmpeg -hide_banner -loglevel error -nostdin \
    -f lavfi -i 'sine=frequency=440:sample_rate=44100:duration=0.2' \
    -c:a flac -f flac pipe:1 > "$temp/tone.flac"
for format in mp3 flac; do
    docker run --rm -i --network none --read-only --cap-drop ALL \
        --security-opt no-new-privileges --entrypoint ffmpeg "$image" \
        -hide_banner -loglevel error -nostdin -max_alloc 16777216 -threads 1 -filter_threads 1 \
        -protocol_whitelist pipe -format_whitelist mp3,flac,ogg,wav,aac,mov,ape,wv,aiff,au \
        -probesize 262144 -analyzeduration 1000000 -err_detect explode -xerror \
        -i pipe:0 -map 0:a:0 -t 0.05 -ac 1 -ar 8000 -f s16le pipe:1 \
        < "$temp/tone.$format" > "$temp/decoded.pcm"
    bytes=$(wc -c < "$temp/decoded.pcm")
    [ "$bytes" -ge 512 ] || { printf '%s\n' "镜像未能从 $format 解码出真实 PCM 样本" >&2; exit 1; }
    printf '%s 解码通过：%s 字节 PCM\n' "$format" "$bytes"
done
docker run --rm --network none --read-only --entrypoint sh "$image" -eu -c '
    ! grep -q "^P:ffmpeg$" /usr/share/licenses/lxsc/ALPINE_PACKAGES.txt
    grep -q LGPL-2.1-or-later /usr/share/licenses/lxsc/ffmpeg/BUILD.txt
    test -s /usr/share/licenses/lxsc/ffmpeg/COPYING.LGPLv2.1
    test -s /usr/share/licenses/lxsc/ffmpeg/LICENSE.md
    test -s /usr/share/licenses/lxsc/ffmpeg/build-ffmpeg.sh
    test -s /usr/share/licenses/lxsc/web/NOTICE.txt
    for path in /data/plugins/*; do test ! -e "$path"; done
    test "$(id -u)" = 1000
'
printf '最小 FFmpeg、许可记录、uid 1000 与零预装插件核验通过：%s\n' "$image"
