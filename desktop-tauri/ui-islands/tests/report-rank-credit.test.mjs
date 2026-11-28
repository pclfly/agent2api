/**
 * 报表「Top 账号 / Top 提供商」的**积分消耗列**。
 *
 * `report-charts.ts` 直接 import 不了（它引的是 `../i18n`，无扩展名，Node 的 ESM
 * 解析器找不到），所以沿用 `proxy-column.test.mjs` 的做法：把要测的几个函数声明
 * 抠出来转成 CommonJS，丢进注入了 `t` 与读数 API 的 vm 里跑。
 *
 * 这一组断言的重心是两条**会骗人**的边界：
 *   · `credit` 缺失（这一组一条读数都没有）必须显示 `—`，绝不能渲染成 `0`
 *     —— 那会把「上游没上报」读成「不花钱」；
 *   · 美元成本（Cline / OpenRouter 的 `usage.cost`）与积分是两条独立通道，
 *     界面上各自带各自的单位标记，**绝不相加**。
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs/promises'
import vm from 'node:vm'
import ts from 'typescript'
import * as credit from '../src/islands/credit-measurement.ts'

async function functionsFrom(file, names) {
  const source = await fs.readFile(new URL(file, import.meta.url), 'utf8')
  const ast = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS)
  return ast.statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text))
    .map(node => node.getText(ast)).join('\n')
}

const source = await functionsFrom('../src/islands/report-charts.ts', ['units', 'formatTokens', 'formatInt', 'formatPercent', 'rankRows', 'creditTip', 'creditSegment', 'creditCellTitle', 'usageGroups', 'modelColorMap', 'donutView'])
const compiled = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
}).outputText

/** 键即译文的 `t()`（语言无关的断言：我们比的是「渲染出哪个键」与参数）。 */
function fixture() {
  const ctx = {
    exports: {},
    ...credit,
    // 色板是模块级常量（不是函数声明），`functionsFrom` 抠不到 —— 给它一份桩
    SLICE_COLORS: ['#111', '#222', '#333', '#444'],
    // `formatTokens` 走单位桥（设置页可切中英文量级）；沙箱里给空桥即回落原值
    window: {},
    t: (value, params = {}) => value.replace(/\{(\w+)\}/g, (match, key) => params[key] ?? match),
  }
  vm.runInNewContext(compiled, ctx)
  return ctx.exports
}

const { rankRows } = fixture()

const rowsOf = list => rankRows(list)

test('a group with no reading renders an em dash, never a zero', () => {
  const [row] = rowsOf([{ id: 'a', label: 'A', totalTokens: 10, success: 4 }])
  assert.equal(row.creditText, '—')
  assert.match(row.creditTitle, /积分消耗：这条记录没有积分读数/)
  // 行级悬停说明也不该出现「积分」二字：没读数就不写读数
  assert.doesNotMatch(row.tip, /积分/)
})

test('a measured zero stays a zero — limits on a free tier must not look like "not collected"', () => {
  const [row] = rowsOf([{ id: 'a', label: 'A', totalTokens: 10, success: 2, credit: 0, creditRequests: 2 }])
  assert.equal(row.creditText, '0.00')
  assert.doesNotMatch(row.creditTitle, /没有积分读数/)
})

test('full coverage carries no coverage note in the hover', () => {
  const [row] = rowsOf([{ id: 'a', label: 'A', totalTokens: 10, success: 2, credit: 12.5, creditRequests: 2 }])
  assert.equal(row.creditText, '12.50')
  assert.doesNotMatch(row.creditText, /\*/)
  assert.doesNotMatch(row.creditTitle, /条有读数/)
})

test('partial coverage is explained in the hover, not marked in the cell', () => {
  // 成功 3 条但只有 1 条带读数 → 这一组的合计不能当全量看
  const [row] = rowsOf([{ id: 'a', label: 'A', totalTokens: 10, success: 3, credit: 4.2, creditRequests: 1 }])
  assert.equal(row.creditText, '4.20')
  assert.doesNotMatch(row.creditText, /\*/, '格子里只有数字（星号已按要求去掉）')
  // 漏传 success 时旧实现会显示「1/0 条有读数」；这里必须是真实的分母
  assert.match(row.creditTitle, /（1\/3 条有读数）/)
  assert.match(row.tip, /（1\/3 条有读数）/)
})

test('estimated totals carry the approximation mark', () => {
  const [row] = rowsOf([{ id: 'a', label: 'A', totalTokens: 10, success: 1, credit: 2.25, creditRequests: 1, creditEstimated: true }])
  assert.equal(row.creditText, '≈2.25')
  assert.match(row.creditTitle, /含预估值/)
})

test('rows without tokens stay out of the ranking, so the column never shows a phantom entry', () => {
  // 只用长度比：数组来自 vm 沙箱，原型与宿主不同，deepEqual 会报「结构相同但不同引用」
  assert.equal(rowsOf([{ id: 'a', label: 'A', totalTokens: 0, credit: 9, creditRequests: 1 }]).length, 0)
  assert.equal(rowsOf(undefined), null, '契约缺这一维时整块不渲染')
})

test('both ranking cards share one component, so the column exists on both', async () => {
  const page = await fs.readFile(new URL('../src/islands/report-page.tsx', import.meta.url), 'utf8')
  // 两张卡都走 RankPanel（账号卡 withBadge、提供商卡不自带徽章）
  assert.match(page, /<RankPanel[^>]*title=\{t\('Top 账号'\)\}/s)
  assert.match(page, /<RankPanel[^>]*title=\{t\('Top 提供商'\)\}/s)
  assert.match(page, /<span className='credit' title=\{row\.creditTitle\}>\{row\.creditText\}<\/span>/)
  // 五列轨道与行内五格必须同序：多一列少一格都会让读数错位
  const css = await fs.readFile(new URL('../../ui/css/page-report.css', import.meta.url), 'utf8')
  assert.match(css, /grid-template-columns: minmax\(0, max-content\) minmax\(56px, 1fr\) 68px 48px 62px/)
})

test('dollar cost gets its own unit-marked reading and never joins the credit total', () => {
  // OpenRouter / Cline 的 $usage.cost$：走成本通道，界面上带 $ 前缀
  const [costRow] = rowsOf([{ id: 'or', label: 'OpenRouter', totalTokens: 900, success: 3, cost: 0.0312, costRequests: 3 }])
  assert.equal(costRow.creditText, '$0.03')
  assert.match(costRow.creditTitle, /（美元成本）/)
  assert.doesNotMatch(costRow.creditText, /积分/, '成本不能混进积分的读数')

  // 同一组两个通道都有（模型维度会出现）：并列显示、各自带标记，绝不相加
  const [mixed] = rowsOf([{
    id: 'm', label: 'M', totalTokens: 900, success: 2,
    credit: 12.5, creditRequests: 1, creditEstimated: true,
    cost: 0.03, costRequests: 2,
  }])
  assert.equal(mixed.creditText, '≈12.50 + $0.03')

  // 小额成本不能被两位小数抹成 0.00（那读起来像「不花钱」）
  const [tiny] = rowsOf([{ id: 'or', label: 'OR', totalTokens: 10, success: 1, cost: 0.000123, costRequests: 1 }])
  assert.equal(tiny.creditText, '<$0.01')
})

test('the model donut tooltip carries the billing reading too', () => {
  // 模型维度在报表里唯一的落点就是这张环形图 —— 它的提示必须能看到消耗，
  // 否则「模型维度的积分」在界面上等于没做。悬停本身是 recharts 的交互层
  // （本轮没动），这里钉的是**它要显示的那段文本**。
  const { donutView } = fixture()
  const view = donutView([
    { model: 'claude-sonnet-4-6', totalTokens: 1_200_000, requests: 4, success: 3, credit: 12.5, creditRequests: 3 },
    { model: 'deepseek-v4.1-flash', totalTokens: 2_256_000, requests: 6, success: 6, cost: 0.000123, costRequests: 6 },
  ], '未知模型')
  const byName = Object.fromEntries(view.data.map(d => [d.name, d.tip]))
  assert.match(byName['claude-sonnet-4-6'], /积分 12\.50/)
  assert.match(byName['claude-sonnet-4-6'], /4 次请求/, '次数说明仍在（改造前那句没被动掉）')
  assert.match(byName['deepseek-v4.1-flash'], /成本 <\$0\.01/, '小额美元要显式标出「不足一分」而不是 $0.00')
  assert.doesNotMatch(byName['deepseek-v4.1-flash'], /积分/, '没有积分读数就不该出现积分段')
})
