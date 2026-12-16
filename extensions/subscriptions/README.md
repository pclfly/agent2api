# 订阅控制面

Python 3.9+，仅标准库。负责“取订阅、认节点、校验内核工件”，**不注入转发**：
本工具不修改 Server 配置、不启动内核、不把节点写进 `/v1` 路径。要让订阅真正
影响出站，需要宿主侧的路由来源接缝（见 `extensions/README.md`）。

```powershell
python -I -B sync.py parse --in body.txt --out out [--emit-sidecar generated.json --group sub-a]
python -I -B sync.py fetch --state state.json --out out [--allow-local-http] [--store-raw]
python -I -B sync.py verify --file kernel --sha256 <64位小写hex>
python -I -B test_sync.py
```

`--emit-sidecar` 另写一份**含凭据**的 sidecar 节点文件（0600，原子替换），只包含
`http/https/socks5/socks5h` 节点；`nodes.json` 与标准输出始终只有
`credentialSha256`。`ss/vmess/trojan/vless/anytls/hysteria2` 需要内核转成本地端口，不进入该文件。

## 代理内核（节点监听端口）

订阅页顶部的“代理内核”卡片管理 mihomo：

- **端口区间**：内核设置里填起始/结束端口（默认 `19100`–`19200`）。
- **手动监听**：默认不监听任何节点；在“节点”弹窗里勾选需要的节点并保存，
  才会为它们分配 `127.0.0.1` 的 mixed 端口。端口显示在卡片上，导出时直接写入
  `generated-nodes.json`，route-sidecar 无需再区分节点协议。
- **内核文件**：可填本机 `mihomo` 可执行文件路径；下载地址留空时自动下载官方
  mihomo v1.19.33 对应平台压缩包，校验 sha256 后解压安装。
- **启动/停止/重启/删除**：状态、PID、版本、监听节点数都在卡片上。
- Clash/mihomo YAML 订阅的原始 `proxies` 块会原样交给内核，保留 `ws-opts` /
  `grpc-opts` / `reality-opts` / `alpn` 等嵌套字段；URI 节点列表会先转换成
  `clash.yaml` 再交给内核，不支持的协议类型仍按条跳过。
- 测速地址与超时可在内核设置里调整（默认 `http://www.gstatic.com/generate_204`、
  5000 毫秒，范围 1000–15000 毫秒）；节点测速和监听端口探测使用同一套设置。
- **监听节点故障切换**：内核每 60 秒按上面的测速设置巡检已监听节点。原节点连续
  3 次失败时，它的本地监听端口会自动改由其他健康节点承载（优先未监听且未禁用的
  节点，端口不变，账号无需改配置）；备用节点连续 3 次失败时继续换下一个健康节点。
  原节点连续 2 次测速成功后自动切回原节点。切换状态随 `state.json` 持久化，重启
  内核后保留，直到原节点恢复或该节点被取消监听。
- 在线订阅每 24 小时自动刷新；刷新后若内核在运行会自动重启加载新节点。
- “节点名过滤词”命中的节点不会进入内核，也不会导出。

## 运行依赖

- **Node.js 18+**：同步器 `sync.mjs`、管理进程 `web/server.mjs` 和 `route-sidecar` 都是 Node，
  不再需要 Python。
- `sync.py` 保留为历史参考实现，管理进程不会调用它；新部署不要依赖 Python。
- 官方 Server 二进制不内置 Node，也不自动携带 `extensions/` 目录；换机器或软路由
  部署时把本目录一并复制过去即可。

## 管理入口（官方侧边栏，宿主自动启动）

headless server 启动时会自动拉起本目录的管理进程：

- 随机令牌写入 `<AGENT2API_PROXY_HOME>/subscriptions/manager.token`（0600）；
- 监听 `127.0.0.1` 的随机空闲端口；
- 页面通过同一网关的受保护接口 `/api/subscriptions/manage` 取得地址与令牌，
  打开“转发链路 → 订阅管理”即自动连接，无需手填。

可用环境变量覆盖：

| 变量 | 作用 |
|---|---|
| `AGENT2API_SUBSCRIPTIONS_MANAGER=off` | 不启动 sidecar |
| `AGENT2API_SUBSCRIPTIONS_MANAGER=<server.mjs 路径>` | 指定脚本位置 |
| `AGENT2API_NODE=<node 路径>` | 指定 Node 可执行文件 |

页面是**原生 DOM**（无 iframe）：卡片列表、启用开关、新建/编辑、强制刷新、
同步全部、删除、导出；支持链接订阅和本地文件（YAML / 节点列表，最大 4 MiB），
每条订阅可查看解析出的节点（协议/名称/地址/端口/凭据哈希）。浏览器支持
`BarcodeDetector` 时可从二维码导入链接。停用的订阅不会写入导出文件。
内核由 `route-sidecar` 监管，此页不重复下载。

单独调试管理进程仍可手工运行：

```powershell
node web/server.mjs --data .\data --token-file .\seam.token --port 18081
```

导出写到 `<data>/generated-nodes.json`，在 route-sidecar 配置里用
`"nodesFile": "<data>/generated-nodes.json"` 引入即可；sidecar 重启后生效。
管理 API 只监听 loopback，必须 Bearer token；令牌不进 URL。
若网关通过 https 反代访问，浏览器会拦截页面到 `http://127.0.0.1` 的请求：
此时用 `http://127.0.0.1:<网关端口>` 直接打开面板。

**取数约束**：只允许 `https`；`--allow-local-http` 只对 `127.0.0.1`/`::1`/`localhost`
生效，供离线测试。主机必须在 `state.json` 的 `allowHosts` 里（可填主机本身或父域，如 `example.com` 覆盖 `sub.example.com`）；URL 不得内嵌账号密码（`user:pass@`）；查询串与片段照常保留；不跟随跨源重定向；不读错误响应正文；正文上限 4 MiB、节点上限 1000。

**解析**（`sync.mjs` 与历史 `sync.py` 行为一致）：接受三种正文：明文节点行、整段 base64 包裹、Clash YAML（含 base64 包裹
的 YAML）。Clash 读取顶层 `proxies:` 的 `http/https/socks5/ss/vmess/trojan/vless/anytls/hysteria2`，
不依赖 PyYAML；`proxy-groups`/`rules` 等其它键忽略，不支持的代理类型逐条跳过。
节点列表识别 `ss`（SIP002 与整体 base64 两种）、`vmess`（base64 JSON）、`trojan`、
`vless`、`anytls`、`hysteria2`（含 `hy2` 别名）。无法确定结构的行跳过并记行号，不猜格式；空订阅整份拒绝，避免用空结果
覆盖现有清单。

**凭据**：标准输出与 `nodes.json` 只有 `credentialSha256` 与稳定 `id`，永远不含
密码/UUID。只有显式 `--store-raw` 才额外写 `nodes.secret.txt`（POSIX 0600，原子替换），
供后续接缝读取；不需要就完全不留原文。

**输出**：`nodes.json` 含 `nodes[]`、`counts{parsed,skipped,duplicates}`、
`skippedLines[]`，按 `scheme/host/port/id` 排序，可重复运行得到相同字节。
