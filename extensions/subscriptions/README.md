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
`credentialSha256`。`ss/vmess/trojan/vless` 需要内核转成本地端口，不进入该文件。

## 运行依赖

- **Node.js 18+**：官方侧边栏的管理进程（`web/server.mjs`）和 `route-sidecar` 都是 Node。
- **Python 3.8+**：`sync.py` 只使用标准库，无第三方包。Windows 默认执行 `python`，
  Linux/OpenWrt 默认执行 `python3`；可用 `AGENT2API_PYTHON` 指定解释器路径。
- 官方 Server 二进制本身不内置 Node/Python，也不自动携带 `extensions/` 目录；
  换机器或软路由部署时要把本目录一并复制过去，或只搬 `generated-nodes.json`。

不想在目标机装 Python 时：

1. 在主力机同步并导出 `generated-nodes.json`，把该文件复制到目标机，
   `route-sidecar` 的 `nodesFile` 指向它即可（目标机只需 Node 跑 sidecar）；
2. 或把 `sync.py` 换成 Node 实现（当前未提供），整个外挂就只需要 Node。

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
删除、导出；停用的订阅不会写入导出文件。内核由 `route-sidecar` 监管，
此页不重复下载。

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
生效，供离线测试。主机必须在 `state.json` 的 `allowHosts` 里（可填主机本身或父域，如 `example.com` 覆盖 `sub.example.com`）；URL 不得内嵌凭据、
查询串或片段；不跟随跨源重定向；不读错误响应正文；正文上限 4 MiB、节点上限 1000。

**解析**：接受三种正文：明文节点行、整段 base64 包裹、Clash YAML（含 base64 包裹
的 YAML）。Clash 读取顶层 `proxies:` 的 `http/https/socks5/ss/vmess/trojan/vless`，
不依赖 PyYAML；`proxy-groups`/`rules` 等其它键忽略，不支持的代理类型逐条跳过。
节点列表识别 `ss`（SIP002 与整体 base64 两种）、`vmess`（base64 JSON）、`trojan`、
`vless`。无法确定结构的行跳过并记行号，不猜格式；空订阅整份拒绝，避免用空结果
覆盖现有清单。

**凭据**：标准输出与 `nodes.json` 只有 `credentialSha256` 与稳定 `id`，永远不含
密码/UUID。只有显式 `--store-raw` 才额外写 `nodes.secret.txt`（POSIX 0600，原子替换），
供后续接缝读取；不需要就完全不留原文。

**输出**：`nodes.json` 含 `nodes[]`、`counts{parsed,skipped,duplicates}`、
`skippedLines[]`，按 `scheme/host/port/id` 排序，可重复运行得到相同字节。
