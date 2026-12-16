import { afterEach, describe, expect, it } from 'vitest'
import { pruneUsageCache, putUsage } from '../islands/accounts-usage-cache'
import { groupBalanceOf } from '../islands/accounts-usage-group'
import { balanceQueryConfigured, balanceSpecOf, readBalanceQueryChanges } from '../islands/balance-query'

describe('账号分组：共享额度', () => {
  const a1 = { id: 'or-1', provider: 'custom-openrouter' }
  const a2 = { id: 'or-2', provider: 'custom-openrouter' }
  const at = 1_700_000_000_000

  afterEach(() => { pruneUsageCache(new Set()) })

  it('groupBalanceOf 对共享池按池去重，不同池按 USD 累加', () => {
    putUsage('or-1', { available: 140.73, unit: 'USD', sharedPool: true, sharedPoolId: 'openrouter:pool-a', groupPercent: 1.87 }, at)
    putUsage('or-2', { available: 2662.21, unit: 'USD', sharedPool: true, sharedPoolId: 'openrouter:pool-b', groupPercent: 2 }, at)
    const distinct = groupBalanceOf([a1, a2], 'group', at)
    expect(distinct.additive).toBe(true)
    expect(distinct.sharedPool).toBe(2)
    expect(distinct.sum).toBe(2802.94)

    putUsage('or-2', { available: 2662.21, unit: 'USD', sharedPool: true, sharedPoolId: 'openrouter:pool-a', groupPercent: 2 }, at)
    const samePool = groupBalanceOf([a1, a2], 'group', at)
    expect(samePool.additive).toBe(true)
    expect(samePool.sum).toBe(2662.21)
    expect(groupBalanceOf([a2, a1], 'group', at)).toEqual(samePool)
  })

  it('旧数据只取 groupPercent 最低值，不累加金额或采用周期读数', () => {
    putUsage(a1.id, { sharedPool: true, available: 1000, unit: 'USD', groupPercent: '16.5' }, at)
    putUsage(a2.id, { sharedPool: true, sharedPoolId: ' ', available: 20, groupPercent: 80 }, at)
    putUsage('missing', { sharedPool: true, available: 100, windows: [{ remainingPercent: 1 }] }, at)
    expect(groupBalanceOf([a1, a2, { id: 'missing' }], 'filtered', at)).toMatchObject({
      sharedPool: 3, counted: 2, uncountable: 1, additive: false, sum: null, unit: '', scope: 'filtered',
      ratio: { percent: 16.5, windows: [{ label: '', percent: 16.5, unlimited: false }] },
    })
  })

  it('池余额只有百分比时也按旧口径降级，并把比例限制在 0 到 100', () => {
    putUsage(a1.id, { sharedPool: true, sharedPoolId: 'a', available: 25, unit: '%', groupPercent: 125 }, at)
    putUsage(a2.id, { sharedPool: true, sharedPoolId: 'b', available: null, groupPercent: -1 }, at)
    expect(groupBalanceOf([a1], 'group', at).ratio?.percent).toBe(100)
    expect(groupBalanceOf([a1, a2], 'group', at).ratio?.percent).toBe(0)
  })

  it('同单位的普通余额参与合计，异币种和比例不混加，不限额单独计数', () => {
    putUsage(a1.id, { sharedPool: true, sharedPoolId: 'a', available: 8, unit: 'USD' }, at)
    putUsage(a2.id, { sharedPool: true, sharedPoolId: 'b', available: 25, unit: 'CNY' }, at)
    putUsage('legacy', { sharedPool: true, groupPercent: 90 }, at)
    putUsage('unlimited', { sharedPool: true, unlimited: true }, at)
    putUsage('ordinary', { available: 12.25, unit: 'USD' }, at)
    const members = [a1, a2, { id: 'legacy' }, { id: 'unlimited' }, { id: 'ordinary' }]
    expect(groupBalanceOf(members, 'group', at)).toMatchObject({
      sharedPool: 4, counted: 2, uncountable: 2, unlimited: 1, additive: true, sum: 20.25, unit: 'USD',
    })
  })
})

describe('自定义余额查询方案', () => {
  it('OpenRouter 的账户级查询凭证可选，留空不提交，保留 NewAPI 必填规则', () => {
    expect(balanceSpecOf('openrouter')?.fields).toMatchObject([{ key: 'accessToken', secret: true }])
    expect(balanceQueryConfigured({ scheme: 'openrouter' })).toBe(true)
    expect(readBalanceQueryChanges('openrouter', { accessToken: ' ' })).toBeNull()
    expect(balanceQueryConfigured({ scheme: 'new_api' })).toBe(false)
  })

  it('手工新建的自动检测与 NewAPI Key 方案都不需要额外字段', () => {
    expect(balanceSpecOf('auto')).toMatchObject({ label: '自动检测', fields: [] })
    expect(balanceSpecOf('new_api_key')).toMatchObject({ endpoint: '{base}/api/usage/token', fields: [] })
    expect(balanceSpecOf('')).toBeNull()
  })
})
