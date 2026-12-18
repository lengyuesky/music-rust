# syntax=docker/dockerfile:1
# 在目标架构编译 musl 静态宿主；前端产物已提交，由 build.rs 嵌入，不运行 npm。
FROM docker.io/library/rust:1.100.0-alpine3.24@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS builder
RUN apk add --no-cache build-base file
WORKDIR /src
COPY . .
ARG TARGETARCH
ENV CARGO_TARGET_DIR=/target CARGO_BUILD_JOBS=4
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=lxsc-rust-registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=lxsc-rust-git,sharing=locked \
    --mount=type=cache,target=/target,id=lxsc-release-${TARGETARCH},sharing=locked \
    set -eu; \
    case "$TARGETARCH" in \
      amd64) target=x86_64-unknown-linux-musl ;; \
      arm64) target=aarch64-unknown-linux-musl ;; \
      *) printf '%s\n' '仅支持 linux/amd64 和 linux/arm64' >&2; exit 2 ;; \
    esac; \
    RUSTFLAGS='-C target-feature=+crt-static' cargo build --locked --release --target "$target" -p lxsc-host --bin lxsc; \
    mkdir -p /out; cp "/target/$target/release/lxsc" /out/lxsc; strip /out/lxsc; \
    file /out/lxsc; \
    readelf -l /out/lxsc > /out/program-headers; \
    readelf -d /out/lxsc > /out/dynamic-section; \
    if grep -q INTERP /out/program-headers || grep -q NEEDED /out/dynamic-section; then \
      printf '%s\n' '生产宿主必须静态链接' >&2; exit 1; \
    fi; \
    rm /out/program-headers /out/dynamic-section

# 仅保留宿主探测所需的音频解码组件；源码必须先通过官方 SHA-256 校验。
FROM alpine:3.24 AS ffmpeg
ARG FFMPEG_VERSION=8.1.3
ARG FFMPEG_SHA256=7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3
ENV FFMPEG_SOURCE_URL=https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz \
    FFMPEG_SHA256=${FFMPEG_SHA256}
RUN apk add --no-cache build-base ca-certificates xz \
    && wget -q -O /tmp/ffmpeg.tar.xz "$FFMPEG_SOURCE_URL" \
    && printf '%s  %s\n' "$FFMPEG_SHA256" /tmp/ffmpeg.tar.xz | sha256sum -c - \
    && mkdir /tmp/ffmpeg \
    && tar -xJf /tmp/ffmpeg.tar.xz -C /tmp/ffmpeg --strip-components=1
COPY scripts/build-ffmpeg.sh /tmp/build-ffmpeg.sh
RUN sh /tmp/build-ffmpeg.sh /tmp/ffmpeg /out

# 宿主与解码器之外绝不预装插件；插件市场或管理员本地安装独立原生包。
FROM alpine:3.24 AS runtime
RUN apk add --no-cache ca-certificates tzdata \
    && adduser -D -u 1000 lxsc \
    && mkdir -p /data /usr/share/licenses/lxsc \
    && chown lxsc:lxsc /data \
    && cp /lib/apk/db/installed /usr/share/licenses/lxsc/ALPINE_PACKAGES.txt
COPY --from=ffmpeg /out/ffmpeg /usr/local/bin/ffmpeg
COPY --from=ffmpeg /out/legal/ /usr/share/licenses/lxsc/ffmpeg/
COPY LICENSE /usr/share/licenses/lxsc/LICENSE
COPY web/NOTICE /usr/share/licenses/lxsc/web/NOTICE
COPY crates/lxsc-host/assets/web/NOTICE.txt /usr/share/licenses/lxsc/web/NOTICE.txt
ENV LXSC_DATA_DIR=/data LXSC_LISTEN=:8080 TZ=Asia/Shanghai
LABEL org.opencontainers.image.source="https://github.com/lengyuesky/music-rust" \
      org.opencontainers.image.description="Rust 自托管多平台音乐聚合与播放服务" \
      org.opencontainers.image.licenses="Apache-2.0 AND LGPL-2.1-or-later"
USER lxsc
WORKDIR /data
VOLUME ["/data"]
EXPOSE 8080
# 空/IPv4 通配地址用回环，IPv6 通配用 [::1]；具体地址/主机名及非默认端口保留。
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD listen="${LXSC_LISTEN:-:8080}"; host="${listen%:*}"; \
        case "$host" in ""|0.0.0.0) host=127.0.0.1 ;; "[::]") host="[::1]" ;; esac; \
        wget -qO- "http://${host}:${listen##*:}/healthz" >/dev/null || exit 1
ENTRYPOINT ["/usr/local/bin/lxsc"]

# Release 复用已经验证的原生二进制，BuildKit 不会执行不相关的 builder 阶段。
FROM runtime AS ci
ARG TARGETARCH
COPY --chmod=755 .ci/bin/${TARGETARCH}/lxsc /usr/local/bin/lxsc

# 默认从源码编译，不要求预先准备 .ci/bin。
FROM runtime AS final
COPY --from=builder /out/lxsc /usr/local/bin/lxsc
