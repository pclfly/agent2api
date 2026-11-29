# Agent2API 3.6.1 OpenWrt feed（离线配方）

这是一个可独立拷贝给 OpenWrt SDK 的 `package/agent2api` 配方。它不从仓库、私有目录或网络取文件，不下载内核，不包含预编译二进制；操作者必须显式提供同一官方宿主发布的 **3.6.1 静态 Linux ELF**、网页资源目录和离线可信构建记录。

## 1. 输入与信任边界

输入只有三项：

- `--server`：目标 `aarch64` 或 `x86_64` 的 64 位小端静态 ELF；脚本只读取，不执行。
- `--ui`：对应宿主版本的网页目录。内置 `ui-3.6.1-manifest.json` 固定来源提交 `c176df7c...`、169 个文件、每个文件的大小和 SHA-256；额外文件、缺失文件、软链、重解析点和内容漂移全部拒绝。
- `--trusted-release`：由操作者在可信离线渠道取得的 JSON：

```json
{"name":"agent2api-server","version":"3.6.1","arch":"aarch64","source_commit":"c176df7c63d51825f0ec841a618773d69584af12","sha256":"<server-sha256>"}
```

`sha256` 必须精确匹配输入 ELF；版本字符串不能替代摘要。记录本身不是签名，发布前仍需由操作者从官方发布校验渠道核对记录来源。没有真实、匹配的摘要记录时，本配方**不具备发布资格**。

## 2. 生成独立 feed

在本目录执行（Python 3.10+，不需要网络）：

```sh
python3 stage_sdk.py stage \
  --sdk /path/to/openwrt-sdk \
  --server /path/to/agent2api-server-3.6.1-linux-aarch64-musl \
  --ui /path/to/ui-3.6.1 \
  --trusted-release /path/to/agent2api-server-3.6.1.aarch64.release.json
```

输出为 SDK 内新的 `package/agent2api/`。写入采用独占创建；目标已存在、目标路径含软链/重解析点或 SDK 架构不匹配时停止，不覆盖任何文件。配方目录只显式复制 `Makefile`、`stage_sdk.py`、两个服务文件、版本锁清单、`prebuilt/agent2api-server`、`prebuilt/release.json` 和清单内 UI 文件。

> 此入口不触碰 Git，不连接网络，不运行 server，不启动服务。

## 3. 离线打包

在**与固件同代**的 SDK 中执行：

```sh
make package/agent2api/compile V=s
```

配方在 `Package/agent2api/install` 阶段再次读取和校验 `release.json`、server SHA-256、ELF 架构/静态属性、UI 完整清单和内容摘要，然后只写 SDK 为当前架构/3.6.1 创建的包构造目录。构造目录必须位于 `build_dir/target-<arch>*/agent2api-3.6.1/` 下的 `.pkgdir`、`ipkg-install` 或架构包目录；非空、软链、越界路径和已有同名文件拒绝覆盖。

server 含 ELF，配方**不设置 `PKGARCH:=all`**；SDK 会按目标架构生成包。配方不编译 Rust、不下载源码、不下载或安装 mihomo。

## 4. 安装后的默认安全行为

- 首次安装 `enabled=0`，不会自动启动；启用前应确认数据挂载。
- 默认 `127.0.0.1:3065`，不改防火墙；拒绝 `0.0.0.0`、IPv6 通配地址和非法地址。远程绑定只接受具体 IPv4，并要求 `/etc/agent2api.env` 中预置管理员账号与明文密码/合法 bcrypt 哈希。
- `/etc/config/agent2api` 是 root:root、0600；敏感环境文件必须是 root:root、0600 的普通文件，禁止 shell `source`，只接受四个明确键。
- 服务以 feed 声明的 `agent2api` 用户/组运行；数据目录只能是专用 `/mnt/.../agent2api` 或 `/srv/.../agent2api` 叶目录，父目录必须是 root 所有且不对组/其它用户可写。已有目录只核验 owner/mode，不递归 chmod/chown；新目录以 0700 创建并交给服务用户。
- `AGENT2API_SELF_UPDATE=0`、`AGENT2API_SYSTEMD_UPDATE=0`、`AGENT2API_ALLOW_NO_KEY=0` 固定注入；图片缓存默认各 24 MiB；procd 限制 `nofile=8192` 并设置有限重启退避。
- 配方不写入订阅、账号、数据库、日志或代理内核。停止行为交给 procd，不使用 `killall` 或跨实例临时目录 glob。

## 5. 离线测试

不需要 OpenWrt SDK、Rust、真实二进制、账号数据或网络：

```sh
python3 -I -B tests/test_offline.py
```

测试会构造 mock SDK、mock ELF、mock UI 和构造目录，覆盖正常布局以及拒绝版本/提交/架构/摘要不符、动态 ELF、UI 漂移/额外文件/软链、重复 JSON 键、SDK 越界目标、覆盖既有文件、非安全服务身份/权限、非回环无管理员、凭据文件错误权限、挂载未就绪等路径。`tests/check-init.sh` 只 source 函数并替换 `procd`/`config` 为 mock，绝不运行网关。

## 6. 尚需真实环境验证

本轮只完成离线源码和 mock 验证，以下不能宣称已通过：

1. 对应 OpenWrt SDK 的 `make package/agent2api/compile V=s`，包括 `USERID` 用户/组生成、`python3` 在 SDK host 环境的可用性和 `.ipk`/`.apk` 元数据；
2. 目标固件上真实 procd 的 `user/group`、UCI 权限、外置挂载时序、资源限制和服务停止回收；
3. 真实 3.6.1 官方 server 的离线 SHA-256、目标架构 ELF 与同版本 UI 清单的逐项匹配；
4. 真实路由器上的健康检查、面板登录、上游账号/订阅和 mihomo（本配方不携带也不测试它们）。

在第 3 项完成前不要上传或发布包；在第 1、2 项完成前不要安装到设备。
