# 账单覆盖“今日用量”判定

Python 3.9+，仅标准库。不联网、不读库、不写文件；只吃两份已经取好的快照，输出
逐账号合并结果与分源合计。用于替代本地 `overlay_ledger_today` 的判断部分，
账单取数由各 provider 适配器负责。

```powershell
Get-Content -Raw -Encoding UTF8 example.json | python -I -B overlay.py
python -I -B test_overlay.py
```

**输入**（字段缺一即拒绝，未知字段也拒绝）：

```json
{"day":"2026-11-29","now":1795900000000,"maxBillAgeMs":3600000,
 "accounts":[{"accountId":"a1","provider":"workbuddy",
   "usage":{"requests":10,"successful":9,"tokens":100,"costUsd":1.25,
            "unpricedRequests":0,"observedAt":1795899999000}}],
 "bills":[{"accountId":"a1","provider":"workbuddy","day":"2026-11-29",
   "currency":"USD","amount":2.5,"requests":null,"tokens":null,
   "observedAt":1795899999000,"complete":true,"scope":"account"}]}
```

**覆盖条件**（全部满足才用账单替换当日读数）：`day` 是北京当日、账单同日、
`scope=account`、`complete=true`、`amount` 非空非负、`observedAt` 不晚于 `now`
且不超过 `maxBillAgeMs`、币种为 `USD`。任何一条不满足都保留原读数并写告警码，
同时把 `complete` 置 false —— 不把部分账号或部分账单写成全量。

**输出要点**：`rows[].costSource` 取 `bill` / `estimate` / `unknown`；
`totals.billUsd` 与 `totals.estimateUsd` 分列，绝不混算；`unknownCostAccounts`
只计数不猜金额；`costUsd` 用十进制字符串避免浮点漂移；显式 0 记作 estimate 0，
缺测记作 null。

**拒绝**：账单含 `model`/`apiKey` 等分摊字段、同账号同日多条账单、未来时间戳、
超 4 MiB 输入、超 2000 账号/账单。退出码 0 成功；2 输入无效；3 超范围。错误
消息只含字段名与序号，不回显输入值。
