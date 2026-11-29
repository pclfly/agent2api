# 3.6.1 整合分支关系（2026-11-29）

## 现状

| 引用 | 提交 | 说明 |
|---|---|---|
| `upstream/main` | `52451d36` | 官方 3.6.1；fetch 核对与远端一致 |
| `integrate/plugins-3.6.1-20261129` | `ff04a119` | 官方 3.6.1 脱敏基线 + 本次插件化整合 |
| `custom/3.6.1-plugins` | `ff04a119` | 与整合分支同一提交，作为后续维护线 |
| `custom/agent2api-server` | `1708c93f` | 3.5.x 时代定制，保持原样作为档案 |
| `backup/custom-baseline-*` | 各历史点 | 回滚用，未改动 |

## 决策：不做历史合并，旧分支只作档案

`integrate` 是在官方历史上重写（脱敏）得到的分支，提交哈希与官方不同；它与
`custom/agent2api-server` 的共同祖先是 `811a4f1d`。三条常规做法都不合适：

1. **把 integrate 合进 custom**：会把 15 个官方提交以“新提交”身份再引入一遍，
   与旧定制实现正面冲突（数百文件）。
2. **把 custom 合进 integrate**：会把已被外挂/接缝取代的旧实现（`proxy_rotate`、
   `sub_kernel` 等）当作新文件带回来。
3. **整体取 integrate 的树**：会删除 276 个 custom 独有文件，并把 `AGENTS.md`
   从“本地约束 + 上游流程”压成 12 行增量、丢掉 61 行本地规则（含冒烟隔离与
   官方同步边界）。

因此本次只建立同提交的新分支 `custom/3.6.1-plugins`，不移动旧分支。

## 执行记录（2026-11-29 已执行）

旧分支名已指向新线：`custom/agent2api-server` 与 `custom/3.6.1-plugins` 同为
`c2938d28`；远端 `origin/custom/agent2api-server` 已用 `--force-with-lease` 更新，
旧提交同时保留在 `origin/backup/custom-pre-3.6.1-20261129` 与本地
`backup/custom-baseline-20261128`。主工作树已切到 `custom/3.6.1-plugins`。

执行前的状态是：主工作树停留在 `custom/agent2api-server`，存在未提交的
`AGENTS.md` 与若干未跟踪脚本/日志；这些已通过 stash 与补丁备份处理。

```powershell
cd D:\Ai\api\agent2api-dev\Agent2API
git branch backup/custom-before-3.6.1-20261129 custom/agent2api-server
git switch custom/3.6.1-plugins
git branch -f custom/agent2api-server custom/3.6.1-plugins
git push --force-with-lease origin custom/agent2api-server   # 需明确授权
```

force 推送会改写远端 custom 历史，未经确认不得执行；旧提交仍可从
`backup/custom-before-3.6.1-20261129` 与现有 `backup/custom-baseline-*` 恢复。

## 后续官方更新

在 `custom/3.6.1-plugins` 上以**新增提交**吸收 `upstream/main`；不要 rebase 旧
custom，也不要把旧 custom 再合回来。每次合并前先 fetch 并确认版本号与更新日志。
