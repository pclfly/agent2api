/**
 * 计费读数的展示口径：**两个单位、固定两位小数、`—` 不等于 0**。
 *
 * ── 为什么有「单位」这件事 ───────────────────────────────────────
 * 上游那个「消耗」槽里装的是两种东西（后端 `core::upstream::usage::CreditUnit`）：
 *   · `native` —— 该家自己的积分（WorkBuddy 的 `usage.credit`、Loomy 的
 *     `points_consumed`）；
 *   · `cost` —— **美元成本**（Cline / OpenRouter 的 `usage.cost`）。
 * 一积分不等于一美元，所以两者各有自己的合计与覆盖率，界面上也各带各的单位
 * 标记（美元加 `$`）—— 混成一列相加得到的数没有意义。
 *
 * ── 为什么固定两位小数 ────────────────────────────────────────
 * 这是使用方的明确口径（`12.5` → `12.50`）。但**舍入不能把读数变成 0**：
 * 单笔美元成本常是 `0.000123` 这种量级，`toFixed(2)` 会得到 `0.00` ——
 * 那看起来像「这一笔不花钱」，方向正好相反。所以非零而舍入后为 0 时如实写
 * `<0.01` / `<$0.01`。
 *
 * ── 为什么 `—` 必须与 `0` 分开 ─────────────────────────────────
 * `credit` / `cost` 为 `null` 或缺失 = 这一组**一条读数都没有**（旧数据、
 * 上游不报且不做估算的家）；`0` = 读了、合计确实是 0（限免档）。
 * 把后者显示成 `—` 会漏报事实，把前者显示成 `0` 是在编。
 */

/** 计费读数的单位。 */
export type CreditUnit = 'native' | 'cost'

export type CreditMeasurement = {
  /** 原生积分合计（`null` / 缺省 = 一条读数都没有，不是 0） */
  credit?: number | null
  /** 参与积分合计的条数 */
  creditRequests?: number
  /** 积分合计里是否混入了预估值 */
  creditEstimated?: boolean
  /**
   * 原生积分的来源：`ledger` = **上游账单实测**（小浣熊「今天」的账号/提供商行）。
   * 缺省 / 其它值 = 请求侧采集（含 Token 估算）。只影响悬停里的来源说明；
   * `ledger` 读数恒不带 `≈`（它不是估算）。
   */
  creditSource?: string
  /** 美元成本合计（口径同上） */
  cost?: number | null
  costRequests?: number
  /** 这一组的成功请求数（覆盖率的分母） */
  success?: number
}

/** 一个通道的读数；一个分组最多两条（积分一条、美元一条）。 */
export type CreditReading = {
  unit: CreditUnit
  /** 展示文本（已经按单位格式化过：美元带 `$`） */
  text: string
  estimated: boolean
  /** 读数来自上游账单（实测），不是请求侧采集 / 估算 */
  ledger: boolean
  /** 覆盖不全（合计只统计到一部分请求） */
  partial: boolean
  measured: number
  successful: number
}

/** 报表里的计费读数固定两位小数（使用方口径）。 */
const DECIMALS = 2

/** 舍入后为 0 时的下限写法：`<0.01` / `<$0.01`（小数位数随 `DECIMALS` 走）。 */
function belowThreshold(unit: CreditUnit): string {
  const limit = (1 / 10 ** DECIMALS).toFixed(DECIMALS)
  return unit === 'cost' ? `<$` + limit : `<${limit}`
}

/**
 * 按单位格式化一个金额。
 *
 * 请求日志（单笔请求）不走这里：那里要保留完整精度 —— 一笔请求的成本常常
 * 只有 `0.000123`，两位小数会把整列抹成 `<0.01`，反而看不出差别。
 */
export function formatCreditAmount(value: number, unit: CreditUnit): string {
  if (!Number.isFinite(value)) return '—'
  const rounded = value.toFixed(DECIMALS)
  // 非零但舍入成 0：写 `0.00` 会把一笔真实消耗说成「不花钱」
  if (value > 0 && Number(rounded) === 0) return belowThreshold(unit)
  return unit === 'cost' ? `$${rounded}` : rounded
}

/** 一组里某个通道的读数；该通道没有读数时返回 null。 */
function channel(
  amount: number | null | undefined,
  requests: number | undefined,
  estimated: boolean,
  ledger: boolean,
  unit: CreditUnit,
  success: number | undefined,
): CreditReading | null {
  if (typeof amount !== 'number' || !Number.isFinite(amount)) return null
  const measured = Math.max(0, requests ?? 0)
  const successful = Math.max(0, success ?? 0)
  return {
    unit,
    text: formatCreditAmount(amount, unit),
    // 美元通道不存在预估值：预估只对原生计费的家生产（见 `credit_estimate`）
    estimated: unit === 'cost' ? false : estimated,
    // 账单读数只可能是原生积分通道
    ledger: unit === 'native' && ledger,
    // 覆盖率判据：有成功请求、但带读数的条数少于它 → 这个合计不能当全量看。
    // `successful` 为 0（这一组没有成功请求）不算「覆盖不全」—— 没有东西可覆盖
    partial: successful > 0 && measured < successful,
    measured,
    successful,
  }
}

/** 一个分组的读数（顺序：先积分、后美元 —— 与后端字段顺序一致）。 */
export function creditReadings(item: CreditMeasurement): CreditReading[] {
  const out: CreditReading[] = []
  const native = channel(
    item.credit, item.creditRequests, item.creditEstimated === true,
    item.creditSource === 'ledger', 'native', item.success,
  )
  if (native) out.push(native)
  const cost = channel(item.cost, item.costRequests, false, false, 'cost', item.success)
  if (cost) out.push(cost)
  return out
}

/**
 * 一格里的完整展示文本：`—` / `≈12.50` / `<$0.01` / `12.50 + $0.03`。
 *
 * 一个分组通常只有一个通道有值（一个账号只在一家名下计费），但**模型维度**
 * 天然可能两个都有（同一个模型被路由到一家积分制、一家美元制）—— 那时两个数
 * 并列给出，各自的 `≈` 附在各自那一段上。
 *
 * ── 为什么没有「覆盖不全」的星号 ──────────────────────────────
 * 这一格只放**数字**（与旁边的 Token / 占比两列同权）。覆盖到几条请求属于
 * 「这个数能不能当全量看」的说明，放悬停里（见 `creditReadingNote` 的
 * `（N/M 条有读数）`）—— 一个跟在数字后面的符号既容易被当成脚注忽略，
 * 又会让四个数字列宽忽长忽短。`partial` 这个判据本身仍然保留。
 */
export function creditCellText(readings: CreditReading[]): string {
  if (!readings.length) return '—'
  return readings
    .map(reading => `${reading.estimated ? '≈' : ''}${reading.text}`)
    .join(' + ')
}

/**
 * 一个读数的说明段，拼进悬停文本用。
 *
 * `t` 由调用方传入：这份模块在测试里会被单独跑，不依赖 `window.wbI18n`。
 */
export function creditReadingNote(
  reading: CreditReading,
  t: (key: string, params?: Record<string, string | number>) => string,
): string {
  const unit = reading.unit === 'cost' ? t('（美元成本）') : ''
  // 账单实测与估算互斥：账单读数不是估的，不该再挂「含预估值」
  const ledger = reading.ledger ? t('（上游账单实测）') : ''
  const estimate = !reading.ledger && reading.estimated ? t('（含预估值）') : ''
  const coverage = reading.partial
    ? t('（{measured}/{successful} 条有读数）', { measured: reading.measured, successful: reading.successful })
    : ''
  return `${unit}${ledger}${estimate}${coverage}`
}
