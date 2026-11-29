# usage-overlay — 今日用量账单叠加

只读工具：把账号级“今日账单”读数按 provider 汇总，与官方 `/api/stats/summary` 的
Token 估算并列输出。**零官方源码改动**，不写库、不碰运行数据、不读凭据文件。

## 为什么单独做一个工具

本地定制里的 `stats_api.rs::overlay_ledger_today` 会在“今日”视图用账单覆盖估算值，
但它嵌在宿主里、要求宿主内部结构。官方 API 已经暴露了同样三份数据，因此这段逻辑
可以完全外置：宿主保持官方原样，需要时由本工具生成一份叠加报表。

## 读取的接口（均为受保护管理 API）

| 接口 | 用途 |
|---|---|
| `GET /api/stats/summary?range=custom&startDate=…&endDate=…` | provider 维度的请求数、Token、价表 USD、未定价数 |
| `GET /api/accounts` | 账号 → provider 归属（只取 id 与 provider） |
| `GET /api/accounts/usage/snapshot` | 各账号最近一次余额/账单读数与时间戳 |

## 收录判据（缺一条就跳过，不拿 0 顶替）

1. 读数存在且 `spentTodayComplete === true`；
2. `usage.raw.ledgerDay.day` 等于目标日期（默认北京时间今天）；
3. `spentToday` 是有限的非负数；
4. `lastSuccessAt` 在新鲜度窗口内（默认 10 分钟，`--max-age-ms` 可调），并拒绝明显未来的时间戳；
5. 账号能在 `/api/accounts` 中归属到 provider；无法归属的读数只计数，不猜测。

## 输出

```json
{
  "date": "2026-11-29",
  "source": "bills",
  "providers": [{
    "provider": "workbuddy",
    "reported": 2,
    "spentToday": 2.0,
    "complete": true,
    "requestStats": { "requests": 10, "tokens": 1000, "costUsd": 0.5, "unpricedRequests": 1 },
    "skipped": { "stale": 0, "incomplete": 0, "wrongDay": 0, "invalid": 0 }
  }],
  "totals": { "reported": 2, "spentToday": 2.0, "unattributed": 0, "complete": true }
}
```

- `spentToday` 只统计被收录的账号；一个都没收录时为 `null`，不是 `0`。
- `requestStats` 是官方报表原值（价表估算），与账单并列，两者不混算。
- 输出是白名单投影：不含账号 id、名称、原始 usage、环境变量或响应正文。

## 用法与退出码

```bash
node overlay.js --url http://127.0.0.1:3065
node overlay.js --url http://127.0.0.1:3065 --date 2026-11-29 --auth-env AGENT2API_PANEL_TOKEN --auth-header x-panel-token
```

- 退出码 `0`：所有出现的读数都被计入（`totals.complete === true`）。
- 退出码 `2`：有读数因陈旧、不完整、跨日或无归属被跳过 —— 报表是部分结果。
- 退出码 `1`：参数错误、接口错误、非 JSON、重定向、超限或连接失败。

## 边界

- 不跟随重定向、不使用系统代理、不接受 URL 内嵌凭证；只从 `--auth-env` 指定的变量取凭证。
- 响应体上限 8 MiB，单请求总时限默认 10 秒。
- 不替代官方面板：官方页面与 `/api/stats/summary` 的数字保持原样。
- 测试全部使用合成服务器与合成数据：`node --test test/overlay.test.js`。