/**
 * 订阅管理页：旧版订阅面板的完整形态（常驻表格 + 内核状态条）。
 *
 * 旧版把表格放在弹窗里；这里按“原界面全部移植”的要求改成页面常驻，
 * 新增/编辑、监听、内核设置仍复用旧版弹窗组件。
 */
import * as React from 'react'
import { createRoot } from 'react-dom/client'
import { Badge, Button } from '@ui'
import { mountOnPage } from '../island-lazy'
import { t } from '../i18n'
import { formatTime } from './proxies-state'
import { KernelBar, KernelDialog, ListenDialog, SubscriptionModal } from './subscriptions-sub-view'
import {
  getSnapshot, loadSubscriptions, refreshSubscription, removeSubscription,
  setSubscriptionEnabled, subscribe, testSubscription, downloadKernel, restartKernel, stopKernel,
  type SubscriptionItem,
} from './subscriptions-sub-state'

function shortUrl(url: string): string {
  try {
    const parsed = new URL(url)
    return parsed.host + (parsed.pathname !== '/' ? '/…' : '')
  } catch {
    return url.slice(0, 60)
  }
}

function SubscriptionPage(): React.ReactElement {
  const snapshot = React.useSyncExternalStore(subscribe, getSnapshot)
  const [modal, setModal] = React.useState<{ item: SubscriptionItem | null } | null>(null)
  const [listenItem, setListenItem] = React.useState<SubscriptionItem | null>(null)
  const [kernelOpen, setKernelOpen] = React.useState(false)
  const [restarting, setRestarting] = React.useState(false)
  const [notice, setNotice] = React.useState('')
  const [tests, setTests] = React.useState<Record<string, string>>({})

  React.useEffect(() => { void loadSubscriptions() }, [])

  const restartSidecar = async (): Promise<void> => {
    setRestarting(true)
    setNotice(t('正在重启 sidecar…'))
    try {
      const response = await fetch('/api/subscriptions/restart', { method: 'POST', credentials: 'same-origin' })
      const body = await response.json().catch(() => null)
      if (!response.ok || body?.ok === false) throw new Error(body?.error || `HTTP ${response.status}`)
      for (let attempt = 0; attempt < 40; attempt += 1) {
        await new Promise(resolve => window.setTimeout(resolve, 250))
        await loadSubscriptions()
        if (getSnapshot().status === 'ready') break
      }
      setNotice(t('sidecar 已重启并重新连接'))
    } catch (error) {
      setNotice(t('重启失败：{error}', { error: String(error) }))
    } finally {
      setRestarting(false)
    }
  }

  return (
    <div className='flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4'>
      <div className='flex flex-wrap items-end justify-between gap-3'>
        <div>
          <h2 className='m-0 text-[20px] font-semibold'>{t('订阅管理')}</h2>
          <p className='m-0 mt-1 text-xs text-subtle'>
            {snapshot.status === 'loading' ? t('加载中…') : t('{n} 条订阅', { n: snapshot.items.length })}
            {' · '}
            {t('在线订阅每 24 小时由内核自动刷新；本地 YAML 不刷新')}
          </p>
        </div>
        <div className='flex flex-wrap items-center gap-2'>
          <Button size='sm' variant='outline' disabled={restarting} onClick={() => void restartSidecar()}>
            {restarting ? t('重启中…') : t('重启 sidecar')}
          </Button>
          {snapshot.kernel && !snapshot.kernel.installed ? (
            <Button size='sm' variant='outline' disabled={!!snapshot.busy}
              onClick={() => { void downloadKernel().then(r => { if (!r.ok) setNotice(r.error || t('下载失败')); else setNotice(t('内核已下载并自动启动')) }) }}>
              {t('下载内核')}
            </Button>
          ) : null}
          {snapshot.kernel?.installed && !snapshot.kernel.running ? (
            <Button size='sm' variant='outline' disabled={!!snapshot.busy}
              onClick={() => { void restartKernel().then(r => { if (!r.ok) setNotice(r.error || t('启动失败')); else setNotice(t('内核已启动')) }) }}>
              {t('启动内核')}
            </Button>
          ) : null}
          {snapshot.kernel?.running ? (
            <>
              <Button size='sm' variant='outline' disabled={!!snapshot.busy}
                onClick={() => { void restartKernel().then(r => { if (!r.ok) setNotice(r.error || t('重启失败')); else setNotice(t('内核已重启')) }) }}>
                {t('重启内核')}
              </Button>
              <Button size='sm' variant='outline' disabled={!!snapshot.busy}
                onClick={() => { void stopKernel().then(r => { if (!r.ok) setNotice(r.error || t('停止失败')); else setNotice(t('内核已停止')) }) }}>
                {t('停止内核')}
              </Button>
            </>
          ) : null}
          <Button size='sm' variant='outline' onClick={() => setKernelOpen(true)}>{t('内核设置')}</Button>
          <Button size='sm' variant='outline' disabled={!!snapshot.busy} onClick={() => void loadSubscriptions()}>
            {t('刷新列表')}
          </Button>
          <Button size='sm' disabled={!!snapshot.busy} onClick={() => setModal({ item: null })}>
            {t('＋ 新增订阅')}
          </Button>
        </div>
      </div>

      <KernelBar kernel={snapshot.kernel} onOpen={() => setKernelOpen(true)} />

      {notice ? <p className='m-0 text-xs text-subtle'>{notice}</p> : null}
      {snapshot.status === 'error' ? <p className='m-0 text-sm text-danger'>{snapshot.error}</p> : null}

      <div className='models-table-wrap'>
        <table className='models-table'>
          <colgroup>
            <col className='w-[20%]' />
            <col className='w-[26%]' />
            <col className='w-[9%]' />
            <col className='w-[14%]' />
            <col className='w-[8%]' />
            <col className='w-[23%]' />
          </colgroup>
          <thead>
            <tr>
              <th>{t('名称')}</th>
              <th>{t('订阅来源')}</th>
              <th className='ta-center'>{t('节点')}</th>
              <th>{t('上次同步')}</th>
              <th className='ta-center'>{t('启用')}</th>
              <th className='ta-right'>{t('操作')}</th>
            </tr>
          </thead>
          <tbody>
            {snapshot.items.length ? snapshot.items.map(item => {
              const local = item.kind === 'file'
              const isBusy = snapshot.busy === `refresh:${item.id}`
                || snapshot.busy === `toggle:${item.id}`
                || snapshot.busy === `remove:${item.id}`
              const sync = snapshot.kernel?.providerSync?.[item.id]
              return (
                <tr key={item.id} className={item.enabled ? '' : 'off'}>
                  <td>
                    <b>{item.name || t('未命名')}</b>
                    {tests[item.id] ? <div className='text-[10px] text-subtle'>{tests[item.id]}</div> : null}
                  </td>
                  <td>
                    <span className='font-mono text-[12px] text-text-2' title={local ? item.fileName : item.url}>
                      {local ? (item.fileName || t('本地 YAML 文件')) : shortUrl(item.url)}
                    </span>
                    <Badge variant='secondary' shape='tag' className='ml-1'>{local ? t('本地文件') : t('链接')}</Badge>
                  </td>
                  <td className='ta-center'>
                    {item.nodeCount > 0
                      ? <Badge variant='secondary'>{t('{n} 个', { n: item.nodeCount })}</Badge>
                      : <span className='text-subtle'>{t('—')}</span>}
                  </td>
                  <td>
                    {sync?.at
                      ? <span className='text-[12px] text-text-2' title={formatTime(sync.at)}>
                        {new Date(sync.at).toLocaleString('zh-CN', { hour12: false })}
                      </span>
                      : <span className='text-subtle'>{local ? t('导入时') : t('未同步')}</span>}
                  </td>
                  <td className='ta-center'>
                    <input type='checkbox' checked={item.enabled} disabled={!!snapshot.busy}
                      aria-label={t('启用「{name}」', { name: item.name })}
                      onChange={event => void setSubscriptionEnabled(item, event.target.checked)} />
                  </td>
                  <td>
                    <div className='row-actions'>
                      <Button variant='ghost' size='sm' disabled={isBusy || !!snapshot.busy || !item.enabled}
                        onClick={() => void refreshSubscription(item.id)}>
                        {isBusy ? t('更新中…') : t('立即更新')}
                      </Button>
                      <Button variant='ghost' size='sm' disabled={!!snapshot.busy}
                        onClick={() => { void testSubscription(item.id).then(result => {
                          setTests(previous => ({ ...previous, [item.id]: result.ok
                            ? (result.results || []).map(one => `${one.name}: ${one.ok ? `${one.ms}ms` : (one.error || t('失败'))}`).join('；')
                            : (result.error || t('测速失败')) }))
                        }) }}>{t('测速')}</Button>
                      <Button variant='ghost' size='sm' disabled={!!snapshot.busy}
                        onClick={() => setListenItem(item)}>{t('监听')}</Button>
                      <Button variant='ghost' size='sm' disabled={!!snapshot.busy}
                        onClick={() => setModal({ item })}>{t('编辑')}</Button>
                      <Button variant='destructive' size='sm' disabled={!!snapshot.busy}
                        onClick={() => {
                          if (!window.confirm(t('删除订阅「{name}」？', { name: item.name }))) return
                          void removeSubscription(item.id)
                        }}>{t('删除')}</Button>
                    </div>
                  </td>
                </tr>
              )
            }) : (
              <tr>
                <td colSpan={6} className='empty'>
                  {snapshot.status === 'loading' ? t('加载中…') : t('还没有订阅：点右上角「新增订阅」。')}
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>

      {modal ? (
        <SubscriptionModal item={modal.item} disabled={!!snapshot.busy} onClose={() => setModal(null)} />
      ) : null}
      {listenItem ? <ListenDialog item={listenItem} onClose={() => setListenItem(null)} /> : null}
      {kernelOpen ? (
        <KernelDialog kernel={snapshot.kernel} busy={snapshot.busy} onClose={() => setKernelOpen(false)} />
      ) : null}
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
  createRoot(container).render(<SubscriptionPage />)
})