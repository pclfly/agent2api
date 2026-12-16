import type { ReactNode } from 'react'
import { t } from '../i18n'
import { PROXY_ROTATE_ALL } from '../islands/accounts-data'
import { accountProxyField, type AccountRecord, type PoolItem } from '../islands/accounts-shared'

export function proxyCellRoute(account: AccountRecord, pool: PoolItem[] | null) {
  const field = accountProxyField(account)
  const chained = field === 'frontProxy'
  const proxy = account[field]
  const source = proxy?.config?.source || proxy?.source
  const label = proxy?.label || (source === 'custom' ? t('自定义代理') : t('已设置'))
  const broken = proxy?.error || (chained ? account.proxy?.error : undefined)
  const hasEnabled = pool?.some(item => item.enabled !== false)
  return {
    proxy, source, label, broken, hasEnabled,
    initialItems: chained ? [{ value: '', label: t('移除第一跳（仅用第二跳）') }] : undefined,
    rotateValue: source === 'rotate' && proxy?.config?.all !== false ? PROXY_ROTATE_ALL : undefined,
    rotateItem: chained ? null : {
      value: PROXY_ROTATE_ALL,
      label: `${t('轮询（故障切换）')}${source === 'rotate' && broken ? t('（不可用）') : ''}`,
      disabled: hasEnabled === false,
    },
    ariaLabel: chained ? t('第一跳代理') : t('出网代理'),
    title: chained && !broken ? t('第一跳：{first} → 第二跳：{second}；此处改选只修改第一跳，第二跳保持不变', {
      first: label, second: account.proxy?.label || t('第二跳'),
    }) : undefined,
    secondLabel: chained ? account.proxy?.label || '' : null,
  }
}

export function ProxyCellDetails({ route, children }: {
  route: ReturnType<typeof proxyCellRoute>
  children: ReactNode
}) {
  return <div className='min-w-0'>
    {children}
    {route.secondLabel !== null ? <span className='mt-1 block min-w-0 max-w-full truncate text-xs text-muted-foreground'
      title={t('第二跳：{label}', { label: route.secondLabel || t('已设置') })}>
      → {route.secondLabel || t('第二跳')}
    </span> : null}
    {route.source === 'rotate' ? <RotateNodes proxy={route.proxy} /> : null}
  </div>
}

function RotateNodes({ proxy }: { proxy: AccountRecord['proxy'] }) {
  const rotate = proxy?.rotate
  const current = rotate?.current?.name || rotate?.current?.id || ''
  const standby = rotate?.standby?.name || rotate?.standby?.id || ''
  const cooled = Number(rotate?.cooled) || 0
  if (!current && !standby) return null
  return <span
    className='mt-1 block min-w-0 max-w-full truncate text-xs text-muted-foreground'
    title={[
      current ? t('主用：{name}', { name: current }) : '',
      standby ? t('备用：{name}', { name: standby }) : '',
      cooled ? t('{n} 条候选在冷却中', { n: cooled }) : '',
      t('端口就绪不代表上游健康；可在「网络代理」页清除轮询候选冷却'),
    ].filter(Boolean).join('\n')}
  >
    {current ? <>{t('主用')} {current}</> : null}
    {standby ? <span className='opacity-60'> / {t('备用')} {standby}</span> : null}
    {cooled ? <span className='opacity-60'> · {t('冷却 {n}', { n: cooled })}</span> : null}
  </span>
}
