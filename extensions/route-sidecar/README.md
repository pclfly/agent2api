# 路由候选 sidecar（参考实现）

Node 18.2+，零依赖。按 `docs/route-seam-design.md` 的契约回答“哪些节点可用、按什么
顺序”，**不接触**请求正文、目标 URL 或上游凭证；最终放行仍由宿主校验。

它把 C 档三项语义从宿主搬到了 sidecar，官方 Server 不需要再加调度代码：

| 语义 | 实现位置 | 说明 |
|---|---|---|
| 全局优先级错开 | `policy.mjs::accountRank` / `orderNodes` | `(priority, accountRef)` 稳定排序求 rank，在**每个梯队内部**旋转起点；rank 来自排序，不是 id 哈希 |
| 主备去重 | `policy.mjs::identity` / `dedupe` | 同一 `group`（缺省 `host:port`）只能占一个槽位；主备必然不同底层节点 |
| 临时槽位 | `Scheduler` + `sweep()` | `cold` 节点每账号 2 个、全局 16 个；空闲 15 分钟进入 dormant 并释放，真实请求到达才唤醒 |
| 健康探测 | `health.mjs` | TCP 就绪探测；连续失败达阈值才下线，成功立即恢复；失败节点冷却，避免每轮打坏节点 |
| 内核生命周期 | `kernel.mjs` | 先校验工件 sha256 再启动（`shell:false`）；等端口就绪；空闲回收；主动停止不算失败，可再次拉起 |

## 运行

```powershell
$env:AGENT2API_ROUTE_SEAM_URL = 'http://127.0.0.1:18080'
# 宿主侧还需要：TOKEN_FILE、ALLOW_HOSTS、可选 ALLOW_CIDRS
node sidecar.mjs --config config.example.json
```

配置必须只有属主可读（POSIX 0600）；token 文件同样。`accountRef` 是宿主发来的
账号标识：`sha256(account id)` 的前 16 位十六进制，账号的 `priority` 需要与宿主
一致（错开只影响顺序，不一致不会造成错误路由）。

## 接口

- `POST /route/select`：`{requestId, attempt, exclusions, provider, model, accountRef}` →
  `{decision:"route", candidates:[主用, 备用]}` 或 `{decision:"deny", reason}`。
- `POST /route/release`：`{requestId}` → `{ok:true, released}`；重复调用返回 false。
- `GET /health`：节点数、冷槽占用、在途请求、休眠账号数；不含任何地址或凭证。

候选字段与宿主契约一致：`nodeId/protocol/host/port/username/password/ready/leaseMs/
nonDirect/generation`。`nonDirect` 为 true 时，宿主会在这个节点之上叠加**宿主自己的
系统上游**（双跳第二跳不由 sidecar 指定）。

## 失败语义

- 无候选、全部被排除、容量或预算不足 → `deny`；宿主必须直接失败，不回退直连。
- 主用计入在途；备用是热备不占并发。宿主若因主用校验失败改用备用，下次 select 会
  带上 `exclusions` 重新取一对。
- 释放失败由租约 TTL 与 sweep 兜底；dormant 只影响冷槽，不影响 resident/manual。

`nodesFile` 会与 `nodes` 合并（同 id 视为重复并拒绝启动），用于引入
`extensions/subscriptions` 导出的订阅节点；文件由管理页以 0600 写出。
节点若带 `kernel: "k1"`，就绪状态由监管器维护；`cold` 与 `kernel` 可组合。
内核进程只在工件哈希匹配时启动，失败只报 `failed`，不会回退直连。

测试：`node --test`（21 项，含真实 HTTP 契约、容量、休眠唤醒、健康探测与内核启停）。
