#!/usr/bin/env bash
set -euo pipefail

# Build a static aarch64-unknown-linux-musl release archive (compatible with
# Kylin V10 ARM64 / glibc 2.28 because it has zero glibc runtime dependency).
#
# Usage:
#   bash deploy/gitlab/build-arm64-musl.sh [magpie-lite|magpie-external] [internal|external]
#
# Supported build hosts:
#   1. Native ARM64 Alpine/Linux with musl toolchain (`gcc` / `musl-gcc`)
#   2. x86_64 Linux with `aarch64-linux-musl-gcc` on PATH (or CC_aarch64_unknown_linux_musl set)

binary="${1:-magpie-lite}"
edition="${2:-internal}"
target="aarch64-unknown-linux-musl"

rustup target add "$target" >/dev/null 2>&1 || true

host_arch="$(uname -m)"
if [[ "$host_arch" == "aarch64" || "$host_arch" == "arm64" ]]; then
    if [[ -z "${CC_aarch64_unknown_linux_musl:-}" ]]; then
        if command -v musl-gcc >/dev/null 2>&1; then
            export CC_aarch64_unknown_linux_musl="musl-gcc"
        else
            export CC_aarch64_unknown_linux_musl="gcc"
        fi
    fi
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER:-$CC_aarch64_unknown_linux_musl}"
else
    cc_bin="${CC_aarch64_unknown_linux_musl:-aarch64-linux-musl-gcc}"
    if ! command -v "$cc_bin" >/dev/null 2>&1; then
        echo "missing ARM64 musl cross compiler: $cc_bin (install aarch64-linux-musl-cross or build via Dockerfile with --platform linux/arm64)" >&2
        exit 1
    fi
    export CC_aarch64_unknown_linux_musl="$cc_bin"
    export AR_aarch64_unknown_linux_musl="${AR_aarch64_unknown_linux_musl:-aarch64-linux-musl-ar}"
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER:-$cc_bin}"
fi

export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static"

cargo build --locked --release --target "$target" -p "$binary"

out_bin="target/$target/release/$binary"
if command -v file >/dev/null 2>&1; then
    file "$out_bin"
fi
if [[ "$host_arch" == "aarch64" || "$host_arch" == "arm64" ]]; then
    bash deploy/gitlab/check-binary.sh "$out_bin" "$edition"
fi

rm -rf "package/$edition-arm64"
install -D -m 755 "$out_bin" "package/$edition-arm64/bin/$binary"
if [[ -d crates/app/ui/dist ]]; then
    cp -a crates/app/ui/dist "package/$edition-arm64/web"
fi
mkdir -p dist
tar -C "package/$edition-arm64" -czf "dist/$binary-linux-arm64-musl.tar.gz" .
(cd dist && sha256sum "$binary-linux-arm64-musl.tar.gz" > "$binary-linux-arm64-musl.tar.gz.sha256")
printf 'built dist/%s-linux-arm64-musl.tar.gz\n' "$binary"
