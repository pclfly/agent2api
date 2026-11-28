# Agent2API on OpenWrt

把 `agent2api-server` 以预编译二进制 + procd 服务的形式装进 OpenWrt（ImmortalWrt）路由器。

> 面向后续 AGENT 的完整构建/安装/排障手册见
> [AGENT-GUIDE.md](AGENT-GUIDE.md)（含工具链、校验判据、已知问题与回退步骤）。

适用形态：aarch64 / x86_64，musl，无 systemd。已在 `aarch64-unknown-linux-musl`
上验证构建，目标设备示例：Link NN6000 v2（2G RAM，ImmortalWrt SNAPSHOT）。

---

## 0. 前置检查（在路由器上）

```sh
uname -m                  # aarch64 / x86_64
opkg print-architecture   # 或 apk --print-arch（新 SNAPSHOT）
df -h /overlay /mnt
free -m
```

- `/overlay` 剩余 < 100MB 时，把 `ui/`、mihomo 与数据目录放到 `/mnt`。
- OpenWrt 的 `/var` 指向 `/tmp`（tmpfs），**不要**把数据目录设到 `/var/lib`。

---

## 1. 构建 musl 二进制

在仓库根目录（Windows 用 Git Bash / WSL，Linux 直接跑）：

```sh
# 一次性准备
rustup target add aarch64-unknown-linux-musl
cargo install cargo-zigbuild --locked
pip install ziglang          # Windows；zig.exe 需在 PATH

# 构建 + 生成 tar 与 SDK 用的 prebuilt 目录
scripts/build-openwrt.sh aarch64
```

产物：

| 路径 | 用途 |
|---|---|
| `target/aarch64-unknown-linux-musl/release/agent2api-server` | 静态二进制 |
| `target/dist/openwrt-aarch64/agent2api-server-linux-aarch64-musl.tar.gz` | 手动部署包（二进制 + ui） |
| `packaging/openwrt/prebuilt/` | OpenWrt SDK 打包输入（二进制不入库） |

构建要点：

- `server/Cargo.toml` 已把 `tikv-jemallocator` 限定到
  `cfg(all(target_os = "linux", not(target_env = "musl")))`，musl 构建不需要
  `make`，SQLite 与 ring 由 zig cc 编译。
- 必须在完整仓库里编：`server/api/plugin_theme.rs` 有 `include_str!` 指向
  `desktop-tauri/ui/`。
- `agent2api-provider-protocol` 是 git tag 依赖，首次构建需要访问 GitHub。

校验：

```sh
file target/aarch64-unknown-linux-musl/release/agent2api-server
# 期望：ELF 64-bit LSB ... ARM aarch64 ... statically linked
readelf -d target/aarch64-unknown-linux-musl/release/agent2api-server
# 期望：没有 NEEDED
```

---

## 2. 打成 OpenWrt 包

在 **与固件同代** 的 OpenWrt SDK 根目录：

```sh
cp -r <repo>/packaging/openwrt package/agent2api
make package/agent2api/compile V=s
```

- opkg 世代产出 `.ipk`，apk 世代（新 SNAPSHOT）产出 `.apk`；Makefile 不变。
- `PKG_VERSION` 要与 `desktop-tauri/src-tauri/server/Cargo.toml` 同步。
- 包安装内容：
  - `/usr/sbin/agent2api-server`
  - `/usr/share/agent2api/ui/`
  - `/etc/init.d/agent2api`
  - `/etc/config/agent2api`

没有 SDK 时也可以先手动部署（见 §3），验证通过后再打正式包。

---

## 3. 手动部署（快速验证）

用 `scripts/build-openwrt.sh` 产出的手动安装包，解压后一条命令：

```sh
# PC → 路由器（Windows 自带 OpenSSH / Git Bash 均可）
scp target/dist/openwrt-aarch64/agent2api-openwrt-aarch64.tar.gz \
    root@192.168.1.1:/tmp/

# 路由器上
mkdir -p /tmp/agent2api
tar -xzf /tmp/agent2api-openwrt-aarch64.tar.gz -C /tmp/agent2api
cd /tmp/agent2api && ./install.sh
logread -f -e agent2api
```

`install.sh` 会：停旧实例 → 装二进制与 `ui/` → 装 procd 脚本 →
**保留已有** `/etc/config/agent2api`（首次安装才写入模板）→ enable + start。

不放心的话可以先原地试跑，不碰 `/usr`：

```sh
cd /tmp/agent2api
AGENT2API_PROXY_HOME=/mnt/agent2api \
AGENT2API_UI_DIR=/tmp/agent2api/ui \
AGENT2API_PROXY_PORT=3065 \
./agent2api-server
```

面板：`http://<路由器 LAN IP>:3065/`。首次打开注册管理员；
无人值守部署时新建 `/etc/agent2api.env`（`chmod 600`）写
`AGENT2API_ADMIN_USER` / `AGENT2API_ADMIN_PASSWORD` / `AGENT2API_PROXY_API_KEY`，
init 脚本会 source 后注入 procd 环境。

> LuCI 的「系统 → 软件包 → 上传软件包」只接受 `.ipk` / `.apk`，
> 不接受 tar 或裸二进制。要用那个入口，得先在 SDK 里按 §2 打出对应架构的包。

---

## 4. mihomo（订阅代理内核）

内核不随包分发。两条路：

1. **面板下载**：路由器能直连 GitHub 时，在面板里点下载（`installed()` 只判断
   文件存在，下载后落在 `{data}/proxy-kernel/mihomo`）。
2. **预置**（推荐，国内网络更可靠）：

```sh
mkdir -p /mnt/agent2api/proxy-kernel
# 取 mihomo-linux-arm64-v1.19.33.gz，解压后：
install -m 0755 mihomo /mnt/agent2api/proxy-kernel/mihomo
```

也可以在 `{data}/proxy-kernel/` 里做软链：
`ln -s /usr/bin/mihomo /mnt/agent2api/proxy-kernel/mihomo`。

mihomo 拉 http proxy-provider 时需要系统 CA（包依赖已带 `ca-bundle`）。

---

## 5. 验收清单

```sh
ps | grep -E 'agent2api|mihomo'
netstat -lntp | grep -E '3065|19[0-9]{3}'
curl -s http://127.0.0.1:3065/health

# 停服必须带走出 mihomo（主进程不会回收 sidecar）
/etc/init.d/agent2api stop
ps | grep mihomo            # 期望为空

# 重启后配置与账号仍在
reboot
```

内存观察（建议运行 30 分钟后再看）：

```sh
free -m
top -b -n1 | head -20
```

---

## 6. 已知限制

- **自更新不可用**：`AGENT2API_SELF_UPDATE=0` 已写进 init 脚本；面板的
  systemd 更新通道在 OpenWrt 上判定为 `manual`。升级走 `opkg install` /
  重新部署二进制 + `ui/`，不要点面板更新（会拉 glibc 包替换自身）。
- **外部 provider 插件**：`plugin_host/rpc.rs` 的目标三元组写死
  `*-unknown-linux-gnu`，官方插件包在 musl 上无法运行。内置 provider 不受影响。
- **Linux 下 `AGENT2API_LOG_FILE` 不生效**：`init_file_sink()` 只在 Windows
  服务分支调用；日志走 logd（`logread -e agent2api`）。
- **无内置 TLS**：面板是纯 HTTP，只应开在 LAN；远程访问用 WireGuard 或前置
  nginx/caddy 终止 TLS。
- **`kernel.log` 不轮转**：mihomo 日志追加写，长期运行需要 cron 截断。
- **图片缓存默认 2×128MB**：小内存设备建议在 `/etc/config/agent2api` 之外
  通过环境变量设为 2×16–32MB：
  `AGENT2API_IMAGE_CACHE_MB`、`AGENT2API_IMAGE_COMPRESS_CACHE_MB`。
