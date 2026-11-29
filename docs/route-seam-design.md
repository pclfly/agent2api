# 路由接缝设计（v1）

目标：让"候选节点从哪来"变成可替换的数据源，同时把**决定权**留在宿主。
官方源码只加 1 行模块声明 + 2 处调用；新增实现全部放在
`desktop-tauri/src-tauri/server/custom/route_seam/`。v1 已落地，契约模型见同目录
`model.rs`（`rustc --test`，13 项），离线集成测试见 `tests.rs`（8 项）。

## 分工

| 角色 | 负责 | 不负责 |
|---|---|---|
| sidecar | 节点来源、健康探测、排序、临时节点生命周期 | 目标 URL、账号归属、鉴权、最终是否放行 |
| 宿主 | 白名单校验、协议/端口校验、就绪复核、在途容量、租约记账、失败关闭 | 节点质量与调度算法 |

一句话：sidecar 只出**建议**，宿主只做**校验与绑定**；sidecar 说"没有可用节点"时请求失败，**不回退直连**。

## 契约

传输：仅本机 `http://127.0.0.1:<port>`（后续可换 Unix socket），请求头带 `Authorization: Bearer <token>`，
token 从宿主的 0600 文件读取，不进配置、不进日志。单次调用超时 300 ms，响应上限 64 KiB，不跟随重定向。

### 选择候选

```http
POST /route/select
{"requestId":"…","attempt":2,"exclusions":["node-7"],"provider":"workbuddy","model":"…",
 "accountRef":"sha256:…"}
```

- `accountRef` 是宿主加的盐后哈希，sidecar 拿不到账号 id；按账号选路时只用它做键。
- `exclusions` 是本请求已试过的节点，重试不得复用。

```json
{"decision":"route","candidates":[
  {"nodeId":"node-7","protocol":"http","host":"10.0.0.7","port":7891,
   "ready":true,"generation":42,"leaseMs":60000,"username":"u","password":"p"}
]}
```

- `ready=false` 的候选宿主直接跳过，不尝试"先连一下看看"。
- `leaseMs`：`null` 表示稳定端点（外部 Clash 监听口），不需要租约；有值表示临时节点，必须在该时限内释放。
- `generation`：宿主回锁复核用；同一 `nodeId` 的旧读数作废。

### 释放

```http
POST /route/release   {"requestId":"…"}
```

- 按 `requestId` 释放该请求持有的全部租约，sidecar 侧幂等。
- 宿主在**请求终态**调用；没有终态（崩溃/漏调）时由 sidecar 的 TTL 兜底。

## 宿主侧校验（sidecar 无权绕过）

1. `protocol ∈ {http, https, socks5, socks5h}`；
2. `port ∈ [1024, 65535]`；
3. `host` 必须是裸主机名或 IP：无 scheme、无 `@`、无 `/`、无 `:`、ASCII、无空白；必须精确命中静态白名单（大小写不敏感），后缀伪装（`node.example.evil`）不放行；
4. `ready === true`；
5. `leaseMs` 不超过上限（默认 10 分钟）；
6. 每节点在途数不超过容量（默认 1），避免多个请求共用一个出口；
7. 目标 URL 永远来自适配器，sidecar 只能建议跳点。

以上任一条不满足 → 该候选无效；全部无效 → `Deny`，请求以固定文案失败。

## DNS 解析与钉住（允许主机名）

白名单里的 `host` 可以是主机名，不要求 IP 字面量。宿主在选中候选后自己做一次解析，并把结果**钉住**：

1. 用宿主自己的解析器（带超时）解析 `host`，拿到全部 A/AAAA；
2. 空结果直接拒绝，不落回直连；
3. 配置了 `allowedCidrs` 时，**每一个**解析结果都必须在范围内；混合答案（一条公网 + 一条内网）整体拒绝，避免用正常记录掩护内网记录；
4. 通过后按固定顺序取第一个地址（IPv4 优先、同族按字节序），把 `ResolvedProxy.host` 换成该字面量，`label` 仍保留原主机名用于日志；
5. 之后 reqwest 不再解析这个跳点，连接目标就是校验过的地址 —— 解析与连接之间没有第二次解析窗口。

官方 `egress::build_proxy_url` 已经会给 IPv6 加方括号，并给 `socks5` 映射 `socks5h`；这两点都不受钉住影响：钉住的是**代理跳点**地址，目标主机名的解析仍按原语义（socks5h 交给代理远端解析）。

`allowedCidrs` 为空表示“不限制地址范围，只钉住首次解析”；要防“白名单域名被解析进内网”，把它配成实际出口所在的网段即可。

## 生命周期与租约

| 时机 | 动作 | 位置 |
|---|---|---|
| 每次尝试前 | `select`，把返回的跳点写进 `TransportRequest.proxy` | `provider_loop.rs` |
| 请求终态 | `release`，按 `requestId` 释放 | `record_persist.rs::record_entry` |
| 兜底 | sidecar TTL 清理孤儿租约 | sidecar |

v1 在**请求终态**释放，比"响应体 EOF"略保守：节点被多占一会儿，但绝不会提前释放。
若以后要精确到 EOF，需要给 `ForwardStream` 加一个守卫字段（`core/upstream/mod.rs`），那会是第 3 个官方文件——v1 不做。

## 失败语义

| 情况 | 结果 |
|---|---|
| sidecar 连不上 / 超时 / 非 JSON | `Deny`，固定文案，不回显响应体 |
| 候选全部非法/未就绪/已排除 | `Deny("no_candidate")`，该次尝试失败 |
| 节点在途已满 | 跳过该候选，尝试下一个 |
| 解析为空 / 地址超出 `allowedCidrs` | `Deny`，固定文案，不回显解析结果 |
| 重试 | 把上次节点加入 `exclusions`，可选到下一个 |
| sidecar 返回多个候选 | 宿主按顺序取第一个合法项，不重新排序 |

## 改动面（官方源码 3 处，其中 2 处是调用点）

| 文件 | 改动 | 预计行数 |
|---|---|---|
| `core/upstream/provider_loop.rs` | 构建 `TransportRequest` 前调用接缝；`Deny` 时返回既有 `GatewayError` | ~25 行 |
| `api/record_persist.rs` | `record_entry` 里按 `context.telemetry.id()` 调 `finish` | 1–2 行 |
| `server/mod.rs` | 1 行 `#[path = "../../custom/route_seam/mod.rs"] pub(crate) mod route_seam;` | 1 行 |
| `server/custom/route_seam/*` | 新增：策略、客户端、DNS 钉住、租约表、测试 | 新文件，官方零冲突 |

不需要改：`egress.rs`、`upstream/request.rs`、`upstream/mod.rs`、`proxies.rs`、`Cargo.toml`。
DNS 解析与钉住实现在 `server/custom/route_seam/` 内（用现有 tokio/reqwest 依赖），因此不增加官方文件。
配置从环境变量/文件读取（`AGENT2API_ROUTE_SEAM_URL`、`…_TOKEN_FILE`、`…_ALLOW_HOSTS`、`…_ALLOW_CIDRS`），不新增官方结构体。

## 测试

抽象模型（`server/custom/route_seam/model.rs`，`rustc --test`）13 项全过：

- 主机白名单精确匹配，拒绝 `node.example.evil`、`node.example.`、`user@host`、`host:port`、非 ASCII；
- 协议、端口、就绪、TTL 上限逐项拒绝；
- 无可用候选时 `Deny`，不产生租约、不计数；
- `exclusions` 让重试落到下一个节点；
- 每节点容量独立，满容时换节点，全满则拒绝；
- `finish` 恰好释放一次且幂等，稳定端点（无租约）不产生记账；
- TTL 清理孤儿租约，迟到 `finish` 不会把计数减成负数；
- 同一输入选择结果确定；非法首项不阻塞合法次项；
- 解析为空即拒绝；CIDR 内逐地址校验，混合答案整体拒绝；IPv4/IPv6 分族比较，选择顺序确定。

复跑：

```bash
rustc --edition 2021 --test desktop-tauri/src-tauri/server/custom/route_seam/model.rs -o "$TEMP/route_seam_model"
"$TEMP/route_seam_model"
```

## 已落地（v1）

| 位置 | 内容 |
|---|---|
| `server/mod.rs` | 一行模块声明 |
| `provider_loop.rs` | 每次尝试前调用 `route_seam::select`；`Deny` 返回 503 且不直连 |
| `record_persist.rs` | `record_entry` 首次调用 `route_seam::finish` |
| `custom/route_seam/` | 配置、HTTP 客户端、校验、DNS 钉住、租约、模型与集成测试 |

启用（环境变量，缺失即完全关闭）：

```text
AGENT2API_ROUTE_SEAM_URL=http://127.0.0.1:18080
AGENT2API_ROUTE_SEAM_TOKEN_FILE=D:\path\seam.token
AGENT2API_ROUTE_SEAM_ALLOW_HOSTS=10.0.0.7,proxy.example
AGENT2API_ROUTE_SEAM_ALLOW_CIDRS=10.0.0.0/8          # 可选
AGENT2API_ROUTE_SEAM_TIMEOUT_MS=500                  # 可选
AGENT2API_ROUTE_SEAM_MAX_INFLIGHT=1                  # 每节点在途上限
AGENT2API_ROUTE_SEAM_MAX_TTL_MS=600000               # 租约上限
```

离线集成测试（mock sidecar，8 项全过）：

```bash
cargo test --manifest-path desktop-tauri/src-tauri/Cargo.toml -p agent2api-server --locked --lib route_seam
```

覆盖：选路并钉住地址、终态释放、白名单外拒绝、sidecar 不可达拒绝、容量阻止并发共节点、
重试排除已试节点、CIDR 拒绝、非法协议跳过且不阻塞下一项、非法响应拒绝。
同时 `provider_loop` 24 项与 `host_credit` 8 项回归通过，确认未启用时行为不变。

## 验收（v2 / 生产前）

1. sidecar 不在时，配置了接缝的请求全部失败且**没有直连记录**；
2. 返回未在白名单的 host 时请求失败，日志只出现固定原因；
3. 两个并发请求不会共用同一节点（容量 1 时分别落到不同节点）；
4. 请求结束后 `release` 被调用一次；重复调用不报错；
5. 重试不会重复选中同一节点；
6. DNS 返回“一条公网 + 一条内网”时整体拒绝，且日志只出现固定原因；
7. 钉住后实际连接地址等于校验通过的地址（用 mock 上游记录来源 IP）；
8. 现有 `provider_loop` 回归（`cargo test -p agent2api-server --lib provider_loop`）全过。

## v2：双跳与出口绑定的边界（2026-11-29）

- **第二跳仍由宿主决定**：候选可带 `nonDirect: true`，宿主校验后交给官方
  `chain::capture_selected`，由它在这个节点之上叠加**宿主自己配置的系统上游**。
  sidecar 不参与第二跳选择，也不传递 front 地址。
- **拒绝 sidecar 自带链**：响应里出现 `front` 或 `chain` 字段一律
  `Deny("sidecar_chain_unsupported")`，不改用列表里的其他候选 —— 否则“谁决定
  出口”不可审计，等于把授权偷偷交给 sidecar。
- **协议限制**：`nonDirect` 只允许 `http` / `socks5`（官方链路只支持这两种）；
  `https`、`socks5h` 声明双跳会被当作非法候选跳过，不会降级成单跳。
- **失败语义不变**：没有可用候选、链路上游缺失、DNS 混合答案都直接失败，
  不回落直连；释放仍由请求终态触发，远端失败由 sidecar TTL 兜底。
- **请求与路由同源**：选中后地址被钉住并进入租约；在途响应的出口不会因重试
  或下一次选择而改变，重试只会排除已试节点后重新选择。

离线测试追加 3 项（`nonDirect` 生效、front/chain 拒绝、https 不得声明双跳），
路由接缝合计 11 项。

## 参考 sidecar：把 C 档语义放回调度侧（2026-11-29）

`extensions/route-sidecar/` 是契约的可运行实现，宿主不需要再增加调度代码：

| 语义 | 实现 | 验收 |
|---|---|---|
| 全局优先级错开 | `(priority, accountRef)` 稳定排序求 rank，梯队内旋转起点 | 同优先级两个账号首选项不同，重放结果一致 |
| 主备去重 | `group`（缺省 `host:port`）作底层节点身份，主备必不同 | 同组两个入口不会被同时选中 |
| 临时槽位 | `cold` 每账号 2、全局 16；空闲 15 分钟 dormant 并释放，真实请求唤醒 | 预算上限、休眠释放、唤醒重分配 |
| 出口 pin | 已有槽位优先（sticky），请求结束才释放 | 重试不改变在途出口 |

约束：账号 `priority` 由 sidecar 配置提供（`accountRef` 为宿主 `sha256(id)[:16]`），
只影响顺序不影响正确性；sidecar 仍不能指定第二跳，`nonDirect` 只是声明“请宿主在
这个节点上叠自己的系统上游”。

## 开放问题

- **sidecar 鉴权**：token 文件必须 0600；sidecar 只监听 loopback；不提供远程模式。
- **配置热更新**：白名单与 CIDR 变更需重启或显式 reload；v1 不做热加载，避免运行中被改成任意主机。
- **解析缓存**：同一节点在短时间内重复选中时可缓存解析结果（建议 60 秒），缓存键包含 `generation`；缓存过期后重新解析并重新校验。