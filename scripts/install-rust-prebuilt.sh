#!/usr/bin/env bash
# 安装 GitHub Release 中的预编译 Rust 静态库，无需 Rust toolchain / cargo。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="${GX_RUST_VERSION:-rust-v0.5.0}"
REPO="${GX_RUST_REPO:-gox-projects/gox-backend}"
CACHE_DIR="${GX_RUST_CACHE_DIR:-$HOME/.cache/gox-backend}"

case "$(uname -s)" in
  Linux) goos=linux ;;
  Darwin) goos=darwin ;;
  MINGW*|MSYS*|CYGWIN*) goos=windows ;;
  *) echo "不支持的系统: $(uname -s)" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64|amd64) goarch=amd64 ;;
  arm64|aarch64) goarch=arm64 ;;
  *) echo "不支持的架构: $(uname -m)" >&2; exit 1 ;;
esac
goos="${GOOS:-$goos}"
goarch="${GOARCH:-$goarch}"

android=0
if [ "$goos" = android ] || [ "${GX_RUST_ANDROID:-0}" = 1 ]; then
  android=1
  case "$goarch" in
    arm64) platform=android-arm64; target=aarch64-linux-android ;;
    amd64) platform=android-x86_64; target=x86_64-linux-android ;;
    *) echo "Android 仅支持 arm64 / amd64" >&2; exit 1 ;;
  esac
else
  case "$goos/$goarch" in
    linux/amd64) platform=linux-x86_64; target=x86_64-unknown-linux-gnu ;;
    darwin/arm64) platform=macos-aarch64; target=aarch64-apple-darwin ;;
    windows/amd64) platform=windows-x86_64; target=x86_64-pc-windows-gnu ;;
    *) echo "暂未提供 $goos/$goarch 的预编译产物" >&2; exit 1 ;;
  esac
fi

asset="gxbackend-rust-${platform}.tar.gz"
base_url="${GX_RUST_BASE_URL:-https://github.com/${REPO}/releases/download/${VERSION}}"
cache="${CACHE_DIR}/${VERSION}/${platform}"
archive="${cache}/${asset}"
checksums="${cache}/checksums.txt"
mkdir -p "$cache"

if [ ! -s "$archive" ] || [ ! -s "$checksums" ]; then
  echo "下载 ${VERSION}/${asset} ..."
  curl -fL --retry 3 -o "${archive}.part" "${base_url}/${asset}"
  curl -fL --retry 3 -o "${checksums}.part" "${base_url}/checksums.txt"
  mv "${archive}.part" "$archive"
  mv "${checksums}.part" "$checksums"
fi

expected="$(awk -v name="$asset" '$2 == name || $2 == "*" name { print $1; exit }' "$checksums")"
if [ -z "$expected" ]; then
  echo "checksums.txt 中找不到 ${asset}" >&2
  exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$archive" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
  actual="$(shasum -a 256 "$archive" | awk '{print $1}')"
else
  echo "需要 sha256sum 或 shasum 校验产物" >&2
  exit 1
fi
if [ "$actual" != "$expected" ]; then
  echo "SHA256 校验失败: ${asset}" >&2
  exit 1
fi

if [ -n "${GX_RUST_INSTALL_DIR:-}" ]; then
  dest="$GX_RUST_INSTALL_DIR"
elif [ "$android" = 1 ]; then
  dest="${ROOT}/rust/rust/target/${target}/release"
else
  dest="${ROOT}/rust/rust/target/release"
fi
mkdir -p "$dest"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
tar -xzf "$archive" -C "$tmp" libgxbackend_rust.a
install -m 0644 "${tmp}/libgxbackend_rust.a" "${dest}/libgxbackend_rust.a"

echo "已安装: ${dest}/libgxbackend_rust.a"
echo "平台: ${platform} (${target})，SHA256 校验通过"
if [ "$goos" = linux ] && [ "$android" = 0 ]; then
  echo "Linux 运行仍需 GTK3、C 编译器及 pkg-config；不需要 Rust / cargo。"
fi
