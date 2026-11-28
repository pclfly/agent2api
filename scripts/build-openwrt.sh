#!/usr/bin/env bash
# 交叉编译 agent2api-server（OpenWrt / musl）并准备 ipk 所需的 prebuilt 目录。
#
# 用法：
#   scripts/build-openwrt.sh [aarch64|x86_64]
#
# 依赖：
#   rustup target add <triple>
#   cargo install cargo-zigbuild --locked
#   zig（Windows 可 pip install ziglang，并把 zig.exe 所在目录加入 PATH）
#
# 产物：
#   target/<triple>/release/agent2api-server
#   target/dist/openwrt-<arch>/agent2api-server-linux-<arch>-musl.tar.gz
#   packaging/openwrt/prebuilt/{agent2api-server,ui/}   （二进制不入库）
#
# 说明：
#   - jemalloc 只在 Linux gnu 目标启用（见 server/Cargo.toml），musl 构建
#     不需要 make，SQLite 与 ring 由 zig cc 编译。
#   - UI 资源不嵌入二进制，必须随包分发；这里把 desktop-tauri/ui 一并打进
#     tar，并铺到 packaging/openwrt/prebuilt 供 OpenWrt SDK 打包。
set -euo pipefail

ARCH="${1:-aarch64}"
case "$ARCH" in
  aarch64) TRIPLE="aarch64-unknown-linux-musl" ;;
  x86_64)  TRIPLE="x86_64-unknown-linux-musl" ;;
  *) echo "unsupported arch: $ARCH (aarch64|x86_64)" >&2; exit 2 ;;
esac

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_TAURI="$ROOT/desktop-tauri/src-tauri"
UI_SRC="$ROOT/desktop-tauri/ui"
DIST="$ROOT/target/dist/openwrt-$ARCH"

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "缺少 $1：$2" >&2
    exit 1
  }
}
need cargo "https://rustup.rs"
need cargo-zigbuild "cargo install cargo-zigbuild --locked"
need zig "pip install ziglang（Windows）或发行版包管理器"

[ -d "$UI_SRC" ] || { echo "缺少 UI 目录：$UI_SRC" >&2; exit 1; }

echo "==> target: $TRIPLE"
rustup target list --installed | grep -qx "$TRIPLE" || rustup target add "$TRIPLE"

cd "$SRC_TAURI"
cargo zigbuild --target "$TRIPLE" \
  -p agent2api-server --bin agent2api-server --release --locked

BIN="$ROOT/target/$TRIPLE/release/agent2api-server"
[ -f "$BIN" ] || { echo "构建产物不存在：$BIN" >&2; exit 1; }

rm -rf "$DIST"
mkdir -p "$DIST"
cp "$BIN" "$DIST/agent2api-server"
cp -r "$UI_SRC" "$DIST/ui"
[ -f "$ROOT/LICENSE" ] && cp "$ROOT/LICENSE" "$DIST/"

TAR="$DIST/agent2api-server-linux-$ARCH-musl.tar.gz"
FILES=(agent2api-server ui)
[ -f "$DIST/LICENSE" ] && FILES+=(LICENSE)
tar -C "$DIST" -czf "$TAR" "${FILES[@]}"

# 手动安装包：二进制 + ui + procd 脚本 + UCI 模板 + install.sh
cp "$ROOT/packaging/openwrt/files/agent2api.init" "$DIST/"
cp "$ROOT/packaging/openwrt/files/agent2api.config" "$DIST/"
cp "$ROOT/packaging/openwrt/install.sh" "$DIST/"
chmod +x "$DIST/install.sh"
INSTALL_TAR="$DIST/agent2api-openwrt-$ARCH.tar.gz"
tar -C "$DIST" -czf "$INSTALL_TAR" \
  agent2api-server ui agent2api.init agent2api.config install.sh

if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "$TAR" "$INSTALL_TAR"
else
  shasum -a 256 "$TAR" "$INSTALL_TAR"
fi

# OpenWrt SDK 打包用的预编译目录（.gitignore 已忽略二进制）
PREBUILT="$ROOT/packaging/openwrt/prebuilt"
mkdir -p "$PREBUILT"
rm -rf "$PREBUILT/ui"
cp "$BIN" "$PREBUILT/agent2api-server"
cp -r "$UI_SRC" "$PREBUILT/ui"

echo "==> 二进制：$(ls -lh "$BIN" | awk '{print $5}')  $BIN"
echo "==> tar：$TAR"
echo "==> prebuilt：$PREBUILT"
