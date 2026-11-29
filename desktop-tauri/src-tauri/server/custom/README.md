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
| `upstream/usage/credit.rs` | `core/upstream/usage.rs` 的 `mod credit` | 计费读数的单位与来源判定（原生积分 / 上游 USD / 未知） |
| `route_seam/` | `server/mod.rs` 的 `route_seam` 模块声明 | 路由接缝 v1：候选校验、DNS 钉住、租约记账、mock 集成测试 |
| `route_seam/model.rs` | 不参与编译 | 接缝契约的独立模型，`rustc --test` 直接运行 |

## 不属于这里的东西

- 数据库 schema 桥接、请求终态写入这类**必须嵌进官方控制流**的改动：仍以最小补丁落在官方文件。
- 只读报表、打包、提示词转换等独立工具：放仓库根 `extensions/`，完全不进编译。