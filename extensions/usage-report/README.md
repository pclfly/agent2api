# 请求用量汇总 CLI

Node.js 18.2+，无需安装依赖。默认不联网；在本目录运行 `node report.js --help`。工具不会写文件或读数据库，只输出汇总，不返回账号、请求 ID、模型、错误正文、凭证或报文。

**先离线试用**（PowerShell；`example.json` 完全合成）：

```powershell
Get-Content -Raw -Encoding UTF8 example.json | node report.js --stdin --start 100 --end 200
node --test test/report.test.js
```

示例有两条成功请求。`workbuddy` 的 `unknownCredit` 覆盖两条（其中一条为零），**不合计**；`pricedUsd` 覆盖一条，合计 `"0.0002"`，不算作上游实扣。stdin 接受单个成功响应、网页 API 已拆封的 `data`，或从第 0 页起按顺序导出的页面数组；不接受行数组、原始日志或账单。导出时保持同一筛选与排序，尽量使用轻量列表。

**读取已授权的本机实例**（手动确认地址及端口确属自己的服务后再执行）：

```powershell
node report.js --url http://127.0.0.1:3065 --auth-env AGENT2API_REPORT_TOKEN --auth-header x-panel-token --production-only
```

环境变量由使用者安全预置，未传 `--auth-env` 就不取凭证；不要在命令行填实际凭证。可选鉴权头为 `Authorization`（默认 Bearer）、`x-panel-token` 和 `x-api-key`；服务拒绝访问就退出，不登录、不续期、不降级重试。只支持 HTTP 的 `127.0.0.1`、`[::1]`、`localhost`（固定连 IPv4 回环）；不支持代理、重定向、Cookie、完整路径或 URL 内的凭据。

## 如何读结果

- 时间按请求**开始时刻**，Unix 毫秒 `[start,end)`，默认截至启动时的最近 24 小时。只统计**已完成**请求（`status != 0`）；其中 2xx 且 `error` 为 null 为成功，其余为失败。保留终态行已记录的用量，官方辅助识图失败也可能产生用量。默认含面板测试和官方 `local_direct`；加 `--production-only` 排除面板测试。`--provider ID` 可重复；未知 provider 分别匿名为 `custom#N`（仅本次有效），没有 provider 显示 `null`。
- `rows` 是该通道有数值的请求数，`zeroRows` 是其中明确为零的请求数；读数为 `null` 或缺失不算零。`sum` 用十进制字符串保留小额读数；无读数、单位不明或不能安全相加时均为 `null`。`total` 与各 provider 均有独立覆盖数。

| 明细来源 | 输出 | 是否合计 |
|---|---|---|
| `creditSource=cost` 的 `credit` | `upstreamUsd`：标为上游实报的美元 | 是；不加价格表 USD |
| `reported` / `estimate` 的 `credit` | `nativeCredit` 原生积分 / `estimatedNativeCredit` 估算积分 | 分开；仅同一有标识的 provider 内合计 |
| 有 `credit`，但无来源、空或不认识的来源 | `unknownCredit`：单位不明 | 仅覆盖数和已知零数，不猜币种或总额 |
| `costUsd` | `pricedUsd`：官方模型价格表算出的 USD（非实扣） | 是；与 `credit` 独立，不按显示货币换算 |
| `totalTokens` | `totalTokens`：记录中的 token 总数 | 是；不自行用输入、输出重算 |

`missingCreditRows`、`missingPricedUsdRows` 分别为两项无读数的终态行数。**退出码：0 完整；2 有部分汇总但不完整，检查 `completeness.reasons`；1 输入/接口失败，不输出汇总。** 默认每页 100、上限 200 页/20,000 条；触及上限即保守报 2（含恰好相等）。单个 HTTP 页、整个 stdin 各限 16 MiB；单页不超过 500 行。

## 两版契约与限制

两版 HTTP 均为 `GET /api/stats/requests` → `{success:true,data:{entries,total,matched,running,...}}`，`total` 为全库数，`matched` 才是同一筛选的分页目标。两版默认每页 50、最多 500，按 `ts DESC, row_id DESC` 排序；不使用 `hasMore` 或 `nextOffset`。CLI 固定查询窗口，按**读到的原始行数**推进 offset，始终带 `completedOnly=1&view=list`。不访问 `/raw`、`/detail`、账单、订阅或任何其它端点。

- **本地 `1708c93f`** 忽略 `view=list`，返回完整明细对象，但 CLI 只提取统计所需字段。该版没有对外的 `rowId`，用 `id+ts` 作较弱的去重键（`weakIdentityRows`）；`id` 本身可重复/为空。按源码 `api/pipeline.rs`，新写入的 `cost` / `reported` / `estimate` 对应上表；旧历史中曾混入 `reported` 的 USD 无法追溯，不是账单审计证据。
- **官方 3.6.1 `c176df7c`** 的 `view=list` 额外给 `rowId`，作为优先去重键；未拆轻量的网页导出仍可走 `id+ts`。`credit` 可兼容原生 points 及美元 `usage.cost` 等别名而**不带** `creditSource`，一律单位未知。`costUsd` / `costPriced` / `priceSource` 属价格表，不是上游实扣；同页 `currency` / `exchangeRate` 不改变 `costUsd` 单位。共同基线 `e8bed739` 也只有可空 `credit`，不提供来源。
- 重叠或弱键碰撞只计首次并报 2；两种键都没有的行跳过并报 2。计数改变、分页倒序异常、漏页、HTTP 过滤失效都报 2。看似完整的多页 HTTP 扫描再读一次首行核对（`headVerified`，不重复计数）。`complete` 只表示所见接口页通过这些检查，**不是事务快照**：两版无跨页快照令牌，看不到中间页的等量替换；且存储层可在读库故障时返回成功空页，无法与真空表区分。不能恢复已清理明细、推算未上报费用或替代账单。

源码核对点：两版 Server 的 `http.rs::ok_json`、`api/stats_api.rs::stats_requests`、`request_stats.rs::query_requests`、`request_stats/{record,report,sql}.rs` 与 `core/upstream/usage.rs`。测试仅对合成数据和随机回环端口上的独立假 HTTP 服务运行。
