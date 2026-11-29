/**
 * 代理池页（按旧版截图还原）：内核状态 + 订阅节点池表格 + 筛选/测速/分页。
 *
 * 数据来自 sidecar 的 /api/pool（所有订阅的 Clash 节点，含未分配端口的）。
 * “启用”= 手动加入内核监听列表；未启用的行显示“未分配端口”。
 */
import * as React from 'react'
import { createRoot } from 'react-dom/client'
import { Badge, Button } from '@ui'
import { mountOnPage } from '../island-lazy'
import { t } from '../i18n'
import { changePool, poolKey, runPoolTests, type PoolTest } from './subscriptions-pool-test'
import { KernelBar, KernelDialog, SubscriptionManagerDialog, SubscriptionModal } from './subscriptions-sub-view'
import { downloadKernel, getSnapshot, loadSubscriptions, restartKernel, subscribe, type SubscriptionItem } from './subscriptions-sub-state'

type PoolRow = { subId: string; subName: string; subEnabled: boolean; name: string; selected: boolean; port: number | null }
type KernelInfo = { installed: boolean; running: boolean; version: string; listenerCount: number; portBase: number; portEnd: number; error?: string } | null

const PAGE_SIZE = 50

function PoolPage(): React.ReactElement {
  const snapshot = React.useSyncExternalStore(subscribe, getSnapshot)
  const [rows, setRows] = React.useState<PoolRow[]>([])
  const [kernel, setKernel] = React.useState<KernelInfo>(null)
  const [query, setQuery] = React.useState('')
  const [provider, setProvider] = React.useState('all')
  const [status, setStatus] = React.useState('all')
  const [page, setPage] = React.useState(1)
  const [tests, setTests] = React.useState<Record<string, PoolTest>>({})
  const [testing, setTesting] = React.useState<Set<string>>(new Set())
  const [busy, setBusy] = React.useState('')
  const [selected, setSelected] = React.useState<Set<string>>(new Set())
  const [notice, setNotice] = React.useState('')
  const active = React.useRef<AbortController | null>(null)
  React.useEffect(() => () => { active.current?.abort(); active.current = null }, [])
  const [manageOpen, setManageOpen] = React.useState(false)
  const [kernelOpen, setKernelOpen] = React.useState(false)
  const [modal, setModal] = React.useState<{ item: SubscriptionItem | null } | null>(null)

  const loadPoolRows = React.useCallback(async (): Promise<void> => {
    try {
      const response = await fetch('/api/subscriptions/manage', { credentials: 'same-origin' })
      const info = await response.json()
      if (!response.ok || !info?.ok) return
      const base = String(info.base).replace(/\/$/, '')
      const auth = { authorization: `Bearer ${info.token}` }
      const pool = await fetch(base + '/api/pool', { headers: auth }).then(r => r.json())
      const kernelInfo = await fetch(base + '/api/kernel', { headers: auth }).then(r => r.json())
      if (pool?.ok) setRows(pool.rows || [])
      if (kernelInfo?.ok) setKernel(kernelInfo)
    } catch { /* 忽略单次失败 */ }
  }, [])

  const reload = React.useCallback(async (): Promise<void> => {
    await loadSubscriptions()
    await loadPoolRows()
  }, [])

  // 通过 sidecar 连接读取 pool（状态层已处理 base/token）。
  const loadPool = React.useCallback(async (): Promise<void> => {
    await loadSubscriptions()
  }, [])

  React.useEffect(() => {
    void loadPool()
    void reload()
  }, [loadPool, reload])

  // sidecar 的 /api/pool 与宿主不同源，直接 fetch 会失败；页面用状态层订阅数 +
  // 每个订阅的 kernel-nodes 聚合。这里改用 sidecar 连接（由状态层暴露 base/token
  // 不便于外部使用），因此由 /api/pool 的宿主代理不可用 —— 见下方 fallback。
  React.useEffect(() => {
    let alive = true
    void (async () => {
      try {
        const response = await fetch('/api/subscriptions/manage', { credentials: 'same-origin' })
        const info = await response.json()
        if (!response.ok || !info?.ok) return
        const base = String(info.base).replace(/\/$/, '')
        const auth = { authorization: `Bearer ${info.token}`, 'content-type': 'application/json' }
        const [poolResponse, kernelResponse] = await Promise.all([
          fetch(base + '/api/pool', { headers: auth }),
          fetch(base + '/api/kernel', { headers: auth }),
        ])
        const pool = await poolResponse.json()
        const kernelInfo = await kernelResponse.json()
        if (!alive) return
        if (pool?.ok) setRows(pool.rows || [])
        if (kernelInfo?.ok) setKernel(kernelInfo)
      } catch { /* 错误由状态层/页面提示 */ }
    })()
    return () => { alive = false }
  }, [snapshot.items.length, snapshot.kernel?.running])

  const providers = React.useMemo(() => {
    const map = new Map<string, { id: string; name: string; count: number }>()
    for (const row of rows) {
      const entry = map.get(row.subId) || { id: row.subId, name: row.subName, count: 0 }
      entry.count += 1
      map.set(row.subId, entry)
    }
    return [...map.values()]
  }, [rows])

  const counts = React.useMemo(() => {
    const enabled = rows.filter(row => row.selected).length
    const unassigned = rows.length - enabled
    const ok = rows.filter(row => tests[`${row.subId}::${row.name}`]?.ok).length
    const failed = rows.filter(row => tests[`${row.subId}::${row.name}`] && !tests[`${row.subId}::${row.name}`].ok).length
    return { enabled, unassigned, ok, failed }
  }, [rows, tests])

  const shown = rows.filter(row => {
    if (provider !== 'all' && row.subId !== provider) return false
    if (status === 'enabled' && !row.selected) return false
    if (status === 'unassigned' && row.selected) return false
    if (status === 'failed' && tests[poolKey(row)]?.ok !== false) return false
    if (query && !`${row.name} ${row.subName} ${row.port ?? ''}`.toLowerCase().includes(query.toLowerCase())) return false
    return true
  })
  const totalPages = Math.max(1, Math.ceil(shown.length / PAGE_SIZE))
  const current = Math.min(page, totalPages)
  const pageRows = shown.slice((current - 1) * PAGE_SIZE, current * PAGE_SIZE)

  const operate = async (action: 'test' | 'enable' | 'disable', items: PoolRow[], single = false): Promise<void> => {
    if (!items.length || active.current) return
    const run = new AbortController()
    active.current = run
    setBusy(single ? poolKey(items[0]) : action === 'test' ? 'batch-test' : 'batch-toggle')
    let completed = 0, ok = 0
    const total = items.length
    const progress = (): string => t('正在测试：已完成 {done} / {total}，成功 {ok}，失败 {fail}', { done: completed, total, ok, fail: completed - ok })
    try {
      if (action === 'test') {
        setNotice(progress())
        setTests(previous => {
          const next = { ...previous }
          for (const item of items) delete next[poolKey(item)]
          return next
        })
        await runPoolTests(items, run, (key, result) => {
          if (active.current !== run || run.signal.aborted) return
          ++completed
          if (result.ok) ++ok
          setTests(previous => ({ ...previous, [key]: result }))
          setTesting(previous => { const next = new Set(previous); next.delete(key); return next })
          setNotice(progress())
        }, key => { if (active.current === run) setTesting(previous => new Set(previous).add(key)) })
        if (active.current === run) setNotice(t('测试完成：成功 {ok} / 失败 {fail}', { ok, fail: completed - ok }))
      } else {
        setNotice(action === 'enable' ? t('正在启用所选节点…') : t('正在禁用所选节点…'))
        const result = single
          ? await changePool('/api/pool/toggle', { subId: items[0].subId, name: items[0].name, enabled: action === 'enable' }, run.signal)
          : await changePool('/api/pool/batch', { action, items: items.map(({ subId, name }) => ({ subId, name })) }, run.signal)
        if (active.current !== run) return
        if (result.pool?.rows) setRows(result.pool.rows)
        if (result.kernel) setKernel(result.kernel)
        setNotice(action === 'enable' ? t('启用完成') : t('禁用完成'))
      }
    } catch (error) {
      if (active.current !== run) return
      const reason = error instanceof Error ? error.message : String(error)
      if (action === 'test') {
        const cancelled = error instanceof Error && error.name === 'AbortError'
        setNotice(cancelled ? t('已取消测速：已完成 {done} / {total}', { done: completed, total })
          : t('测速中断：{error}（已完成 {done} / {total}）', { error: reason, done: completed, total }))
      } else setNotice(t('操作失败：{error}', { error: reason }))
    } finally {
      if (active.current === run) { active.current = null; setBusy(''); setTesting(new Set()) }
    }
  }

  const batch = (action: 'test' | 'enable' | 'disable'): Promise<void> => operate(action, rows.filter(row => selected.has(poolKey(row))))

  const restartSidecar = async (): Promise<void> => {
    setBusy('restart')
    try {
      await fetch('/api/subscriptions/restart', { method: 'POST', credentials: 'same-origin' })
      for (let attempt = 0; attempt < 40; attempt += 1) {
        await new Promise(resolve => window.setTimeout(resolve, 250))
        await loadPoolRows()
        if (rows.length) break
      }
    } finally { setBusy('') }
  }

  return (
    <div className='flex min-h-0 flex-1 flex-col gap-2 overflow-hidden p-3'>
      <div className='flex flex-wrap items-center justify-between gap-2'>
        <div className='flex items-baseline gap-2'>
          <h2 className='m-0 text-[17px] font-semibold'>{t('代理池')}</h2>
          <span className='text-[11px] text-subtle'>
            {t('已启用候选 {enabled} · 已配置端口 {ports} · 待按需启动 {unassigned} · 订阅与 Clash 的出口自动镜像进来', {
              enabled: counts.enabled, ports: counts.enabled, unassigned: counts.unassigned,
            })}
          </span>
        </div>
        <div className='flex flex-wrap items-center gap-2'>
          {!snapshot.kernel?.installed ? (
            <Button size='sm' variant='outline' disabled={!!busy} onClick={() => { void downloadKernel() }}>
              {t('下载内核')}
            </Button>
          ) : null}
          {snapshot.kernel?.installed && !snapshot.kernel.running ? (
            <Button size='sm' variant='outline' disabled={!!busy} onClick={() => { void restartKernel() }}>
              {t('启动内核')}
            </Button>
          ) : null}
          <Button size='sm' variant='outline' disabled={!!busy} onClick={() => void restartSidecar()}>
            {busy === 'restart' ? t('重启中…') : t('重启 sidecar')}
          </Button>
          <Button size='sm' variant='outline' onClick={() => setKernelOpen(true)}>{t('设置')}</Button>
          <Button size='sm' variant='outline' onClick={() => setManageOpen(true)}>
            {t('订阅管理（{n}）', { n: snapshot.items.length })}
          </Button>
          <Button size='sm' variant='outline' onClick={() => void loadPool()}>{t('刷新')}</Button>
          <Button size='sm' onClick={() => setModal({ item: null })}>{t('＋ 新增订阅')}</Button>
        </div>
      </div>

      <KernelBar kernel={snapshot.kernel} onOpen={() => setKernelOpen(true)} />

      <div className='flex flex-wrap items-center gap-2'>
        <input
          className='h-8 w-[220px] rounded-md border border-border bg-transparent px-2 text-[12px]'
          placeholder={t('搜索名称 / 地址 / 端口')} value={query}
          onChange={event => { setQuery(event.target.value); setPage(1) }}
        />
        <select className='h-8 rounded-md border border-border bg-transparent px-2 text-[12px]'
          value={provider} onChange={event => { setProvider(event.target.value); setPage(1) }}>
          <option value='all'>{t('全部提供方')}</option>
          {providers.map(item => <option key={item.id} value={item.id}>{item.name} {item.count}</option>)}
        </select>
        {[
          ['all', t('全部'), rows.length],
          ['enabled', t('已启用'), counts.enabled],
          ['unassigned', t('未分配端口'), counts.unassigned],
          ['failed', t('测试失败'), counts.failed],
        ].map(([key, label, count]) => (
          <Button key={String(key)} size='sm' variant={status === key ? 'default' : 'outline'}
            onClick={() => { setStatus(String(key)); setPage(1) }}>
            {label} {count}
          </Button>
        ))}
        <span className='mx-2 h-5 w-px bg-border' />
        <Button size='sm' variant='outline' disabled={!selected.size || !!busy} onClick={() => void batch('test')}>
          {t('批量测试')} {selected.size || ''}
        </Button>
        <Button size='sm' variant='outline' disabled={!selected.size || !!busy} onClick={() => void batch('enable')}>
          {t('批量启用')}
        </Button>
        <Button size='sm' variant='outline' disabled={!selected.size || !!busy} onClick={() => void batch('disable')}>
          {t('批量禁用')}
        </Button>
        {busy === 'batch-test' ? <Button size='sm' variant='ghost' onClick={() => active.current?.abort()}>{t('取消测速')}</Button> : null}
        <span className='ml-auto text-[11px] text-subtle'>
          {t('显示 {shown} / 共 {total} 个出口', { shown: shown.length, total: rows.length })}
        </span>
      </div>

      {notice ? <p role='status' aria-live='polite' className='m-0 text-[11px] text-subtle'>{notice}</p> : null}

      <div className='min-h-0 flex-1 overflow-auto rounded-md border border-border'>
        <table className='models-table w-full'>
          <thead className='sticky top-0 z-10 bg-surface'>
            <tr>
              <th className='w-8'>
                <input type='checkbox' aria-label={t('全选筛选结果')} title={t('全选筛选结果（含其他页）')} disabled={!!busy}
                  checked={shown.length > 0 && shown.every(row => selected.has(poolKey(row)))}
                  onChange={event => {
                    const checked = event.currentTarget.checked
                    setSelected(previous => {
                      const next = new Set(previous)
                      for (const row of shown) {
                        const key = `${row.subId}::${row.name}`
                        if (checked) next.add(key); else next.delete(key)
                      }
                      return next
                    })
                  }} />
              </th>
              <th>{t('节点')}</th>
              <th>{t('地址')}</th>
              <th className='ta-center'>{t('启用')}</th>
              <th>{t('连通性')}</th>
              <th className='ta-right'>{t('操作')}</th>
            </tr>
          </thead>
          <tbody>
            {pageRows.map(row => {
              const key = `${row.subId}::${row.name}`
              const tested = tests[key]
              return (
                <tr key={key} className={row.selected ? '' : 'off'}>
                  <td className='w-8'>
                    <input type='checkbox' aria-label={t('选择 {name}', { name: row.name })} checked={selected.has(key)} disabled={!!busy}
                      onChange={event => {
                        const checked = event.currentTarget.checked
                        setSelected(previous => {
                          const next = new Set(previous)
                          if (checked) next.add(key); else next.delete(key)
                          return next
                        })
                      }} />
                  </td>
                  <td>
                    <div className='flex flex-col gap-0.5'>
                      <b>{row.subName} · {row.name}</b>
                      <span className='text-[10px] text-subtle'>{t('订阅 {name}', { name: row.subName })}</span>
                    </div>
                  </td>
                  <td>
                    {row.port
                      ? <span className='font-mono text-[12px]'>127.0.0.1:{row.port}</span>
                      : <span className='text-subtle'>{t('未分配端口')}</span>}
                  </td>
                  <td className='ta-center'>
                    <input type='checkbox' checked={row.selected} disabled={!!busy}
                      onChange={event => void operate(event.target.checked ? 'enable' : 'disable', [row], true)} />
                  </td>
                  <td>
                    {tested
                      ? <span className={tested.ok ? 'text-success' : 'text-danger'}>
                        {tested.ok ? `${tested.ms}ms` : (tested.error || t('失败'))}
                      </span>
                      : <span className='text-subtle'>{testing.has(key) ? t('测试中…') : t('未测试')}</span>}
                  </td>
                  <td className='ta-right'>
                    <Button size='sm' variant='ghost' disabled={!!busy} onClick={() => void operate('test', [row], true)}>
                      {testing.has(key) ? t('测试中…') : t('测试')}
                    </Button>
                  </td>
                </tr>
              )
            })}
            {!pageRows.length ? (
              <tr><td colSpan={6} className='empty'>{snapshot.status === 'loading' ? t('加载中…') : t('没有匹配的节点')}</td></tr>
            ) : null}
          </tbody>
        </table>
      </div>

      <div className='flex flex-wrap items-center justify-end gap-3 text-[11px] text-subtle'>
        <span>{t('共 {n} 条 · 当前第 {from}-{to} 条', {
          n: shown.length, from: shown.length ? (current - 1) * PAGE_SIZE + 1 : 0,
          to: Math.min(current * PAGE_SIZE, shown.length),
        })}</span>
        <select className='h-7 rounded border border-border bg-transparent px-1' value={PAGE_SIZE} disabled>
          <option value={PAGE_SIZE}>{t('每页 {n}', { n: PAGE_SIZE })}</option>
        </select>
        <Button size='sm' variant='outline' disabled={current <= 1} onClick={() => setPage(current - 1)}>{t('上一页')}</Button>
        <Button size='sm' variant='outline' disabled={current >= totalPages} onClick={() => setPage(current + 1)}>{t('下一页')}</Button>
        <span>{t('第 {page} / {total} 页', { page: current, total: totalPages })}</span>
      </div>

      {manageOpen ? <SubscriptionManagerDialog onClose={() => setManageOpen(false)} /> : null}
      {kernelOpen ? <KernelDialog kernel={snapshot.kernel} busy={snapshot.busy} onClose={() => setKernelOpen(false)} /> : null}
      {modal ? <SubscriptionModal item={modal.item} disabled={!!snapshot.busy} onClose={() => setModal(null)} /> : null}
    </div>
  )
}

function ensureSection(): void {
  if (document.querySelector('.page[data-page="subscriptions"]')) return
  const anchor = document.querySelector('.page[data-page="proxies"]')
  const parent = anchor?.parentElement
  if (!parent) return
  const section = document.createElement('section')
  section.className = 'page'
  section.dataset.page = 'subscriptions'
  parent.appendChild(section)
}

ensureSection()

mountOnPage('subscriptions', '.page[data-page="subscriptions"]', () => {
  const host = document.querySelector<HTMLElement>('.page[data-page="subscriptions"]')
  if (!host) return
  host.replaceChildren()
  const container = document.createElement('div')
  container.className = 'flex min-h-0 flex-1 flex-col'
  host.appendChild(container)
  createRoot(container).render(<PoolPage />)
})