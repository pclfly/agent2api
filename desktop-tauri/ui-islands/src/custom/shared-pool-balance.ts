import { usageHeadlineAmountOf, usageNumberOrNull } from '../../../ui-shared/usage-readings'
import { t } from '../i18n'

export function sharedPoolReadingOf(entry: Record<string, unknown>) {
  if (entry.sharedPool !== true) return null
  const poolId = typeof entry.sharedPoolId === 'string' ? entry.sharedPoolId.trim() : ''
  const headline = poolId ? usageHeadlineAmountOf(entry) : null
  if (headline && !headline.unlimited && headline.value !== null && headline.unit !== '%') {
    return { ...headline, poolId }
  }
  // 旧读数无法按池去重，只用 groupPercent 参与最低比例比较。
  return { poolId: '', unit: '%', value: usageNumberOrNull(entry.groupPercent), unlimited: false }
}

export function createSharedPoolTotals() {
  const amounts = new Map<string, number>()
  return {
    add(poolId: string, amount: number) {
      amounts.set(poolId, Math.max(amounts.get(poolId) ?? 0, amount))
    },
    total(sum: number) {
      for (const amount of amounts.values()) sum += amount
      return sum
    },
  }
}

export function sharedPoolTitle(count: number, additive: boolean): string {
  if (!count) return ''
  return additive
    ? t('含 {n} 个共享额度账号（同一上游账户下的 Key 共用余额；同一共享池只计一份，不同池按实际余额累加）', { n: count })
    : t('含 {n} 个共享额度账号（旧读数缺少池身份），按最低剩余比例概览，不累加', { n: count })
}
