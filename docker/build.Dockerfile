FROM docker.io/library/rust:1.100.0-alpine3.24@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33

# rquickjs 的 musl 预生成绑定不需要 clang/libclang。
RUN apk add --no-cache build-base ca-certificates ffmpeg file git nodejs npm \
    && rustup component add clippy rustfmt

WORKDIR /workspace
