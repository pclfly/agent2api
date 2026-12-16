# custom/ — 本地新增宿主代码

官方源码之外的新增 Rust 代码放这里，目标是让 `upstream/main` 合并时只面对少量单行改动。

## 规则

1. **只放新增模块**，不改这里去“替换”官方实现；对官方行为的必要调整仍是官方文件里的小补丁。
2. 每个模块在官方文件的唯一引用点用 `#[path]` 引入，例如：

   ```rust
   // desktop-tauri/src-tauri/server/src/server/core/upstream/usage.rs
   #[path = "../../../../custom/upstream/usage/credit.rs"]
   mod credit;
   ```

   `#[path]` 相对于声明文件所在目录；路径层级变化时只改这一行。
3. 模块内部仍用 `crate::server::…` 路径与既有可见性修饰，因此 `pub(in crate::server::core::upstream)` 这类限定照常生效。
4. 模块自带的 `#[cfg(test)] mod tests` 一起放在本目录，测试随模块迁移。
5. 不在 `custom/` 里保存凭据、数据库、日志或构建产物；这里与官方源码一样只放代码与说明。

## 现状

| 文件 | 引入点 | 用途 |
|---|---|---|
| `proxy/account.rs` | `core/account_store/store.rs` | 账号双跳配置、校验、静态与转发选路；`store_view.rs` 统一补充第一跳 |
| `proxy/rotation.rs` | `core/proxy_rotate.rs` | 账号错峰起点、主备预览、失败冷却与清除；`store_view.rs` 在单次账号投影中传入账号 ID，预览与摘要共用一次候选判定，转发时由宿主推进游标 |
| `proxy/subscription_pool.rs` | `core/proxy_pool.rs` | 订阅镜像、稳定 ID、监听端口与测速映射；复用宿主写锁和存储 |
| `proxy/route.rs`、`proxy/chain_pair.rs` | `core/proxies.rs`、`core/proxies/chain.rs` | 双跳解析、引用统计、插件管理动作的静态出网与建链 |
| `subscriptions_manager/` | `server/mod.rs`、`server/http.rs` | 拉起管理进程、同步代理池、按需开启监听 |
| `upstream/usage/{credit,telemetry,rounds}.rs` | `core/upstream/{usage,continuation}.rs` | 复用官方计费字段表，保留单位与来源；计费测试随模块放在 `upstream/usage/` |
| `db/bridge.rs` | `db/schema.rs` 的 `mod bridge` | 分支 schema 桥接：按实际表/列/索引识别两条历史，只补可证明缺失的对象 |
| `db/bridge_tests.rs` | 由 `db/bridge.rs` 以 `#[cfg(test)]` 挂载 | 桥接回归测试；放在这里只为让官方 `db/schema_tests.rs` 保持与上游逐字节一致 |
| `providers/balance_schemes.rs` | `core/custom_providers.rs` | 本地余额方案标识、预置与手工账号的缺省策略 |
| `providers/balance_shared_pool.rs` | `core/accounts_list/balance.rs` | 共享池按 ID 去重、独立池按金额合计、旧读数按比例展示 |
| `providers/balance_new_api_key.rs` | `core/providers/custom/balance.rs` | NewAPI Key 查询与解析，显式查询和自动探测共用 |
| `providers/balance_openrouter.rs` | `core/providers/custom/balance.rs` 的 `mod balance_openrouter` | OpenRouter 余额查询（官方方案表里没有的一家） |
| `providers/balance_openrouter_parse.rs` | 由 `balance_openrouter.rs` 挂载 | OpenRouter 响应解析与回归测试 |
| `providers/balance_auto.rs` | `core/providers/custom/balance.rs` 的 `mod balance_auto` | 手工自定义提供商的余额接口自动探测（Sub2API / NewAPI Key 用量，带缓存与回归测试） |
| `providers/outbound_spec.rs` | `core/providers/custom/forward.rs` 的 `mod outbound_spec` | Bedrock / Vertex 的 URL、鉴权头与请求体构造 |
| `providers/translate_custom.rs` | `core/providers/custom/forward/translate.rs` 的 `mod translate_custom` | Bedrock / Vertex 的上游响应翻译机 |
| `route_seam/` | `server/mod.rs` 的 `route_seam` 模块声明 | 路由接缝 v1：候选校验、DNS 钉住、租约记账、mock 集成测试 |
| `route_seam/model.rs` | 不参与编译 | 接缝契约的独立模型，`rustc --test` 直接运行 |

## 不属于这里的东西

- 请求终态写入这类**没有独立实现、只能嵌进官方控制流**的改动：仍以最小补丁落在官方文件。
- 只读报表、打包、提示词转换等独立工具：放仓库根 `extensions/`，完全不进编译。

判据是「能不能整体搬走」：有独立实现的（如 schema 桥接、余额查询）实现放本目录，官方文件里只留挂载行和必要的控制流钩子；没有独立实现、改的就是官方那几行的，仍留在官方文件里。
