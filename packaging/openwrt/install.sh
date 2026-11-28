#!/bin/sh
# Agent2API OpenWrt 手动安装脚本（在路由器上以 root 运行）
#
# 用法：
#   tar -xzf agent2api-openwrt-aarch64.tar.gz -C /tmp/agent2api
#   cd /tmp/agent2api && ./install.sh
#
# 可用 AGENT2API_DATA 覆盖数据目录，默认 /mnt/agent2api。
set -e

SRC="$(cd "$(dirname "$0")" && pwd)"
DATA="${AGENT2API_DATA:-/mnt/agent2api}"
UI_DIR=/usr/share/agent2api/ui

[ "$(id -u)" = 0 ] || { echo "请用 root 运行" >&2; exit 1; }
[ -f "$SRC/agent2api-server" ] || { echo "缺少 agent2api-server" >&2; exit 1; }
[ -d "$SRC/ui" ] || { echo "缺少 ui 目录" >&2; exit 1; }

# 升级时先停旧实例（配置不存在时也能安全执行）
if [ -x /etc/init.d/agent2api ]; then
	/etc/init.d/agent2api stop 2>/dev/null || true
fi

mkdir -p "$DATA" /usr/share/agent2api

# OpenWrt 的 BusyBox 没有 install 命令，用 cp + chmod 代替
cp "$SRC/agent2api-server" /usr/sbin/agent2api-server
chmod 0755 /usr/sbin/agent2api-server

rm -rf "$UI_DIR"
cp -r "$SRC/ui" "$UI_DIR"

cp "$SRC/agent2api.init" /etc/init.d/agent2api
chmod 0755 /etc/init.d/agent2api
# 升级时保留已有配置（含端口、数据目录、挂载点）
if [ -f /etc/config/agent2api ]; then
	echo "保留已有 /etc/config/agent2api"
else
	cp "$SRC/agent2api.config" /etc/config/agent2api
	chmod 0644 /etc/config/agent2api
fi

/etc/init.d/agent2api enable
/etc/init.d/agent2api start

echo
echo "已安装。"
echo "  数据目录：$DATA"
echo "  面板：    http://<路由器 LAN IP>:3065/"
echo "  日志：    logread -e agent2api"
echo "  首次打开面板注册管理员，或先建 /etc/agent2api.env（chmod 600）预置账号。"
