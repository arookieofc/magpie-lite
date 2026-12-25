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
#   3. x86_64 Linux GitLab CI container: prefers project-hosted Generic Package
#      Registry (`ci-toolchains/<rustc-version>/`) over internal LAN, falling
#      back to mirrors/upstream, and caches under `.toolchain/aarch64-musl`.

binary="${1:-magpie-lite}"
edition="${2:-internal}"
target="aarch64-unknown-linux-musl"
rustc_ver="$(rustc --version | awk '{print $2}')"
cache_dir="${ARM64_MUSL_CACHE_DIR:-$PWD/.toolchain/aarch64-musl}"
mkdir -p "$cache_dir"

gitlab_pkg_download() {
    local filename="$1"
    local dest="$2"
    if [[ -z "${CI_API_V4_URL:-}" || -z "${CI_PROJECT_ID:-}" || -z "${CI_JOB_TOKEN:-}" ]]; then
        return 1
    fi
    local url="${CI_API_V4_URL}/projects/${CI_PROJECT_ID}/packages/generic/ci-toolchains/${rustc_ver}/${filename}"
    echo "fetching ${filename} from GitLab package registry..."
    curl -fsSL --retry 2 --connect-timeout 10 --max-time 180 \
        --header "JOB-TOKEN: ${CI_JOB_TOKEN}" \
        "$url" -o "$dest"
}

ensure_rust_std() {
    local sysroot
    sysroot="$(rustc --print sysroot)"
    if [[ -d "${sysroot}/lib/rustlib/${target}/lib" ]]; then
        return 0
    fi

    local std_file="rust-std-${rustc_ver}-${target}.tar.gz"
    local std_archive="${cache_dir}/${std_file}"
    if [[ ! -s "$std_archive" ]]; then
        if ! gitlab_pkg_download "$std_file" "${std_archive}.tmp"; then
            rm -f "${std_archive}.tmp"
        else
            mv "${std_archive}.tmp" "$std_archive"
        fi
    fi

    if [[ -s "$std_archive" ]]; then
        echo "installing ${std_file} into ${sysroot}..."
        local tmpdir
        tmpdir="$(mktemp -d)"
        tar -xzf "$std_archive" -C "$tmpdir"
        local installer
        installer="$(find "$tmpdir" -maxdepth 2 -type f -name 'install.sh' | head -n 1 || true)"
        if [[ -z "$installer" ]]; then
            rm -rf "$tmpdir"
            echo "install.sh not found in ${std_archive}" >&2
            exit 1
        fi
        bash "$installer" --prefix="$sysroot" --disable-ldconfig
        rm -rf "$tmpdir"
        return 0
    fi

    echo "installing ${target} rust-std via rustup..."
    if [[ -z "${RUSTUP_DIST_SERVER:-}" ]]; then
        RUSTUP_DIST_SERVER="https://mirrors.sjtug.sjtu.edu.cn/rust-static" rustup target add "$target" \
            || rustup target add "$target"
    else
        rustup target add "$target"
    fi
}

ensure_x86_64_musl_cross() {
    if [[ -n "${CC_aarch64_unknown_linux_musl:-}" ]] && command -v "$CC_aarch64_unknown_linux_musl" >/dev/null 2>&1; then
        return 0
    fi
    if command -v aarch64-linux-musl-gcc >/dev/null 2>&1; then
        export CC_aarch64_unknown_linux_musl="aarch64-linux-musl-gcc"
        export AR_aarch64_unknown_linux_musl="${AR_aarch64_unknown_linux_musl:-aarch64-linux-musl-ar}"
        return 0
    fi

    local cc_path=""
    cc_path="$(find "$cache_dir" -maxdepth 4 -type f \( -name 'aarch64-linux-musl-gcc' -o -name 'aarch64-buildroot-linux-musl-gcc' \) 2>/dev/null | head -n 1 || true)"

    if [[ -z "$cc_path" ]]; then
        local archive="${cache_dir}/toolchain.tmp"
        local musl_cc_url="${ARM64_MUSL_TOOLCHAIN_URL:-https://musl.cc/aarch64-linux-musl-cross.tgz}"
        local bootlin_url="https://toolchains.bootlin.com/downloads/releases/toolchains/aarch64/tarballs/aarch64--musl--stable-2026.08-1.tar.xz"

        if gitlab_pkg_download "aarch64-linux-musl-cross.tgz" "$archive"; then
            tar -xzf "$archive" -C "$cache_dir"
            rm -f "$archive"
        elif echo "downloading aarch64-linux-musl cross toolchain from ${musl_cc_url}..." \
            && curl -fsSL --retry 2 --connect-timeout 15 --speed-limit 10240 --speed-time 30 "$musl_cc_url" -o "$archive"; then
            tar -xzf "$archive" -C "$cache_dir"
            rm -f "$archive"
        elif command -v xz >/dev/null 2>&1 \
            && echo "downloading aarch64-linux-musl cross toolchain from ${bootlin_url}..." \
            && curl -fsSL --retry 2 --connect-timeout 15 --speed-limit 10240 --speed-time 30 "$bootlin_url" -o "$archive"; then
            tar -xJf "$archive" -C "$cache_dir"
            rm -f "$archive"
            local reloc
            reloc="$(find "$cache_dir" -maxdepth 3 -type f -name 'relocate-sdk.sh' | head -n 1 || true)"
            if [[ -n "$reloc" ]]; then
                bash "$reloc"
            fi
        else
            rm -f "$archive"
            echo "failed to obtain ARM64 musl cross toolchain" >&2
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

ensure_rust_std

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
