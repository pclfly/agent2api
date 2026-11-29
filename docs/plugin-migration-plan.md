# 定制能力外挂化决策

目标：把本地定制尽量移出官方源码，让后续 `upstream/main` 合并只面对少量、稳定的接缝。
判断标准不是“能不能写成插件”，而是**谁必须做决定**：授权、路由、计量、持久化只能由宿主决定。

## 三档划分

| 档位 | 判据 | 官方源码改动 |
|---|---|---|
| A · 完全外挂 | 只读数据或自有状态，不参与转发与记账 | 0 |
| B · 薄接缝 | 必须影响请求路径或协议解析，但可用一个窄接口表达 | 加文件 + 单点调用 |
| C · 宿主内建 | 授权、账号归属、目标校验、终态写入、schema | 留在宿主 |

## 逐项归属

| 能力 | 档位 | 形态 | 验收点 |
|---|---|---|---|
| provider 认证/模型/余额/签到（MiniMax、OpenCode 等） | A（纯协议）/ B（依赖本地出口） | 纯 HTTP 语义走官方 provider 脚本插件；依赖 `PreparedRoute`、双跳或出口 pin 的适配是宿主管道改动，不能伪装成插件 | 登录续期、模型列表、余额单位、签到失败语义、账号归属 |
| 用量报表、今日用量叠加 | A | 独立只读工具读受保护 API | 只算终态、去重、缺测与 0 区分、来源与新鲜度门槛 |
| 订阅增删/节点同步/内核下载（控制面） | 抓取/解析 A（已落地）；内核监管 A（已落地）；侧边栏入口与自动启动 B | `extensions/subscriptions`（Node 同步器）出清单 + 官方侧边栏原生管理页（无 iframe，宿主拉起 sidecar 并自动连接）；`route-sidecar/kernel.mjs` 校验工件、启动、等端口、空闲停止。官方无池导入 API，节点入池与转发仍走路由接缝 | 不改官方 API；哈希不符拒绝启动；失败不回退直连 |
| 面板与请求详情等视觉差异 | A | 独立页面（`AGENT2API_UI_DIR` 或独立面板） | 不依赖官方页面插槽（WASM 清单禁自带 UI、`pack_view.ui` 为空） |
| 提示词模型范围（空名单/未命中不回退） | A → B | 转换器能表达就转，表达不了整份拒绝；确需等价再加宿主选择器 | 表驱动核对别名、大小写、空数组、未命中与降级 |
| Bedrock EventStream / Vertex 原生 SSE | B（已落地） | 宿主 converter：`custom/protocol/{bedrock,vertex}_outbound.rs`，官方只加两个协议枚举值与两行路径声明，forward/translate 各加两个分支 | 分块边界、usage、工具调用、缓存读写、错误与专有字段（Bedrock 45 项、Vertex 44 项离线测试） |
| 订阅驱动的转发 | B | 路由来源接缝 v2：`docs/route-seam-design.md`。候选可声明 `nonDirect`，第二跳仍用宿主系统上游；sidecar 自带 front/chain 一律拒绝 | 请求与路由同源绑定；EOF/错误/取消才释放；失败不直连；双跳协议限 http/socks5 |
| 健康探测、池维护 | A/B（已落地） | `route-sidecar/health.mjs`：TCP 就绪探测、失败阈值、冷却与恢复；宿主只做校验 | 未就绪出口拒绝请求；探测不发送推理 |
| 主备选路、双跳、出口 pin | C（已落地：算法在 sidecar） | `extensions/route-sidecar/` 负责 rank 错开、主备去重、临时槽位与休眠；宿主只校验、绑定、叠自己的系统上游 | 全局优先级错开、主备去重、在途请求不被回收；`nonDirect` 的第二跳不由 sidecar 指定 |
| 数据库版本桥接 | C | 宿主 `db/schema.rs`（已完成） | 两套历史 v24/v25、幂等、回滚、误报版本拒绝 |
| 计费单位与来源、终态写入 | C | 宿主采集与持久化（已完成） | 原生积分 / 上游 USD / 未知互不冒充；失败不记读数 |

## 保持宿主改动便宜的纪律

1. **新增代码放 `custom/`**：官方目录之外的新模块放 `desktop-tauri/src-tauri/server/custom/`，官方文件里只留一行 `#[path = …] mod …;`。已示范：`core/upstream/usage/credit.rs` 的实体在 `custom/upstream/usage/credit.rs`，`usage.rs` 只多两行（`cargo check` 与 8 项 `host_credit` 回归均通过）。
2. **加文件，不改函数**：新逻辑放独立模块，官方代码只留一个调用点；冲突面从“重写”缩到“签名”。
3. **接缝只传数据，不做决定**：sidecar 提供候选与就绪状态，宿主负责校验目标、绑定租约；上游换实现时接口不动。
4. **外挂声明适配版本**：每个外挂带 `package.json`/`PKG_VERSION`/发布记录，官方升级先跑外挂离线测试，失败就报不兼容，不静默降级。
5. **不搬旧模块**：`proxy_rotate`、`sub_kernel` 的整套实现不整体移植；只保留必要语义，其余放在外挂或 sidecar。

## 推进顺序

1. A 档三项（provider 插件、只读报表/今日用量、订阅控制面）——零官方改动。
2. 观察期后评估 B 档（协议 converter、路由来源），各自限定为 2–4 文件。
3. 最后决定 C 档中主备/双跳是否保留等价语义；那是唯一无法轻量外挂的部分。

## 当前进度

- 已完成：C 档的 schema 桥接与计费来源接缝；A 档 8 个外挂（离线测试 153 项全绿）：独立报表 `extensions/usage-report`、今日账单叠加 `extensions/usage-overlay`、离线账单裁决 `extensions/billing-overlay`、订阅控制面 `extensions/subscriptions`、provider 建卡预检 `extensions/provider-config`、OpenWrt 打包 `extensions/openwrt`、提示词转换器 `extensions/prompt-rules`、独立只读面板 `extensions/panel`；新增宿主代码迁到 `custom/` 并验证编译与回归。
- 已核实的两处阻塞：① 订阅节点无法经官方 API 入池（池只镜像 EasyClash 的 `store.json`，`sync-clash` 不接受请求体，`source="subscription"` 被拒），订阅只能先做抓取/解析/计划；② 本地 provider 改动主要是 `PreparedRoute`、双跳、出口 pin 的管道适配（`forward` 多传 `front_proxy`/`prepared_route`、`custom_client` 统一出口），不是独立协议逻辑，必须等 B 档接缝，不能写成插件。
- 待办（真实缺口）：① 各 provider 的登录/模型/余额/签到迁移需真机账号与网络验收，离线只能做配置预检；② 上游不报积分时的 Token 折算（本地 `credit_estimate.rs`）未移植；③ 提示词模型范围的“未命中不回退”需宿主规则 schema 变更；④ 插件维护出口代际 pin（本地 `plugin_host/{maintenance,callbacks}.rs`）未移植；⑤ 请求详情/更新策略/任务插件等 UI 与体验差异未逐项 cherry-pick。已完成：协议 converter（45+44）、路由 sidecar（22，含健康与内核）、订阅抓取/解析与独立管理页（22+4）。