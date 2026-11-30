/** 逐行取回结果：不依赖一个长 HTTP 响应，也不在旧内核上并发切换共享测试口。 */
import { t } from '../i18n'

export type PoolNode = { subId: string; name: string }
export type PoolTest = { ok: boolean; ms: number; at?: number; error?: string }
type Connection = { base: string; token: string }
class RequestTimeout extends Error {}
export const poolKey = ({ subId, name }: PoolNode): string => `${subId}::${name}`

async function jsonAt(url: string, init: RequestInit, parent: AbortSignal, ms: number): Promise<{ status: number; body: any }> {
  parent.throwIfAborted()
  const request = new AbortController()
  const cancel = (): void => request.abort()
  parent.addEventListener('abort', cancel, { once: true })
  const timer = setTimeout(cancel, ms)
  try {
    const response = await fetch(url, { ...init, signal: request.signal, cache: 'no-store', redirect: 'error' })
    const body = await response.json().catch(() => null)
    if (request.signal.aborted) throw new Error()
    if (!body || typeof body !== 'object') throw new Error(t('订阅服务未返回有效数据（HTTP {code}）', { code: response.status }))
    return { status: response.status, body }
  } catch (error) {
    parent.throwIfAborted()
    if (request.signal.aborted) throw new RequestTimeout(t('订阅服务未在 {n} 秒内响应', { n: ms / 1000 }))
    if (error instanceof TypeError) throw new Error(t('无法连接订阅服务，请检查连接后重试'))
    throw error
  } finally {
    clearTimeout(timer)
    parent.removeEventListener('abort', cancel)
  }
}

function checkService(status: number, body: any): void {
  if (status === 401 || status === 403) throw new Error(t('订阅服务授权已失效，请刷新页面后重试'))
  if (status === 404) throw new Error(t('订阅服务没有该接口，请检查 sidecar 版本'))
  if (status !== 200 || body.ok !== true) throw new Error(String(body.error || `HTTP ${status}`))
}

export async function poolConnection(signal: AbortSignal): Promise<Connection> {
  const { status, body } = await jsonAt('/api/subscriptions/manage', { credentials: 'same-origin' }, signal, 5000)
  checkService(status, body)
  if (typeof body.base !== 'string' || !/^http:\/\/127\.0\.0\.1:\d+\/?$/.test(body.base) || typeof body.token !== 'string' || !body.token) {
    throw new Error(t('订阅服务连接信息不完整'))
  }
  return { base: body.base.replace(/\/$/, ''), token: body.token }
}

async function poolRequest(conn: Connection, path: string, data: unknown, signal: AbortSignal, ms: number) {
  return jsonAt(conn.base + path, {
    method: data === undefined ? 'GET' : 'POST', credentials: 'omit',
    headers: { authorization: `Bearer ${conn.token}`, ...(data === undefined ? {} : { 'content-type': 'application/json' }) },
    ...(data === undefined ? {} : { body: JSON.stringify(data) }),
  }, signal, ms)
}

export async function changePool(
  path: '/api/pool/batch' | '/api/pool/toggle' | '/api/pool/enable' | '/api/pool/listen',
  data: unknown,
  signal: AbortSignal,
) {
  const conn = await poolConnection(signal)
  const { status, body } = await poolRequest(conn, path, data, signal, 30_000)
  checkService(status, body)
  return body
}

export async function runPoolTests(items: PoolNode[], run: AbortController, record: (key: string, result: PoolTest) => void, onStart: (key: string) => void): Promise<void> {
  const { signal } = run
  const conn = await poolConnection(signal)
  let workers = 1
  if (items.length > 1) {
    const { status, body } = await poolRequest(conn, '/api/health', undefined, signal, 5000)
    checkService(status, body)
    // 只有明确保证能按节点独立测速时才并行；旧 sidecar 的共享选择器必须串行。
    if (Array.isArray(body.features) && body.features.includes('poolNodeDelay')) workers = 4
  }
  let next = 0
  const worker = async (): Promise<void> => {
    while (next < items.length) {
      signal.throwIfAborted()
      const item = items[next++]
      onStart(poolKey(item))
      let status: number, body: any
      try { ({ status, body } = await poolRequest(conn, '/api/pool/test', { subId: item.subId, name: item.name }, signal, 10_000)) }
      catch (error) {
        signal.throwIfAborted()
        // 单项超时不拖累其他节点；管理服务断连、授权或响应格式异常则明确中断。
        if (error instanceof RequestTimeout) {
          record(poolKey(item), { ok: false, ms: 0, error: error.message })
          continue
        }
        throw error
      }
      if (status === 400 && body.ok === false && typeof body.error === 'string') {
        // 内核不可用/节点不存在等业务失败只影响这一行，不当作传输成功。
        record(poolKey(item), { ok: false, ms: 0, error: body.error })
      } else {
        if (status !== 200 || typeof body.ok !== 'boolean') checkService(status, body)
        if (body.ok && (!Number.isFinite(body.ms) || body.ms < 0)) throw new Error(t('测速接口未返回有效延迟'))
        const error = body.error === 'timeout' ? t('测速超时') : body.error || (body.status ? `HTTP ${body.status}` : t('测速失败'))
        record(poolKey(item), {
          ok: body.ok,
          ms: Number(body.ms) || 0,
          at: typeof body.at === 'number' ? body.at : Date.now(),
          ...(body.ok ? {} : { error: String(error) }),
        })
      }
    }
  }
  try {
    await Promise.all(Array.from({ length: Math.min(workers, items.length) }, worker))
  } catch (error) {
    // 传输错误与节点失败不同；停掉队列及同批在途请求，不虚报未测试的节点。
    run.abort()
    throw error
  }
}
