# Agent2API 3.6.4 项目护栏

## 范围与真实入口

- 默认只开发、调试、验证和构建 Server 及其网页面板；不顺带构建桌面壳、移动端、安装包、macOS 应用或其他平台。Server crate 在 `desktop-tauri/src-tauri/server/`；`desktop-tauri/` 下的 `ui/`、`ui-islands/`、`ui-kit/`、`ui-shared/` 和 `i18n/` 供网页使用，不得整体删除。独立外挂在 `extensions/`。官方面板侧栏的订阅代理池在 `ui-islands/src/islands/subscriptions-page.tsx`（相对 `desktop-tauri/`），数据来自 `extensions/subscriptions/web/server.mjs`；独立管理页 `web/index.html` 不是该 React 岛。
- `desktop-tauri/src-tauri/Cargo.toml` 的默认成员包括桌面壳和 Server。显式用 `-p agent2api-server`，发布二进制另加 `--bin agent2api-server`。从仓库根运行：

```bash
cargo check --manifest-path desktop-tauri/src-tauri/Cargo.toml -p agent2api-server --locked --offline
cargo test --manifest-path desktop-tauri/src-tauri/Cargo.toml -p agent2api-server --locked --offline
cargo build --manifest-path desktop-tauri/src-tauri/Cargo.toml -p agent2api-server --bin agent2api-server --release --locked --offline
```

- 两份 `.cargo/config.toml` 把本地 Rust 产物统一指向仓根 `target/`。不要另设 `CARGO_TARGET_DIR` 或 `--target-dir`，不要日常运行 `--workspace`、`--all`、选择桌面壳、`tauri dev/build` 或 `npm run tauri:*`。先运行 `cargo check` 和相关 Server 测试；仅交付二进制时做 release 构建，不同时编两套。Windows 产物为 `target/{debug,release}/agent2api-server.exe`。不静默覆盖增量或调试选项；如要改增量编译先征得用户同意。
- 共享网页可按需运行 `npm --prefix desktop-tauri/ui-islands run typecheck` 或 `run build`（同一 `--prefix`）；该包没有 `test` 脚本。其他包先查实际 `package.json`。独立订阅管理页的验证入口是 `node --test extensions/subscriptions/web/test/manager.test.mjs`；不要因此打包 Tauri。
- 同步官方更新的验证：`cargo check` 必跑；按受影响模块跑定向测试（如 `--lib balance`）；全量 `cargo test` 只在发版前或跨多子系统改动时跑。

## 安全与协作边界

- 保留所有既有改动、Git 历史、用户数据和正在使用的程序。不得读取或复用生产数据库、账号、配置、日志、Key、Token、Cookie 或订阅凭据；不得提交或上传这些数据及运行产物；提交前检查暂存内容，推送前核对将上传的全部提交（含生成产物），疑似凭据未排除即停止且不回显原值。不要用 `cargo clean` 删掉正在使用的 EXE。删除缓存、数据、安装包或重复产物，以及启动/替换/停止用户正在使用的服务，须先取得针对本次操作的明确授权。冒烟实例用临时 `AGENT2API_PROXY_HOME`、`AGENT2API_HOST=127.0.0.1` 和空闲端口，只关闭自己创建的进程，不能按进程名批量终止。
- 平时不主动 fetch、pull、merge、commit、push、改发布工作流、打 tag 或发布。仅用户当次明确要求「同步 agent2api 官方更新」才按索引中「Fork 同步与历史迁移」办理；不重写历史、不强推。先核对 worktree、分支及远程；个人维护只向核准的个人 `origin` 分支推送，不向官方、`main`/`beta` 或 tag 推送。`Agent2Providers` 是独立仓库，未经点名不动。涉及切分支、PR base/合并、回复 Issue/PR、版本、更新日志、发布和验收排障，先读 `.agents/skills/release-flow/SKILL.md`；它不放宽本地范围或授权。
- 版本号不随代码改动自动递增。发版前须用户确认版本及内容；更新日志先逐条审阅，按反馈修改后再次确认再提交。
- 反代提供商问题先检索同类项目已有 Issue、PR 与修复，再核对适用性；不默认从零排查。
- 安装、部署、升级、排错只写 `docs/install.md` 及 `docs/install.{en,zh-Hant,ja,ko,pt-BR}.md`；涉及产物名、端口、环境变量、脚本参数时六份同步。各 README 只放安装速查表和文档链接，不重复部署细节。中文是文案源语言，根 `README.md` 是英文，译文在 `docs/README.{zh-CN,zh-Hant,ja,ko,pt-BR}.md`，支持矩阵等内容六语同步。

## 插件协议变更联动更新

- 改动三类插件（提供商插件（Agent / 网页）、定时任务插件、用量采集插件）的协议、清单字段（`pack.json` / `wasm.json` / `@agent2api-task-plugin`）、宿主能力（`requires` / `origins` / `allowed_roots` / `ctx`）、SDK 契约、体积与资源上限或第三方分发收录规则（`#agent2api-plugin`、自定义插件源 `schemaVersion`）时，必须同步更新四处，不得只改代码：内置「Agent2API插件制作」Skill（`core/tool_services/plugin_builder_assets/` 的 `SKILL.md` 与 `references/{provider,task,collector}-plugin.md`，并递增 `plugin_builder_skill.rs` 的 `PLUGIN_BUILDER_SKILL_VERSION`）、主项目 `docs/plugin-development.md` 及 `docs/{provider,task,collector}-plugins.md`、对应插件仓库 `docs/` 的中英文文档、官网 `/plugin-docs`（模板与六语内容）。
- 每次协议调整都要写明「变更了什么、从哪个版本起生效、旧插件是否兼容及如何修改」，并在提交与发布说明中体现。

## 原型图必须使用项目组件库

- 制作界面原型时直接用私有组件库 `@ui`（`desktop-tauri/ui-kit/src`）与既有样式令牌（`ui-kit/styles/{globals,aliases,shell}.css` 及目标页面 CSS），不手写脱离项目风格的静态 HTML/CSS，也不引入其他组件库。源码放 `desktop-tauri/ui-islands/prototype/`（不参与发版构建，不得混入 `desktop-tauri/ui/islands/`），用独立脚本打包成单文件离线预览稿输出到 `prototypes/<名称>-preview.html`。
- 1:1 沿用目标页面的真实侧栏、画布结构与深浅色主题，图标优先复用 `desktop-tauri/ui/icons.js`，`Select` 的 `SelectValue` 需显式传当前选项文案；原型只用模拟数据，不连接或修改真实账号、数据库与生产配置。

<!-- proma:memory:start -->
## 记忆维护

- 全局个人偏好见 [user_profile.md](<C:\Users\Administrator\.proma-pro\memory\user_profile.md>)；本项目专题索引见 [MEMORY.md](<C:\Users\Administrator\.proma-pro\agent-workspaces\agent2api-1\memory\MEMORY.md>)，细节按场景读取对应 `memory/*.md`。
- 本文件（AGENTS.md）是项目唯一常驻护栏，预算 ≤6800 非空白字符（合并 3.6.4 官方护栏后按现状更新）；只放跨任务红线、真实入口与常用命令。专题契约、排障、同步及历史迁移写入项目记忆并更新索引。索引只留一行一个场景（≤3500 字），过期专题可恢复归档。按证据维护、不存凭据、不编造用户事实，保留来源；具体版本和运行状态使用前重新核验。只读、计划模式或用户禁止写入时不修改记忆。
<!-- proma:memory:end -->
