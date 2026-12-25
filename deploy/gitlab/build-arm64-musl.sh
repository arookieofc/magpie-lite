#!/usr/bin/env bash
set -euo pipefail

# Build a static aarch64-unknown-linux-musl release archive (compatible with
# Kylin V10 ARM64 / glibc 2.28 because it has zero glibc runtime dependency).
#
# Usage:
#   bash deploy/gitlab/build-arm64-musl.sh [magpie-lite|magpie-external] [internal|external]
#
# Supported build hosts:
#   1. Native ARM64 Alpine/Linux with musl toolchain (`musl-gcc` / `gcc`)
#   2. x86_64 Linux with `aarch64-linux-musl-gcc` on PATH (or CC_aarch64_unknown_linux_musl set)
#   3. x86_64 Linux CI container: auto-downloads and caches aarch64-linux-musl-cross
#      into `.toolchain/aarch64-musl`

binary="${1:-magpie-lite}"
edition="${2:-internal}"
target="aarch64-unknown-linux-musl"

ensure_x86_64_musl_cross() {
    if [[ -n "${CC_aarch64_unknown_linux_musl:-}" ]] && command -v "$CC_aarch64_unknown_linux_musl" >/dev/null 2>&1; then
        return 0
    fi
    if command -v aarch64-linux-musl-gcc >/dev/null 2>&1; then
        export CC_aarch64_unknown_linux_musl="aarch64-linux-musl-gcc"
        export AR_aarch64_unknown_linux_musl="${AR_aarch64_unknown_linux_musl:-aarch64-linux-musl-ar}"
        return 0
    fi

    local cache_dir="${ARM64_MUSL_CACHE_DIR:-$PWD/.toolchain/aarch64-musl}"
    mkdir -p "$cache_dir"

    local cc_path=""
    cc_path="$(find "$cache_dir" -maxdepth 4 -type f \( -name 'aarch64-linux-musl-gcc' -o -name 'aarch64-buildroot-linux-musl-gcc' \) 2>/dev/null | head -n 1 || true)"

    if [[ -z "$cc_path" ]]; then
        local archive="$cache_dir/toolchain.tmp"
        local musl_cc_url="${ARM64_MUSL_TOOLCHAIN_URL:-https://musl.cc/aarch64-linux-musl-cross.tgz}"
        local bootlin_url="https://toolchains.bootlin.com/downloads/releases/toolchains/aarch64/tarballs/aarch64--musl--stable-2026.08-1.tar.xz"

        echo "downloading aarch64-linux-musl cross toolchain..."
        if curl -fsSL --retry 3 --retry-delay 3 --connect-timeout 20 "$musl_cc_url" -o "$archive"; then
            tar -xzf "$archive" -C "$cache_dir"
            rm -f "$archive"
        elif command -v xz >/dev/null 2>&1 && curl -fsSL --retry 3 --retry-delay 3 --connect-timeout 20 "$bootlin_url" -o "$archive"; then
            tar -xJf "$archive" -C "$cache_dir"
            rm -f "$archive"
            local reloc
            reloc="$(find "$cache_dir" -maxdepth 3 -type f -name 'relocate-sdk.sh' | head -n 1 || true)"
            if [[ -n "$reloc" ]]; then
                bash "$reloc"
            fi
        else
            rm -f "$archive"
            echo "failed to download ARM64 musl cross toolchain from $musl_cc_url and $bootlin_url" >&2
            exit 1
        fi

        cc_path="$(find "$cache_dir" -maxdepth 4 -type f \( -name 'aarch64-linux-musl-gcc' -o -name 'aarch64-buildroot-linux-musl-gcc' \) | head -n 1 || true)"
    fi

    if [[ -z "$cc_path" ]]; then
        echo "aarch64 musl gcc binary not found under $cache_dir" >&2
        exit 1
    fi

    local bin_dir ar_path
    bin_dir="$(dirname "$cc_path")"
    export PATH="$bin_dir:$PATH"
    ar_path="${cc_path%-gcc}-ar"

    export CC_aarch64_unknown_linux_musl="$cc_path"
    if [[ -x "$ar_path" ]]; then
        export AR_aarch64_unknown_linux_musl="$ar_path"
    fi
}

rustup target add "$target"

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
    ensure_x86_64_musl_cross
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER:-$CC_aarch64_unknown_linux_musl}"
fi

# Static CRT linking guarantees zero glibc runtime dependency (works on Kylin V10 glibc 2.28).
export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static"

cargo build --locked --release --target "$target" -p "$binary"

out_bin="target/$target/release/$binary"
if command -v readelf >/dev/null 2>&1; then
    readelf -h "$out_bin" | grep -E 'Class:|Machine:' || true
    if readelf -l "$out_bin" | grep -q 'INTERP'; then
        echo "error: $out_bin has an ELF INTERP segment (not statically linked)" >&2
        exit 1
    fi
fi
if command -v file >/dev/null 2>&1; then
    file "$out_bin"
fi
if [[ "$host_arch" == "aarch64" || "$host_arch" == "arm64" ]]; then
    bash deploy/gitlab/check-binary.sh "$out_bin" "$edition"
fi

rm -rf "package/$edition-arm64"
install -D -m 755 "$out_bin" "package/$edition-arm64/bin/$binary"
cp -a crates/app/ui/dist "package/$edition-arm64/web"
mkdir -p dist
tar -C "package/$edition-arm64" -czf "dist/$binary-linux-arm64-musl.tar.gz" bin web
(cd dist && sha256sum "$binary-linux-arm64-musl.tar.gz" > "$binary-linux-arm64-musl.tar.gz.sha256")
printf 'built dist/%s-linux-arm64-musl.tar.gz\n' "$binary"
