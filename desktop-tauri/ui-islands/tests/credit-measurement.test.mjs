/**
 * 计费读数的展示口径：**两个单位、固定两位小数、`—` 不等于 `0`**。
 *
 * 三条边界各自会骗人一次，所以都单独立断言：
 *   1. 没读数（`null` / 缺省）显示 `—`，而「读了、合计确实是 0」显示 `0.00`；
 *   2. 两位小数不能把一笔真实的小额消耗抹成 `0.00`（单笔美元成本常是
 *      0.0001 量级）—— 小于阈值时如实写 `<0.01`；
 *   3. 美元与积分是**两条独立通道**，各有各的合计与覆盖率，绝不相加。
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import {
  creditCellText, creditReadings, creditReadingNote, formatCreditAmount,
} from '../src/islands/credit-measurement.ts'

const t = (key, params = {}) => String(key).replace(/\{(\w+)\}/g, (m, k) => params[k] ?? m)

test('unknown is distinct from a measured zero', () => {
  for (const item of [{}, { credit: null }, { credit: NaN }, { cost: null }]) {
    assert.deepEqual(creditReadings(item), [])
    assert.equal(creditCellText(creditReadings(item)), '—')
  }
  // 读了、确实是 0（限免档）：要显示 0.00，不能显示「—」
  const zero = creditReadings({ credit: 0, creditRequests: 2, success: 2 })
  assert.equal(zero.length, 1)
  assert.equal(zero[0].text, '0.00')
  assert.equal(creditCellText(zero), '0.00')
})

test('report readings keep two decimals', () => {
  assert.equal(formatCreditAmount(12.5, 'native'), '12.50')
  assert.equal(formatCreditAmount(0.375, 'native'), '0.38')
  assert.equal(formatCreditAmount(100, 'native'), '100.00')
  assert.equal(formatCreditAmount(0.0301, 'cost'), '$0.03')
})

test('a real but tiny amount never rounds down to a believable zero', () => {
  // 0.000123 美元：toFixed(2) 是 0.00 —— 那读起来像「不花钱」，方向正好相反
  assert.equal(formatCreditAmount(0.000123, 'cost'), '<$0.01')
  assert.equal(formatCreditAmount(0.004, 'native'), '<0.01')
  // 恰好为 0 时仍是 0.00（那是「确实没花钱」，与「小于阈值」不同）
  assert.equal(formatCreditAmount(0, 'cost'), '$0.00')
})

test('the estimate mark shows, and coverage is left to the hover note', () => {
  const [native] = creditReadings({ credit: 1.5, creditRequests: 1, creditEstimated: true, success: 3 })
  assert.equal(native.estimated, true)
  assert.equal(native.partial, true, '3 条成功里只有 1 条带读数 = 覆盖不全')
  // 展示文本只有 `≈` 与数字：星号已按要求拿掉，覆盖率只走悬停说明
  assert.equal(creditCellText([native]), '≈1.50')
  assert.doesNotMatch(creditCellText([native]), /\*/, '数字后面不该再有星号')
  assert.match(creditReadingNote(native, t), /1\/3 条有读数/, '覆盖率仍在悬停里如实说明')
  // 覆盖满时两个标记都不出现
  const [full] = creditReadings({ credit: 12.5, creditRequests: 3, success: 3 })
  assert.equal(full.estimated, false)
  assert.equal(full.partial, false)
  assert.equal(creditCellText([full]), '12.50')
  // 没有成功请求时不算「覆盖不全」—— 没有东西可覆盖
  const [none] = creditReadings({ credit: 1, creditRequests: 0, success: 0 })
  assert.equal(none.partial, false)
})

test('dollars and credits are two channels that never add up', () => {
  const readings = creditReadings({
    credit: 12.5, creditRequests: 2, creditEstimated: false,
    cost: 0.03, costRequests: 2, success: 2,
  })
  assert.equal(readings.length, 2)
  assert.deepEqual(readings.map(r => r.unit), ['native', 'cost'])
  assert.equal(creditCellText(readings), '12.50 + $0.03')
  // 两条通道各带各的覆盖率（都在悬停里）：美元只统计到一半请求时，
  // 说明也只挂在美元那一段
  assert.equal(creditCellText(creditReadings({
    credit: 12.5, creditRequests: 2, cost: 0.03, costRequests: 1, success: 2,
  })), '12.50 + $0.03')
  // 美元那条不受 `creditEstimated` 影响：预估值只对原生计费的家生产
  const costOnly = creditReadings({ cost: 0.03, costRequests: 1, creditEstimated: true, success: 1 })
  assert.equal(costOnly.length, 1)
  assert.equal(costOnly[0].unit, 'cost')
  assert.equal(costOnly[0].estimated, false)
})

test('hover notes name the unit and the coverage', () => {
  const [cost] = creditReadings({ cost: 0.03, costRequests: 1, success: 4 })
  assert.equal(creditReadingNote(cost, t), '（美元成本）（1/4 条有读数）')
  const [native] = creditReadings({ credit: 2, creditRequests: 1, creditEstimated: true, success: 1 })
  assert.equal(creditReadingNote(native, t), '（含预估值）')
  // 满覆盖的实报：没有任何附加说明
  const [plain] = creditReadings({ credit: 2, creditRequests: 1, success: 1 })
  assert.equal(creditReadingNote(plain, t), '')
})

test('ledger readings are measured, so they never carry the estimate mark', () => {
  // 小浣熊「今天」的账号/提供商行：数字来自上游账单，不是 Token 估算
  const [native] = creditReadings({
    credit: 4431, creditRequests: 3, creditEstimated: false,
    creditSource: 'ledger', success: 3,
  })
  assert.equal(native.estimated, false)
  assert.equal(native.ledger, true)
  assert.equal(creditCellText([native]), '4431.00', '实测值不带 ≈')
  const note = creditReadingNote(native, t)
  assert.match(note, /上游账单实测/, '悬停要说明来源')
  assert.doesNotMatch(note, /含预估值/, '实测值不该再说“含预估”')

  // 老后端没有 creditSource：按请求侧采集处理，不能误标成账单
  const [plain] = creditReadings({ credit: 1, creditRequests: 1, success: 1 })
  assert.equal(plain.ledger, false)
  assert.doesNotMatch(creditReadingNote(plain, t), /上游账单实测/)

  // 美元成本通道没有账单口径
  const [cost] = creditReadings({ cost: 0.03, costRequests: 1, creditSource: 'ledger', success: 1 })
  assert.equal(cost.ledger, false)
})
