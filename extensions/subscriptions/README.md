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

## 管理入口（官方侧边栏 + 独立页）

```powershell
# token 文件必须只有属主可读
node web/server.mjs --data .\data --token-file .\seam.token --port 18081
```

官方侧边栏“转发链路 → 订阅管理”是**原生页面**（无 iframe），直接调用这个进程的
API：填管理地址与令牌后可增删订阅、同步、导出。也可以直接打开
`http://127.0.0.1:18081` 使用同一套接口。

导出写到 `<data>/generated-nodes.json`，在 route-sidecar 配置里用
`"nodesFile": "<data>/generated-nodes.json"` 引入即可；sidecar 重启后生效。
页面只监听 loopback，API 要 Bearer token；令牌存 sessionStorage，不进 URL。
API 对任意来源放行 CORS（无 Cookie），但缺少令牌仍然拒绝，因此放行来源不等于放行操作。
若网关通过 https 反代访问，浏览器会拦截到 http sidecar 的混合内容；此时用
`http://127.0.0.1:<端口>` 直接打开面板，或让 sidecar 也走同一层反代。

**取数约束**：只允许 `https`；`--allow-local-http` 只对 `127.0.0.1`/`::1`/`localhost`
生效，供离线测试。主机必须在 `state.json` 的 `allowHosts` 里；URL 不得内嵌凭据、
查询串或片段；不跟随跨源重定向；不读错误响应正文；正文上限 4 MiB、节点上限 1000。

**解析**：明文行或整段 base64 包裹都接受；识别 `ss`（SIP002 与整体 base64 两种）、
`vmess`（base64 JSON）、`trojan`、`vless`。无法确定结构的行跳过并记行号，不猜格式。
空订阅整份拒绝，避免用空结果覆盖现有清单。

**凭据**：标准输出与 `nodes.json` 只有 `credentialSha256` 与稳定 `id`，永远不含
密码/UUID。只有显式 `--store-raw` 才额外写 `nodes.secret.txt`（POSIX 0600，原子替换），
供后续接缝读取；不需要就完全不留原文。

**输出**：`nodes.json` 含 `nodes[]`、`counts{parsed,skipped,duplicates}`、
`skippedLines[]`，按 `scheme/host/port/id` 排序，可重复运行得到相同字节。
