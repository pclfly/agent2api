import * as React from 'react'
import { t } from '../i18n'
import { errorMessage, type PoolItem } from '../islands/accounts-shared'
import { accountRequest } from '../islands/add-account-bridge'
import { proxyPoolOptions } from '../islands/proxy-pool-cache'

export function useProxyPoolSelection(
  pool: PoolItem[] | null,
  setPool: (items: PoolItem[]) => void,
  onSelect: (id: string) => void,
) {
  const [status, setStatus] = React.useState<{ ok?: boolean; text: string } | null>(null)
  const request = React.useRef(0)
  React.useEffect(() => () => { request.current++ }, [])

  async function pickPool(proxyId: string) {
    const current = ++request.current
    onSelect(proxyId)
    const picked = pool?.find(item => item.id === proxyId)
    if (picked?.source !== 'subscription' || picked.port) {
      setStatus(null)
      return
    }
    setStatus({ text: t('正在为「{name}」开启监听…', { name: picked.name || proxyId }) })
    try {
      const data = await accountRequest('POST', '/api/subscriptions/ensure-listen', { proxyId }) as { port?: number } | null
      if (current !== request.current) return
      const items = await proxyPoolOptions({ force: true })
      if (current !== request.current) return
      setPool(items)
      setStatus(data?.port ? { ok: true, text: t('已自动开启监听：127.0.0.1:{port}', { port: data.port }) } : null)
    } catch (error) {
      if (current !== request.current) return
      setStatus({ ok: false, text: t('开启监听失败：{error}', { error: errorMessage(error) }) })
    }
  }

  const tone = status?.ok === false ? 'text-destructive' : status?.ok ? 'text-success' : 'text-muted-foreground'
  const listenStatus = status && <div className={`mt-1.5 text-xs ${tone}`}>{status.text}</div>
  return { pickPool, listenStatus }
}
