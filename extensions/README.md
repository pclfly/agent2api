# Agent2API 外挂目录

本目录收纳“不必改动官方 Server 源码就能保留的定制能力”。宿主侧只保留必要接缝；
目标是把官方升级时的合并面压到少数几处，而不是把整套定制搬回 Rust。

所有工具都只用标准库/自带 Node，离线可测，不读生产库、不写运行数据、不联网
（`usage-overlay` 与 `panel` 显式请求本机受保护 API 时除外）。

## 一览

| 目录 | 形态 | 覆盖的原定制 | 宿主改动 |
|---|---|---|---|
| `usage-report/` | Node CLI | 请求用量脱敏汇总、两版契约对照 | 无 |
| `usage-overlay/` | Node CLI | `overlay_ledger_today`：今日账单叠加（直读受保护 API） | 无 |
| `billing-overlay/` | Python CLI | 任意账单行与当日读数的离线裁决（无 snapshot 的 provider/导出） | 无 |
| `subscriptions/` | Node CLI + 官方侧边栏原生页 | 订阅增删/同步/导出、脱敏清单、内核工件校验；宿主自动启动 sidecar，页面自动连接（无 iframe） | 启动钩子、管理信息接口、UI 菜单与页面容器 |
| `provider-config/` | Python CLI | provider 选型：优先官方 custom provider 的建卡预检 | 无 |
| `prompt-rules/` | Python CLI | 旧 `/api/prompt` 快照 → 官方 `/api/prompt/rules` 转换 | 无 |
| `route-sidecar/` | Node 服务 | 路由候选：优先级错开、主备去重、2/16 槽位与休眠、健康探测、内核进程监管 | 无（接缝契约已就绪） |
| `panel/` | 静态网页 | 请求大表/额外筛选的独立只读页面 | 无 |
| `openwrt/` | 打包工具 | OpenWrt feed、procd 启动、SDK 装配 | 无 |

## 分档裁决（2026-11-29）

| 能力 | 裁决 | 说明 |
|---|---|---|
| provider 认证/模型/余额/签到 | **官方 custom provider + 脚本插件** | 先跑 `provider-config` 预检；三协议之外（Bedrock/Vertex）不伪装可直连 |
| 请求报表、今日叠加 | **外挂** | `usage-report`、`usage-overlay`、`billing-overlay` |
| 订阅增删、节点同步、内核下载 | **外挂（控制面）** | `subscriptions`；写入清单不改变转发 |
| 提示词“空名单/未命中不回退” | **转换器拒绝，不改宿主** | 官方规则没有该语义；能表达就转，表达不了整份拒绝 |
| 面板/请求详情 UI | **独立页面** | `panel`；不改 `ui-islands`，不用 `AGENT2API_UI_DIR` 覆盖整站 |
| 数据库 v24/v25 → v38 | **宿主接缝（已落地）** | `db/schema.rs`；迁移与版本只能由宿主做 |
| 计费单位与来源 | **宿主接缝（已落地）** | `usage/credit.rs` + 终态写入；外部报表无法恢复已丢的单位 |
| Bedrock / Vertex 原生协议 | **宿主 converter 已落地** | `custom/protocol/{bedrock,vertex}_outbound.rs`；官方只加协议枚举与两行路径声明，forward/translate 各两个分支 |
| 订阅驱动转发、路由来源 | **薄接缝 v2 已落地** | `custom/route_seam/`：候选可声明 `nonDirect`，第二跳用宿主系统上游；sidecar 自带 front/chain 拒绝；设计见 `docs/route-seam-design.md` |
| 主备选路、双跳、出口 pin、健康闸门 | **算法在 sidecar，决定权在宿主** | `route-sidecar` 做 rank 错开、主备去重、2/16 槽位与 15 分钟休眠；宿主校验并钉住地址，`nonDirect` 的第二跳固定为宿主系统上游 |

## 官方源码差异清单

在仓库根运行 `node extensions/upstream-diff.mjs v3.6.11`，参数为本地已有的官方版本，省略时使用本地 `upstream/main`。按路径列出从该版本到当前工作区的增删行数，包含已提交、已暂存和未暂存的差异。统计范围是 Server `src/`、网页 `ui-islands/src/`、`ui-shared/`、`ui-kit/` 与 `ui/` 的既有源码及测试；独立新增文件与 `ui/islands/`、`ui/i18n/` 构建产物另用 `git status --short` 检查。同步前后应分别选用对应的官方版本做比较。

本地 Rust 模块与调用入口见 [server/custom](../desktop-tauri/src-tauri/server/custom/README.md)；自定义网页组件和纯函数在 `desktop-tauri/ui-islands/src/custom/`。

## 维持低合并成本的约定

1. 新能力放独立目录或新模块，官方文件里最多留一个调用点。
2. 接缝只传数据，不做授权决定：目标 URL、凭证归属、终态写入、schema 变更都由宿主判断。
3. 外挂声明它适配的 Server 版本/契约，升级后先跑离线测试；不兼容就明确失败，不静默降级。
4. 不把 `target/`、测试临时目录、节点原文或任何凭据提交进仓库。