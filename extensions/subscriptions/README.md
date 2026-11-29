# 订阅控制面

Python 3.9+，仅标准库。负责“取订阅、认节点、校验内核工件”，**不注入转发**：
本工具不修改 Server 配置、不启动内核、不把节点写进 `/v1` 路径。要让订阅真正
影响出站，需要宿主侧的路由来源接缝（见 `extensions/README.md`）。

```powershell
python -I -B sync.py parse --in body.txt --out out
python -I -B sync.py fetch --state state.json --out out [--allow-local-http] [--store-raw]
python -I -B sync.py verify --file kernel --sha256 <64位小写hex>
python -I -B test_sync.py
```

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
