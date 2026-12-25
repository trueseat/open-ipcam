#!/bin/sh
# Builds static binaries for routers into target/dist/. Needs cargo-zigbuild and zig;
# MIPS also needs a nightly toolchain with rust-src.
#   build-router.sh [TARGET...]      FEATURES=decode adds motion detection
set -eu
cd "$(dirname "$0")/.."
[ $# -gt 0 ] || set -- aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf \
    x86_64-unknown-linux-musl mipsel-unknown-linux-musl mips-unknown-linux-musl
out=${CARGO_TARGET_DIR:-target}
mkdir -p "$out/dist"
for target; do
    toolchain= std= flags=
    case $target in
    mips*)
        toolchain=+nightly std=-Zbuild-std=std,panic_abort
        # A static-pie MIPS binary crashes as soon as it starts a thread.
        flags='-C relocation-model=static'
        ;;
    *) rustup target add "$target" ;;
    esac
    # shellcheck disable=SC2086
    RUSTFLAGS="${RUSTFLAGS:-} $flags" cargo $toolchain zigbuild $std --profile router -p open-ipcam \
        --no-default-features --features "${FEATURES:-}" --target "$target"
    cp "$out/$target/router/open-ipcam" "$out/dist/open-ipcam-$target"
done
ls -l "$out/dist"
