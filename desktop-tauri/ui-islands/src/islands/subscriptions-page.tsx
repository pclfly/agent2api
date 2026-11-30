/**
 * 订阅（代理池）面板：内核状态 + 订阅节点表 + 筛选/测速/监听/分页。
 *
 * 数据来自 sidecar 的 /api/pool（所有订阅的 Clash 节点，含未分配端口的）。
 * - 「启用」默认开启，表示节点可被账号下拉选中；禁用后账号不可选并自动停监听。
 * - 「监听」默认关闭，用户可在本表按行或批量开关，或在账号下拉选中时自动开启。
 * - 测速延迟持久化在 sidecar，刷新页面不丢失。
 *
 * 作为「网络代理」页的一个页签呈现（见 proxies-page.tsx）：代理池与订阅源是
 * 同一件事的两层，分成两个侧边栏页面只会让人以为配置有两份。
 */
import * as React from 'react'
import { Button, Switch } from '@ui'
import { t } from '../i18n'
import { proxyPoolOptions } from './accounts-data'
import { clearRotateCooldowns, formatTime } from './proxies-state'
import { changePool, poolKey, runPoolTests, type PoolTest } from './subscriptions-pool-test'
import { KernelBar, KernelDialog, SubscriptionManagerDialog, SubscriptionModal } from './subscriptions-sub-view'
import { downloadKernel, getSnapshot, loadSubscriptions, restartKernel, subscribe, type SubscriptionItem } from './subscriptions-sub-state'

type PoolRow = {
  subId: string
  subName: string
  subEnabled: boolean
  name: string
  enabled?: boolean
  listening?: boolean
  selected?: boolean
  port: number | null
  lastTest?: PoolTest | null
}
type KernelInfo = { installed: boolean; running: boolean; version: string; listenerCount: number; portBase: number; portEnd: number; error?: string } | null
type PoolAction = 'test' | 'enable' | 'disable' | 'listen' | 'unlisten'

const PAGE_SIZE = 50
const rowEnabled = (row: PoolRow): boolean => row.enabled !== false
const rowListening = (row: PoolRow): boolean => row.listening ?? !!row.selected

function syncHostPool(): void {
  void fetch('/api/subscriptions/sync-pool', { method: 'POST', credentials: 'same-origin' })
    .then(() => proxyPoolOptions({ force: true }))
    .catch(() => {})
}

function SubscriptionPoolPanel(): React.ReactElement {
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

  const applyPoolRows = React.useCallback((nextRows: PoolRow[]): void => {
    setRows(nextRows)
    setTests(previous => {
      const merged: Record<string, PoolTest> = { ...previous }
      for (const row of nextRows) {
        if (!row.lastTest) continue
        const key = poolKey(row)
        const prev = merged[key]
        if (!prev || (row.lastTest.at ?? 0) >= (prev.at ?? 0)) {
          merged[key] = row.lastTest
        }
      }
      return merged
    })
  }, [])

  const loadPoolRows = React.useCallback(async (): Promise<void> => {
    try {
      const response = await fetch('/api/subscriptions/manage', { credentials: 'same-origin' })
      const info = await response.json()
      if (!response.ok || !info?.ok) return
      const base = String(info.base).replace(/\/$/, '')
      const auth = { authorization: `Bearer ${info.token}` }
      const [pool, kernelInfo] = await Promise.all([
        fetch(base + '/api/pool', { headers: auth, cache: 'no-store' }).then(r => r.json()),
        fetch(base + '/api/kernel', { headers: auth, cache: 'no-store' }).then(r => r.json()),
      ])
      if (pool?.ok) applyPoolRows(pool.rows || [])
      if (kernelInfo?.ok) setKernel(kernelInfo)
    } catch { /* 忽略单次失败 */ }
  }, [applyPoolRows])

  const reload = React.useCallback(async (): Promise<void> => {
    await loadSubscriptions()
    await loadPoolRows()
  }, [loadPoolRows])

  React.useEffect(() => {
    void reload()
  }, [reload])

  React.useEffect(() => {
    void loadPoolRows()
  }, [snapshot.items.length, snapshot.kernel?.running, loadPoolRows])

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
    const enabled = rows.filter(rowEnabled).length
    const listening = rows.filter(rowListening).length
    const unlistening = rows.length - listening
    const ok = rows.filter(row => tests[poolKey(row)]?.ok).length
    const failed = rows.filter(row => tests[poolKey(row)] && !tests[poolKey(row)].ok).length
    return { enabled, listening, unlistening, ok, failed }
  }, [rows, tests])

  const shown = rows.filter(row => {
    if (provider !== 'all' && row.subId !== provider) return false
    if (status === 'enabled' && !rowEnabled(row)) return false
    if (status === 'listening' && !rowListening(row)) return false
    if (status === 'unassigned' && rowListening(row)) return false
    if (status === 'failed' && tests[poolKey(row)]?.ok !== false) return false
    if (query && !`${row.name} ${row.subName} ${row.port ?? ''}`.toLowerCase().includes(query.toLowerCase())) return false
    return true
  })
  const totalPages = Math.max(1, Math.ceil(shown.length / PAGE_SIZE))
  const current = Math.min(page, totalPages)
  const pageRows = shown.slice((current - 1) * PAGE_SIZE, current * PAGE_SIZE)

  const operate = async (action: PoolAction, items: PoolRow[], single = false): Promise<void> => {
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
        if (active.current === run) {
          setNotice(t('测试完成：成功 {ok} / 失败 {fail}', { ok, fail: completed - ok }))
          syncHostPool()
        }
      } else {
        const startText: Record<Exclude<PoolAction, 'test'>, string> = {
          enable: t('正在启用所选节点…'),
          disable: t('正在禁用所选节点…'),
          listen: t('正在开启节点监听…'),
          unlisten: t('正在关闭节点监听…'),
        }
        const doneText: Record<Exclude<PoolAction, 'test'>, string> = {
          enable: t('启用完成'),
          disable: t('禁用完成'),
          listen: t('已开启监听'),
          unlisten: t('已关闭监听'),
        }
        setNotice(startText[action])
        const result = single
          ? (action === 'enable' || action === 'disable')
            ? await changePool('/api/pool/enable', { subId: items[0].subId, name: items[0].name, enabled: action === 'enable' }, run.signal)
            : await changePool('/api/pool/listen', { subId: items[0].subId, name: items[0].name, listening: action === 'listen' }, run.signal)
          : await changePool('/api/pool/batch', { action, items: items.map(({ subId, name }) => ({ subId, name })) }, run.signal)
        if (active.current !== run) return
        if (result.pool?.rows) applyPoolRows(result.pool.rows)
        if (result.kernel) setKernel(result.kernel)
        setNotice(doneText[action])
        void loadSubscriptions()
        syncHostPool()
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

  const batch = (action: PoolAction): Promise<void> => operate(action, rows.filter(row => selected.has(poolKey(row))))

  const restartSidecar = async (): Promise<void> => {
    setBusy('restart')
    try {
      await fetch('/api/subscriptions/restart', { method: 'POST', credentials: 'same-origin' })
      for (let attempt = 0; attempt < 40; attempt += 1) {
        await new Promise(resolve => window.setTimeout(resolve, 250))
        await loadPoolRows()
        if (rows.length) break
      }
      await loadSubscriptions()
      syncHostPool()
    } finally { setBusy('') }
  }

  return (
    <div className='flex min-h-0 flex-1 flex-col gap-2 overflow-hidden p-3'>
      <div className='flex flex-wrap items-center justify-between gap-2'>
        <div className='flex items-baseline gap-2'>
          <h2 className='m-0 text-[17px] font-semibold'>{t('订阅')}</h2>
          <span className='text-[11px] text-subtle'>
            {t('已启用 {enabled} · 监听中 {listening} · 未监听 {unlistening} · 账号选中未监听节点时自动开启监听', {
              enabled: counts.enabled, listening: counts.listening, unlistening: counts.unlistening,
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
          {/* 轮询候选大量来自订阅节点：冷却清理放在它们旁边最顺手 */}
          <Button size='sm' variant='outline' onClick={() => void clearRotateCooldowns()}>
            {t('清除轮询候选冷却')}
          </Button>
          <Button size='sm' variant='outline' onClick={() => setKernelOpen(true)}>{t('设置')}</Button>
          <Button size='sm' variant='outline' onClick={() => setManageOpen(true)}>
            {t('订阅管理（{n}）', { n: snapshot.items.length })}
          </Button>
          <Button size='sm' variant='outline' onClick={() => void reload()}>{t('刷新')}</Button>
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
          ['listening', t('监听中'), counts.listening],
          ['unassigned', t('未监听'), counts.unlistening],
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
        <Button size='sm' variant='outline' disabled={!selected.size || !!busy} onClick={() => void batch('listen')}>
          {t('批量监听')}
        </Button>
        <Button size='sm' variant='outline' disabled={!selected.size || !!busy} onClick={() => void batch('unlisten')}>
          {t('停止监听')}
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
                        const key = poolKey(row)
                        if (checked) next.add(key); else next.delete(key)
                      }
                      return next
                    })
                  }} />
              </th>
              <th>{t('节点')}</th>
              <th>{t('地址')}</th>
              <th className='ta-center'>{t('启用')}</th>
              <th className='ta-center'>{t('监听')}</th>
              <th>{t('连通性')}</th>
              <th className='ta-right'>{t('操作')}</th>
            </tr>
          </thead>
          <tbody>
            {pageRows.map(row => {
              const key = poolKey(row)
              const enabled = rowEnabled(row)
              const listening = rowListening(row)
              const tested = tests[key]
              return (
                <tr key={key} className={enabled ? '' : 'off'}>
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
                      : <span className='text-subtle'>{listening ? t('等待内核分配端口') : t('未监听')}</span>}
                  </td>
                  <td className='ta-center'>
                    <Switch checked={enabled} disabled={!!busy}
                      aria-label={t('启用节点 {name}', { name: row.name })}
                      onCheckedChange={checked => void operate(checked ? 'enable' : 'disable', [row], true)} />
                  </td>
                  <td className='ta-center'>
                    <Switch checked={listening} disabled={!!busy}
                      aria-label={t('监听节点 {name}', { name: row.name })}
                      onCheckedChange={checked => void operate(checked ? 'listen' : 'unlisten', [row], true)} />
                  </td>
                  <td>
                    {testing.has(key)
                      ? <span className='text-subtle'>{t('测试中…')}</span>
                      : tested
                        ? <div className='flex flex-col gap-0.5'>
                          <span className={tested.ok ? 'font-mono text-success' : 'text-danger'}>
                            {tested.ok ? `${tested.ms} ms` : (tested.error || t('失败'))}
                          </span>
                          {tested.at ? <span className='text-[10px] text-subtle'>{formatTime(tested.at)}</span> : null}
                        </div>
                        : <span className='text-subtle'>{t('未测试')}</span>}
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
              <tr><td colSpan={7} className='empty'>{snapshot.status === 'loading' ? t('加载中…') : t('没有匹配的节点')}</td></tr>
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

      {manageOpen ? <SubscriptionManagerDialog onClose={() => { setManageOpen(false); void reload(); syncHostPool() }} /> : null}
      {kernelOpen ? <KernelDialog kernel={snapshot.kernel} busy={snapshot.busy} onClose={() => { setKernelOpen(false); void reload() }} /> : null}
      {modal ? <SubscriptionModal item={modal.item} disabled={!!snapshot.busy} onClose={() => { setModal(null); void reload(); syncHostPool() }} /> : null}
    </div>
  )
}

export default SubscriptionPoolPanel