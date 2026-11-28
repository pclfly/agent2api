# OpenWrt / 路由器部署手册：本地 Agent2API + 插件 + 订阅

面向后续接手这个仓库的 AGENT。这里记录两种可用形态，以及它们在
OpenWrt（ImmortalWrt）上的构建、安装、验收与回退。

已验证设备：Link NN6000 v2，`aarch64_cortex-a53`，ImmortalWRT SNAPSHOT，
kernel 6.12.x，Docker 27.3.1。

> 本文只写流程与判据，**不记录任何密钥、密码、token、私钥、SSH 指纹或真实 IP**。
> 登录凭据由操作者现场提供，文档一律使用 `<ROUTER_IP>` / `<SEED_PASSWORD>` 占位。

---

## 0. 先选形态

| 形态 | 适用 | 插件 | 订阅 |
|---|---|---|---|
| **A. 原生 musl 静态二进制** | 只要网关本体，不要外部插件 | 不行（gnu 插件在 musl 上 `ENOENT`） | 可以（mihomo 静态 Go 二进制） |
| **B. Debian/glibc 容器**（当前部署） | 要官方插件 + 本地自定义插件 | 可以 | 可以 |

**不要混淆两件事：**

- 网关本体是否用 musl 编译，**不决定插件 ABI**。插件是独立进程，宿主按
  `aarch64-unknown-linux-gnu` 选择插件包；容器里只要有 glibc，就能跑。
- 因此形态 B 可以继续使用**本地编译的 musl 静态网关**，同时运行 **GNU/glibc 插件**。

---

## 1. 目标设备预检（只读）

```sh
uname -m                      # 期望 aarch64（x86_64 也支持）
uname -r
sed -n '1,8p' /etc/openwrt_release
command -v opkg apk
opkg print-architecture 2>/dev/null || apk --print-arch
df -h /overlay /mnt /tmp
free -m
command -v docker && docker info --format '{{.Driver}} {{.DockerRootDir}}'
ls /etc/init.d | grep -i docker     # OpenWrt 上是 dockerd，不是 docker
```

判据：

| 项 | 期望 | 不满足时 |
|---|---|---|
| `uname -m` | `aarch64` / `x86_64` | 换 triple；mihomo 可能没有对应官方产物 |
| `/overlay` 可用 | 形态 B 建议 ≥ 400MB | 清理旧镜像/备份，或把数据放外置 ext4 |
| 内存可用 | 形态 B 建议 ≥ 1GB | 下调图片缓存、容器内存上限与临时节点 |
| Docker | 已安装并运行 | 形态 B 的先决条件；不要为装它动路由器分区 |

---

## 2. 形态 A：原生 musl 静态二进制

### 2.1 不变量

1. **只编 server crate**：`-p agent2api-server --bin agent2api-server`。
   不要 `--workspace`、不要编桌面壳、不要 `tauri build`（见仓库根 `AGENTS.md`）。
2. **产物统一落在仓库根 `target/`**：两处 `.cargo/config.toml` 已把
   `target-dir` 钉到仓库根，不要另设 `CARGO_TARGET_DIR`。
3. **jemalloc 必须排除 musl**（§2.3）。
4. **UI 不嵌入二进制**：`desktop-tauri/ui/` 必须随包分发，或设
   `AGENT2API_UI_DIR` 指向它。
5. **OpenWrt 的 `/var` 指向 `/tmp`（tmpfs）**：数据目录绝不能放 `/var/lib`。
6. **不要用面板"一键更新"**：它下载的是 glibc 包，替换 musl 二进制后服务起不来。

### 2.2 构建环境

Windows（Git Bash）本机已验证：

```bash
rustup target add aarch64-unknown-linux-musl
cargo install cargo-zigbuild --locked
pip install ziglang
```

`pip install ziglang` 会把 `zig.exe` 装到 Python 的 `site-packages/ziglang/`，
需要把该目录加入 `PATH`：

```bash
python -c "import ziglang,os;print(os.path.dirname(ziglang.__file__))"
export PATH="<zig 所在目录>:$HOME/.cargo/bin:$PATH"
zig version
```

> 在 **Git Bash** 里执行构建。cargo-zigbuild 会生成 shell 包装脚本，
> 纯 CMD/PowerShell 环境没有 `sh`，容易失败。

Linux / WSL 同样适用；备选 `cross` 或 musl.cc 的 `aarch64-linux-musl-gcc`。
不需要 make（jemalloc 已排除）、不需要 OpenSSL、不需要系统 zlib。

### 2.3 代码约束：jemalloc 只在 Linux gnu 启用

`desktop-tauri/src-tauri/server/Cargo.toml`

```toml
[target.'cfg(target_os = "linux")'.dependencies]
libc = "0.2"

[target.'cfg(all(target_os = "linux", not(target_env = "musl")))'.dependencies]
tikv-jemallocator = "0.7"
```

`desktop-tauri/src-tauri/server/src/bin/agent2api-server.rs`

```rust
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;
```

原因：`tikv-jemalloc-sys` 的 build.rs 走 `configure` + `make`，交叉到 musl
成本最高；musl 自带 mallocng 在小内存设备上够用。gnu 目标（Docker / 现有
发布包）行为不变。

### 2.4 构建

仓库根目录：

```bash
export PATH="<zig 所在目录>:$HOME/.cargo/bin:$PATH"
scripts/build-openwrt.sh aarch64
```

脚本会：

1. `cargo zigbuild --target aarch64-unknown-linux-musl -p agent2api-server
   --bin agent2api-server --release --locked`
2. 生成 `target/dist/openwrt-aarch64/`：
   - `agent2api-server-linux-aarch64-musl.tar.gz`（二进制 + ui）
   - `agent2api-openwrt-aarch64.tar.gz`（二进制 + ui + init + config + install.sh）
3. 把二进制与 ui 铺到 `packaging/openwrt/prebuilt/`（二进制已 gitignore）

手动等价命令：

```bash
cd desktop-tauri/src-tauri
cargo zigbuild --target aarch64-unknown-linux-musl \
  -p agent2api-server --bin agent2api-server --release --locked
```

首次约 6–7 分钟；源码不变时后续秒级完成。

注意：

- 必须在完整仓库内构建：`server/api/plugin_theme.rs` 有 `include_str!`
  指向 `desktop-tauri/ui/`。
- `agent2api-provider-protocol` 是 git tag 依赖，首次构建需访问 GitHub；
  离线环境先 `cargo vendor`。
- 想编 x86_64：`scripts/build-openwrt.sh x86_64`。

### 2.5 产物校验

```bash
BIN=target/aarch64-unknown-linux-musl/release/agent2api-server
file "$BIN"
readelf -d "$BIN"                          # 期望没有 NEEDED
strings -a "$BIN" | grep -c -i jemalloc    # 期望 0
```

期望：

```
ELF 64-bit LSB executable, ARM aarch64, statically linked, stripped
```

参考体积：约 16–17MB。

### 2.6 打成 OpenWrt 包（可选）

只有需要 `opkg`/`apk` 管理、或想走 LuCI「软件包 → 上传」时才做。
准备与固件**同代**的 SDK，先跑 §2.4，再：

```sh
cp -r <repo>/packaging/openwrt package/agent2api
make package/agent2api/compile V=s
```

opkg 世代产出 `.ipk`，apk 世代产出 `.apk`，Makefile 不变。

> LuCI 的「系统 → 软件包 → 上传软件包」只接受 `.ipk`/`.apk`，
> 不接受 tar 或裸二进制。

### 2.7 原生安装

Dropbear 默认没有 `sftp-server`，OpenSSH 9+ 的 `scp` 默认走 SFTP 会报
`/usr/libexec/sftp-server: not found`。必须加 `-O`：

```bash
scp -O target/dist/openwrt-aarch64/agent2api-openwrt-aarch64.tar.gz \
    root@<ROUTER_IP>:/tmp/
ssh root@<ROUTER_IP> 'sha256sum /tmp/agent2api-openwrt-aarch64.tar.gz'
```

路由器上：

```sh
mkdir -p /tmp/agent2api
tar -xzf /tmp/agent2api-openwrt-aarch64.tar.gz -C /tmp/agent2api
cd /tmp/agent2api && sh ./install.sh
```

要点：

- **用 `sh ./install.sh`**：Windows 打出的 tar 可能不带可执行位。
- **BusyBox 没有 `install` 命令**：脚本用 `cp + chmod`，不要改回 `install -m`。
- 默认数据目录 `/mnt/agent2api`；可用 `AGENT2API_DATA=/etc/agent2api` 覆盖。
- 升级时 `install.sh` 保留已有 `/etc/config/agent2api`。

### 2.8 原生服务模型

- 服务：`/etc/init.d/agent2api`（procd，`USE_PROCD=1`，`START=95`）
- 配置：`/etc/config/agent2api`（UCI）
- 数据：`AGENT2API_PROXY_HOME`，默认 `/mnt/agent2api`
- UI：`AGENT2API_UI_DIR=/usr/share/agent2api/ui`
- 端口：默认 `0.0.0.0:3065`

procd 关键行为：

| 行为 | 原因 |
|---|---|
| `respawn 3600 5 0` | 替代 systemd `Restart=always`，0 = 无限重启 |
| `limits nofile="8192 8192"` | OpenWrt 默认 1024，SSE + sidecar 会打满 |
| `stdout/stderr 1` | 日志进 logd：`logread -e agent2api` |
| `stop_service` 杀 mihomo | 主进程退出不回收 sidecar（`sub_kernel::shutdown()` 无调用点） |
| 只杀命令行含 `agent2api` 的 mihomo | 避免误杀用户自己的 mihomo |
| `data_mount` 未挂载时不启动 | 防止 SQLite 先写 overlay 再被挂载点遮住 |

### 2.9 原生验收

```sh
pidof agent2api-server
netstat -lntp | grep 3065
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3065/health
/etc/init.d/agent2api restart
/etc/init.d/agent2api stop; pidof agent2api-server || echo stopped
/etc/init.d/agent2api start
```

---

## 3. 形态 B：Debian/glibc 容器（插件 + 订阅，当前部署）

### 3.1 为什么必须是 glibc 容器

插件宿主的 `target_triple()`（`plugin_host/rpc.rs`）对 Linux 一律返回
`{arch}-unknown-linux-gnu`。官方和本地插件都是 glibc 动态链接 ELF：

- 原生 musl 宿主：`execve` 找不到 `/lib/ld-linux-aarch64.so.1`，内核返回
  `ENOENT`（日志写成 `No such file or directory (os error 2)`）。
- Debian 容器：容器内 rootfs 有 glibc，插件正常启动。

宿主机是 musl 不影响容器内的 glibc。

> `build-docker-local.sh` 是 `FROM scratch` + musl 的轻量变体，体积约 35MB，
> **不支持 gnu 插件**。只要插件就必须用本节的 Debian/glibc 镜像，不要混用。

### 3.2 构建本地网关

按 §2.4 构建 `aarch64-unknown-linux-musl` 静态二进制。**不需要**为容器改成
glibc 构建；静态 musl 网关 + glibc 插件可以共存。

### 3.3 构建本地自定义插件（Agent2Providers）

来源固定为本地工作树：`D:\Ai\api\agent2api-dev\Agent2Providers`。
不要用官方干净克隆替代，否则会漏掉未提交的自定义改动。

```bash
cd D:/Ai/api/agent2api-dev/Agent2Providers
rustup target add aarch64-unknown-linux-gnu

cargo zigbuild --target aarch64-unknown-linux-gnu.2.36 --release \
  -p agent2api-providers --no-default-features \
  --features lobsterai,raccoon,minimax

node scripts/pack-subset.mjs \
  --only lobsterai,raccoon,minimax \
  --id agent2api-custom --version 1.1.0 \
  --target aarch64-unknown-linux-gnu \
  --out dist --skip-build
```

要点：

- `--target ...gnu.2.36` 固定 glibc ≤ Debian bookworm 的 2.36。
- 产物校验：`file` 应显示 `interpreter /lib/ld-linux-aarch64.so.1`。
- 包 id 固定 `agent2api-custom`，入口二进制名仍是 `agent2api-providers`。
- 本地包未签名；网关**手动安装**允许 unsigned，自动安装才要求签名。
- 当前自定义包包含 `lobsterai、raccoon、minimax`；以实际 `pack.json` 与
  `--only` 为准，不要假定名单永远不变。

产物：

```
D:\Ai\api\agent2api-dev\Agent2Providers\dist\
  agent2api-custom-1.1.0-aarch64-unknown-linux-gnu.zip
```

### 3.4 获取 Debian 基础镜像

路由器访问不了 Docker Hub 时，用可达的镜像源。已验证：

```sh
docker pull docker.m.daocloud.io/library/debian:bookworm-slim
docker tag docker.m.daocloud.io/library/debian:bookworm-slim debian:bookworm-slim
```

`docker.1ms.run` 也可达。Debian slim 里：

- 有 `kill`、`getent`、`sh`；
- 有 glibc 2.36；
- **没有** `/etc/ssl/certs/ca-certificates.crt`，必须从宿主拷入或安装 `ca-certificates`。

### 3.5 构建镜像

在路由器上铺构建上下文：

```sh
mkdir -p /tmp/a2a-glibc
cp /usr/sbin/agent2api-server /tmp/a2a-glibc/agent2api-server
cp -r /usr/share/agent2api/ui /tmp/a2a-glibc/ui
cp /etc/ssl/certs/ca-certificates.crt /tmp/a2a-glibc/
```

`/tmp/a2a-glibc/Dockerfile`：

```dockerfile
FROM debian:bookworm-slim
COPY ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY agent2api-server /usr/local/bin/agent2api-server
COPY ui /app/ui
ENV PATH=/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin \
    AGENT2API_HOST=0.0.0.0 \
    AGENT2API_PROXY_HOME=/data \
    AGENT2API_UI_DIR=/app/ui \
    AGENT2API_SELF_UPDATE=0 \
    TZ=CST-8
VOLUME ["/data"]
EXPOSE 3065
ENTRYPOINT ["/usr/local/bin/agent2api-server"]
```

构建：

```sh
docker build -t agent2api:local-glibc /tmp/a2a-glibc
```

参考：Debian base 97.2MB，最终镜像约 130MB（overlay2）。

### 3.6 安装官方插件与自定义插件

当前插件目录：

```
/data/plugins/agent2api-custom/1.1.0/          ← 本地构建，unsigned
/data/plugins/agent2api-providers/3.4.2/      ← 官方签名
/data/plugins/agent2api-web-providers/3.4.3/  ← 官方签名
/data/plugins/plugins.json
```

**顺序很重要**：ownership 按 `plugins.json` 中 `packs` 的登记顺序 first-wins。
先装 `agent2api-custom`，再装官方包，custom 才会接管
`lobsterai / raccoon / minimax`。只关闭官方包里这三家的开关**不会让位**。

推荐用独立种子实例安装，避免动生产库：

```sh
# 独立数据目录 + 独立端口；密码由操作者现场设置，不写进任何文件
docker run -d --name a2a-seed --network host --read-only \
  --tmpfs /tmp:size=64m -v /tmp/a2a-seed:/data \
  -e AGENT2API_PROXY_PORT=3068 \
  -e AGENT2API_ADMIN_USER=seed \
  -e AGENT2API_ADMIN_PASSWORD='<SEED_PASSWORD>' \
  -e AGENT2API_CAPTCHA_ENABLED=0 \
  agent2api:local-glibc
```

登录并安装（raw zip，`Content-Type: application/zip`）：

```sh
curl -s -c /tmp/a2a-cookies -H 'Content-Type: application/json' \
  -d '{"username":"seed","password":"<SEED_PASSWORD>"}' \
  http://127.0.0.1:3068/api/panel/login

curl -s -b /tmp/a2a-cookies --data-binary \
  @/tmp/agent2api-custom-1.1.0-aarch64-unknown-linux-gnu.zip \
  -H 'Content-Type: application/zip' \
  http://127.0.0.1:3068/api/plugins/install
```

官方包：

- 插件目录源是 `Agent2plugin/Agent2plugin`（`plugin_host/update.rs:INDEX_REPO`）。
- 设备能访问目录时，`autoInstallOfficial` 会自动装签名包；本次实测自动装了
  `agent2api-providers` 3.4.2 与 `agent2api-web-providers` 3.4.3。
- 目录不可达时，可在能访问的机器上下载官方 zip，再走同一个
  `/api/plugins/install`；**不要**用本地源码冒充官方签名包。
- 若连官方包都拿不到，可构建完整本地包（id 仍为 `agent2api-providers`，
  未签名、手动安装）作为兜底；但它不是官方签名包，升级与信任语义不同。

验收：

```sh
curl -s -b /tmp/a2a-cookies http://127.0.0.1:3068/api/plugins
```

关注 `target` 应为 `aarch64-unknown-linux-gnu`，`packs[].providers[].loaded`
为 true，日志里能看到：

```
Plugin 插件包「agent2api-custom」v1.1.0 已加载，3 家提供商可用
Plugin 插件包「agent2api-providers」v3.4.2 已加载，30 家提供商可用
Plugin 提供商 lobsterai 不归插件包「agent2api-providers」接管，跳过
Plugin 提供商 raccoon 不归插件包「agent2api-providers」接管，跳过
```

停止种子实例并把 `plugins/` 复制到生产数据目录，然后删除种子数据：

```sh
docker rm -f a2a-seed
rm -rf /tmp/a2a-seed
```

> 长期稳定：如果不想依赖"先装 custom"的顺序，可在
> `plugin_host/ownership.rs` 的 `owners_with()` 里加显式规则，把
> `lobsterai/raccoon/minimax` 绑定到启用的 `agent2api-custom`。本次部署
> 没有改这处代码，依赖的是登记顺序。

### 3.7 订阅内核 mihomo

内核不随包分发，`installed()` 只判断 `{data}/proxy-kernel/mihomo` 是否存在。

已验证路径：

```sh
mkdir -p /mnt/agent2api/proxy-kernel
# 在 PC 下载并校验后 scp -O 上传（路由器直连下载曾截断）
sha256sum mihomo.gz
# 期望 ba408b317080ee265c46cb923a50018c1b82cbd708551cdd46a1e3e307396187
gunzip -c mihomo.gz > /mnt/agent2api/proxy-kernel/mihomo
chmod 0755 /mnt/agent2api/proxy-kernel/mihomo
/mnt/agent2api/proxy-kernel/mihomo -v
```

本次版本：`Mihomo Meta v1.19.33 linux arm64`，解压后约 54.8MB。

订阅能力：

- 主内核与临时 sidecar 都只绑 `127.0.0.1` 的 mixed 端口；
- 不需要 TUN、iptables、`NET_ADMIN` 或 `--privileged`；
- 订阅链接在面板里添加，节点监听端口默认 19100–19200；
- 容器内使用 `/tmp/agent2api-egress-*`，建议给容器私有 tmpfs。

### 3.8 数据迁移与切换

先停原生服务并备份：

```sh
/etc/init.d/agent2api stop
/etc/init.d/agent2api disable
BAK=/mnt/agent2api.bak-$(date +%Y%m%d-%H%M)
cp -a /mnt/agent2api "$BAK"
```

把原生文件移入备份，**注意 init 与 UCI 配置同名，必须改名为可区分**：

```sh
mkdir -p "$BAK/native"
mv /usr/sbin/agent2api-server "$BAK/native/agent2api-server"
mv /etc/init.d/agent2api      "$BAK/native/agent2api.init"
mv /etc/config/agent2api      "$BAK/native/agent2api.config"
mv /usr/share/agent2api       "$BAK/native/usr-share-agent2api"
rm -f /etc/rc.d/*agent2api*
```

把种子实例的插件复制进生产数据目录：

```sh
rm -rf /mnt/agent2api/plugins
cp -a /tmp/a2a-seed/plugins /mnt/agent2api/plugins
```

### 3.9 数据分区与 Docker data-root（本次部署已执行）

设备 eMMC 是 115.2GiB，但出厂只用了约 3GiB：`p18` 是 rootfs（squashfs
143.5MB + F2FS overlay 1.86GB 偏移），`p25` log 300M，`p26` swap 512M，
其余 **112GiB 空闲**。`/overlay` 是 p18 内的 loop，不能简单扩容；用空闲区
新建 p27 更稳。

本次步骤（已执行）：

```sh
# 0) 备份 GPT（parted 报告备份表在旧位置，先留原始头/尾）
SECTORS=$(cat /sys/block/mmcblk0/size)
dd if=/dev/mmcblk0 of=$BAK/gpt-head.bin bs=512 count=34
dd if=/dev/mmcblk0 of=$BAK/gpt-tail.bin bs=512 skip=$((SECTORS-33)) count=33

# 1) 修复备份 GPT + 在空闲区建 p27
parted -s -f /dev/mmcblk0 unit s print
parted -s -f -a optimal /dev/mmcblk0 mkpart data ext4 3GiB 100%
partprobe /dev/mmcblk0
mkfs.ext4 -L agent2api -m 0 /dev/mmcblk0p27
blkid /dev/mmcblk0p27     # 记下 UUID

# 2) 显式 ext4 挂载；不要用裸 mount（会先试 NTFS 并报
#    "NTFS signature is missing"，但实际可能已挂上，状态容易误判）
mkdir -p /mnt/newdata
mount -t ext4 /dev/mmcblk0p27 /mnt/newdata
cp -a /mnt/agent2api/. /mnt/newdata/
sync
umount /mnt/newdata

# 3) 切换挂载点（不要 rm -rf 一个挂载点：那会删掉挂载盘里的内容）
mv /mnt/agent2api /mnt/agent2api.old
mkdir /mnt/agent2api
mount -t ext4 /dev/mmcblk0p27 /mnt/agent2api
```

写入 fstab（开机自动挂载）：

```sh
uci add fstab mount
uci set fstab.@mount[-1].target='/mnt/agent2api'
uci set fstab.@mount[-1].uuid='<p27 UUID>'
uci set fstab.@mount[-1].options='rw,noatime'
uci set fstab.@mount[-1].enabled='1'
uci commit fstab
```

迁移 Docker data-root：

```sh
docker stop agent2api
/etc/init.d/dockerd stop
mkdir -p /mnt/agent2api/docker
cp -a /opt/docker/. /mnt/agent2api/docker/
uci set dockerd.globals.data_root='/mnt/agent2api/docker/'
uci commit dockerd
/etc/init.d/dockerd start
```

**关键坑：存储驱动不匹配。** 新 data-root 在 ext4 上时 Docker 会自动选
`overlay2`，而旧 `/opt/docker` 是 `vfs`。把 vfs 数据复制进 overlay2 根后，
`docker info` 会显示 `images=0 containers=0`。两种处理：

- 强制 `storage_driver vfs`：保留旧镜像/容器，但 vfs 整层复制、更慢；
- 在新 data-root 下按 §3.5 重新 `build` 镜像、按 §3.10 重建容器（当前采用，
  数据目录 `/mnt/agent2api` 不变）。

迁移完成后 `mount` 里会出现一条
`/dev/mmcblk0p27 on /mnt/agent2api/docker`（root 为 `/docker` 的 bind），
这是 Docker data-root 的绑定挂载，不是重复文件系统。

### 3.10 启动容器

当前可用配置（**host 网络**）：

```sh
docker run -d --name agent2api \
  --restart unless-stopped \
  --network host \
  --read-only --tmpfs /tmp:size=128m \
  --cap-drop ALL --security-opt no-new-privileges \
  --pids-limit 2048 --memory 1g \
  -v /mnt/agent2api:/data \
  -e TZ=CST-8 -e GOMEMLIMIT=256MiB -e GOGC=50 \
  agent2api:local-glibc
```

为什么用 host 网络：

- bridge + `-p 3065:3065` 时 `docker-proxy` 监听正常，但 fw4 的 forward 链
  会把 DNAT 到 `172.17.0.2` 的流量 reject，局域网访问超时。
- host 网络端口直绑宿主，局域网正常，插件/mihomo 的 127.0.0.1 监听也正常。
- 代价：失去独立网络命名空间；文件系统、PID、capabilities、资源限制仍隔离。
- 如果一定要 bridge，需要给 fw4 增加 docker 区域/转发规则；**不要**为此
  关闭整个防火墙。

Docker 自启：OpenWrt 的 init 脚本名是 **`dockerd`**，不是 `docker`：

```sh
/etc/init.d/dockerd enable
ls -l /etc/rc.d/S*dockerd
```

容器 `--restart unless-stopped` 会在 dockerd 启动后自动拉起。

### 3.11 容器验收

```sh
docker ps --filter name=agent2api
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3065/health
curl -s -o /dev/null -w '%{http_code}\n' http://<ROUTER_IP>:3065/health
docker logs agent2api 2>&1 | grep -E '已加载|不归插件包'
docker exec agent2api /data/proxy-kernel/mihomo -v
docker stats --no-stream agent2api
docker inspect agent2api --format \
  'Net={{.HostConfig.NetworkMode}} Readonly={{.HostConfig.ReadonlyRootfs}} \
   Restart={{.HostConfig.RestartPolicy.Name}} Mem={{.HostConfig.Memory}}'
```

本次实测：健康检查 200（LAN 约 7.7ms），插件加载后容器 cgroup 约 331MiB / 1GiB，
三个插件包全部加载，重启后仍正常。

重启验收（已执行，2026-11-08）：

```sh
uptime
mount | grep mmcblk0p27
docker ps --filter name=agent2api
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3065/health
docker logs agent2api 2>&1 | grep -E '已加载|不归插件包'
```

期望：p27 自动挂到 `/mnt/agent2api`（`rw,noatime`）、dockerd 自启、容器
`Up`、health 200、custom 3 家 + official 30 家 + web 4 家。本次重启后均满足。

dockerd 启动时的两条 warning 可以忽略：

```
WARNING: No swap limit support
WARNING: bridge-nf-call-iptables is disabled
```

前者只表示 swap 记账未开（`--memory` 仍然生效）；后者是 bridge 过滤，
当前 host 网络不使用 bridge，不影响服务。不要为此改内核或关防火墙。

### 3.12 容器回退到原生

```sh
docker rm -f agent2api
BAK=/mnt/agent2api.bak-<YYYYMMDD-HHMM>

cp -a "$BAK/native/agent2api-server" /usr/sbin/agent2api-server
cp -a "$BAK/native/agent2api.init"   /etc/init.d/agent2api
cp -a "$BAK/native/agent2api.config" /etc/config/agent2api
cp -a "$BAK/native/usr-share-agent2api" /usr/share/agent2api
chmod 0755 /usr/sbin/agent2api-server /etc/init.d/agent2api

mv /mnt/agent2api /mnt/agent2api.container
cp -a "$BAK" /mnt/agent2api
/etc/init.d/agent2api enable
/etc/init.d/agent2api start
```

注意：容器数据里含 gnu 插件，原生 musl 服务启动后会报插件不可用；
要完全回到切换前状态，使用备份数据。

---

## 4. 已知问题（当前版本 3.4.2）

### 4.1 插件 `No such file or directory (os error 2)`

不是文件没下载，而是 glibc 插件在 musl 宿主上找不到 ELF 解释器。
处理：用形态 B（Debian 容器），不要在原生 musl 上装 gnu 插件。

### 4.2 插件自动检查每 10 秒刷日志

`pluginUpdates.autoCheck` 默认 true 时，官方包不可用会每 10 秒重试。
OpenWrt logd 只有 128KB，会被冲掉。
处理：面板「设置 → 更新」关闭「自动检查更新」（同时暂停插件自动更新），
或在插件设置里单独关闭。

### 4.3 Clash 出口探测日志

```
[Update] Clash 出口不可用（未找到 Clash Verge 配置），仅用直连
```

路由器上没有 Clash Verge，更新检查按设计降级为直连；关闭自动检查后消失。

### 4.4 日志时间戳是 UTC

应用日志前缀由 `logging.rs` 的 `Utc` 生成，syslog 是本地时间。差 8 小时正常。

### 4.5 Linux 下 `AGENT2API_LOG_FILE` 不生效

`init_file_sink()` 只在 Windows 服务分支调用。原生走 logd，容器走
`docker logs`。需要文件日志得改代码或另做重定向。

### 4.6 官方插件目录不可达

`plugin_host/update.rs` 的索引仓库是 `Agent2plugin/Agent2plugin`。
设备访问不了 `api.github.com` 时目录会失败。处理：在可达环境下载官方 zip
后手动安装；不要用本地源码冒充官方签名包。

容器日志还会出现：

```
[Update] 经 直连 访问官方源失败：连接 GitHub 源超时
```

这是更新检查的降级日志，不影响转发、插件运行和订阅。

### 4.7 数据目录与 overlay

当前已把 `/mnt/agent2api` 与 Docker data-root 迁到 p27 ext4（112GiB），
overlay 只剩约 349MB。换设备或重装时先按 §3.9 建分区；不要把数据库放
`/var`（tmpfs）或 overlay。

### 4.8 存储驱动与 data-root

新 data-root 在 ext4 上会自动选 `overlay2`；旧 `/opt/docker` 是 `vfs`。
把 vfs 数据复制进 overlay2 根会出现 `images=0 containers=0`（驱动不匹配）。
保留旧状态可强制 `storage_driver vfs`；当前部署选择在新 data-root 下重新
build 镜像并重建容器，使用 overlay2。

---

## 5. 安全与凭据（硬性要求）

- **本文档与仓库内不得出现**：私钥、密码、token、API Key、SSH 指纹、真实 IP。
  一律用 `<ROUTER_IP>` / `<SEED_PASSWORD>` 占位。
- 登录方式优先临时公钥：操作者在路由器上把公钥加入
  `/etc/dropbear/authorized_keys`（或 `/root/.ssh/authorized_keys`），
  完成后删除该行，收回权限。
- 不要用 `sshpass` 或把密码写进命令行/脚本；密码会进 shell 历史与进程列表。
- 种子实例的管理员密码只作为环境变量现场传入，**不要写进文档、仓库或镜像**；
  种子数据复制完立即删除。
- 生产管理员密码与网关 API Key 不要写进任何提交文件；`/etc/agent2api.env`
  必须 `chmod 600`（原生形态）。
- `/data` 里有数据库、账号凭据、插件和内核状态；不要提交、不要随意外传。

---

## 6. 故障排查速查

| 现象 | 原因 | 处理 |
|---|---|---|
| `scp: /usr/libexec/sftp-server: not found` | dropbear 无 sftp | 用 `scp -O` 或 ssh 管道 |
| `./install.sh: not found` | tar 丢了可执行位 | `sh ./install.sh` |
| `install: not found` | BusyBox 无 install | 保持脚本里的 `cp + chmod` |
| 插件 `os error 2` | musl 宿主无 glibc 解释器 | 用 Debian 容器（§3） |
| 3065 容器内通、LAN 不通 | fw4 forward 拒绝 bridge DNAT | 用 `--network host`，或补 fw4 规则 |
| Docker 开机不自启 | init 脚本名是 `dockerd` | `/etc/init.d/dockerd enable` |
| 插件顺序导致本地实现被遮 | ownership first-wins | 先装 custom，再装官方；或改 ownership |
| 官方目录拉取失败 | `api.github.com` 不可达 | 手动下载官方 zip 安装 |
| 内核下载失败 | GitHub 不可达 | 预置 mihomo（§3.7） |
| `mount: NTFS signature is missing` | 裸 mount 自动探测走了 NTFS | 用 `mount -t ext4`，并用 `mount` 确认真的挂上 |
| `parted: backup GPT table is corrupt` | 备份 GPT 不在磁盘末尾 | `parted -s -f` 自动修复；先 `dd` 备份 GPT 头/尾 |
| 迁移 data-root 后 `images=0` | 新根是 overlay2、旧数据是 vfs | 强制 vfs，或重建镜像/容器（§3.9） |
| 误删挂载点内容 | `rm -rf` 了挂载点 | 先 `umount` 再删目录；不要在挂载点上 `rm -rf` |
| dockerd 警告 `No swap limit` / `bridge-nf-call-iptables` | swap 记账与 bridge 过滤未开 | host 网络下无害，忽略；不要改内核或关防火墙 |
| 面板 404 | `ui/` 没装或路径错 | 检查 `AGENT2API_UI_DIR` |
| 升级后起不来 | 误用了 glibc 包 | 重新跑 §2.4 的 musl 构建 |

---

## 7. 本次已验证记录（供对照）

| 项 | 值 |
|---|---|
| 设备 | `aarch64_cortex-a53`，ImmortalWRT SNAPSHOT，kernel 6.12.x |
| 网关形态 | Debian bookworm 容器 + 本地 musl 静态二进制 + 本地 UI |
| 镜像 | `agent2api:local-glibc`，130MB（Debian base 97.2MB） |
| 网关二进制 | 16,885,056 B，静态、stripped、无 PT_INTERP/PT_DYNAMIC |
| 插件目标 | `aarch64-unknown-linux-gnu`，glibc 2.36 |
| 自定义插件 | `agent2api-custom` 1.1.0（unsigned），3 家 |
| 官方插件 | `agent2api-providers` 3.4.2（30 家）、`agent2api-web-providers` 3.4.3（4 家） |
| 插件归属 | lobsterai / raccoon / minimax 由 custom 接管 |
| mihomo | v1.19.33 linux arm64，54.8MB，sha256 与 pin 一致 |
| 容器 | host 网络、只读根、cap-drop ALL、pids 2048、memory 1g |
| Docker | `overlay2`，data-root `/mnt/agent2api/docker` |
| 存储 | `/dev/mmcblk0p27` ext4 112GiB；应用 77.7MB + Docker 约 271MB，已用 215.7MB，剩 109.7G |
| overlay | 349.1MB / 1.9G（18%），可用 1.5G |
| 健康检查 | LAN `/health` 200，约 7.7ms；面板 302 到登录 |
| 内存 | 容器 cgroup 331MiB / 1GiB；宿主 available 约 1.49GiB |
| 数据 | `/mnt/agent2api` 约 77.7MB；备份约 86.9MB |
| 自启 | `/etc/rc.d/S99dockerd` + 容器 `unless-stopped`；p27 由 fstab 自动挂载（**已重启验证**） |
| 重启验收 | 2026-11-08：p27 自动挂载、dockerd 自启、容器 Up、health 200、三个插件包恢复、数据完整 |
| 未验证 | 真实订阅链接（需操作者提供） |
