/**
 * 订阅与内核状态层（旧版弹窗的胶水，改用 Agent2API 的 sidecar API）。
 *
 * 旧版直连 `/api/subscriptions`；新版本由 sidecar 管理，地址与令牌来自宿主
 * 的 `/api/subscriptions/manage`。本文件只做请求与形状转换，视图组件保持
 * 旧版不变。
 */
import { t } from '../i18n'
import {
  downloadPercent,
  emptySnapshot,
  kernelWatchTimeout,
  normalizeKernel,
  watchDone,
  type KernelStatus,
  type SubscriptionItem,
  type SubscriptionSnapshot,
} from './subscriptions-sub-kernel'

export {
  downloadPercent,
  kernelPhase,
  type KernelStatus,
  type SubscriptionItem,
  type SubscriptionSnapshot,
} from './subscriptions-sub-kernel'

let snapshot: SubscriptionSnapshot = emptySnapshot
const listeners = new Set<() => void>()

export function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

export function getSnapshot(): SubscriptionSnapshot {
  return snapshot
}

function patch(next: Partial<SubscriptionSnapshot>): void {
  snapshot = { ...snapshot, ...next }
  listeners.forEach((listener) => listener())
}

let connection: { base: string; token: string } | null = null

async function connect(): Promise<{ base: string; token: string }> {
  if (connection) return connection
  const response = await fetch('/api/subscriptions/manage', { credentials: 'same-origin' })
  const body = await response.json().catch(() => null)
  if (!response.ok || !body?.ok) throw new Error(body?.error || `HTTP ${response.status}`)
  connection = { base: String(body.base).replace(/\/$/, ''), token: String(body.token || '') }
  return connection
}

async function api(path: string, init: RequestInit = {}): Promise<{ status: number; body: any }> {
  const conn = await connect()
  const response = await fetch(conn.base + path, {
    ...init,
    headers: {
      authorization: `Bearer ${conn.token}`,
      ...(init.body ? { 'content-type': 'application/json' } : {}),
      ...(init.headers || {}),
    },
  })
  const body = await response.json().catch(() => null)
  return { status: response.status, body }
}

function normalizeItem(raw: any): SubscriptionItem {
  const synced = raw.lastSyncAt ? Date.parse(raw.lastSyncAt) : 0
  return {
    id: String(raw.id),
    name: String(raw.name || raw.id),
    kind: raw.kind === 'file' ? 'file' : 'url',
    url: String(raw.url || ''),
    fileName: String(raw.fileName || ''),
    exclude: (raw.exclude || []).join(' '),
    enabled: raw.enabled !== false,
    nodeCount: Number(raw.kernelAvailable > 0 ? raw.kernelAvailable : (raw.counts?.parsed ?? raw.nodes ?? 0)),
    createdAt: 0,
    updatedAt: Number.isFinite(synced) ? synced : 0,
  }
}

function normalizeKernelStatus(raw: any, items: SubscriptionItem[]): KernelStatus {
  const providerSync: KernelStatus['providerSync'] = {}
  for (const item of items) {
    if (item.updatedAt) providerSync[item.id] = { at: item.updatedAt, count: item.nodeCount, name: item.name }
  }
  return {
    installed: !!raw.installed,
    running: !!raw.running,
    version: String(raw.version || ''),
    pinnedVersion: String(raw.defaultVersion || ''),
    asset: '',
    kernelDir: String(raw.path || ''),
    kernelDirDefault: '',
    listenerCount: Number(raw.listenerCount || 0),
    controllerPort: null,
    testPort: null,
    testUrl: typeof raw.testUrl === 'string' ? raw.testUrl : '',
    testTimeoutMs: Number(raw.testTimeoutMs) || 0,
    halted: false,
    lastError: raw.error || null,
    download: {
      state: raw.downloading ? 'downloading' : 'idle',
      received: Number(raw.progress?.received || 0),
      total: Number(raw.progress?.total || 0),
      error: null,
    },
    providerSync,
  }
}

/** 读一次订阅 + 内核状态。 */
export async function loadSubscriptions(): Promise<void> {
  patch({ status: snapshot.status === 'ready' ? 'ready' : 'loading', error: '' })
  try {
    const [config, kernel] = await Promise.all([api('/api/config'), api('/api/kernel')])
    if (config.status !== 200 || !config.body?.ok) throw new Error(config.body?.error || `HTTP ${config.status}`)
    const items = (config.body.subscriptions || []).map(normalizeItem)
    patch({
      status: 'ready',
      items,
      kernel: kernel.status === 200 && kernel.body?.ok ? normalizeKernelStatus(kernel.body, items) : null,
    })
  } catch (error) {
    connection = null
    patch({ status: 'error', error: t('读取订阅失败：{error}', { error: String(error) }) })
  }
}

async function reload(): Promise<void> {
  connection = null
  await loadSubscriptions()
}

async function mutate(action: string, work: () => Promise<{ status: number; body: any }>, refresh = true): Promise<{ ok: boolean; error?: string }> {
  patch({ busy: action })
  try {
    const result = await work()
    if (result.status >= 400 || result.body?.ok === false) {
      return { ok: false, error: String(result.body?.error || t('操作失败（HTTP {code}）', { code: result.status })) }
    }
    if (refresh) await reload()
    return { ok: true }
  } catch (error) {
    connection = null
    return { ok: false, error: String(error) }
  } finally {
    patch({ busy: '' })
  }
}

function newId(): string {
  return `s${Date.now().toString(36)}`
}

export function addSubscription(input: { name: string; url: string; exclude: string }): Promise<{ ok: boolean; error?: string }> {
  let host = ''
  try { host = new URL(input.url).hostname } catch { /* 后端会报 URL 错误 */ }
  return mutate('add', () => api('/api/subscriptions', {
    method: 'POST',
    body: JSON.stringify({
      id: newId(), name: input.name, url: input.url,
      allowHosts: host ? [host] : [], excludeKeywords: input.exclude,
    }),
  }))
}

export function addLocalSubscription(input: {
  name: string
  contentBase64: string
  fileName: string
  exclude: string
}): Promise<{ ok: boolean; error?: string }> {
  return mutate('add', () => api('/api/subscriptions', {
    method: 'POST',
    body: JSON.stringify({
      id: newId(), name: input.name, contentBase64: input.contentBase64,
      fileName: input.fileName, excludeKeywords: input.exclude,
    }),
  }))
}

export function saveSubscription(input: {
  id: string
  name: string
  url: string
  exclude: string
  contentBase64?: string
  fileName?: string
}): Promise<{ ok: boolean; error?: string }> {
  let host = ''
  try { host = new URL(input.url).hostname } catch { /* local */ }
  return mutate('save', () => api(`/api/subscriptions/${input.id}`, {
    method: 'PATCH',
    body: JSON.stringify({
      name: input.name,
      excludeKeywords: input.exclude,
      ...(input.contentBase64 ? { contentBase64: input.contentBase64, fileName: input.fileName } : {}),
      ...(!input.contentBase64 && input.url ? { url: input.url, allowHosts: [host] } : {}),
    }),
  }))
}

export function removeSubscription(id: string): Promise<{ ok: boolean; error?: string }> {
  return mutate(`remove:${id}`, () => api(`/api/subscriptions/${id}`, { method: 'DELETE' }))
}

export function refreshSubscription(id: string): Promise<{ ok: boolean; error?: string }> {
  return mutate(`refresh:${id}`, () => api(`/api/sync/${id}`, { method: 'POST' }))
}

export function setSubscriptionEnabled(item: SubscriptionItem, enabled: boolean): Promise<{ ok: boolean; error?: string }> {
  return mutate(`toggle:${item.id}`, () => api(`/api/subscriptions/${item.id}`, {
    method: 'PATCH',
    body: JSON.stringify({ enabled }),
  }))
}

/** 从二维码截图里解出订阅链接（浏览器支持 BarcodeDetector 时）。 */
export async function decodeSubscriptionQr(image: string): Promise<{ ok: boolean; url?: string; error?: string }> {
  patch({ busy: 'decode' })
  try {
    const Detector = (window as unknown as { BarcodeDetector?: new (options: { formats: string[] }) => { detect: (image: ImageBitmap) => Promise<Array<{ rawValue: string }>> } }).BarcodeDetector
    if (typeof Detector !== 'function') {
      return { ok: false, error: t('当前浏览器不支持二维码识别') }
    }
    const blob = await (await fetch(image)).blob()
    const bitmap = await createImageBitmap(blob)
    const codes = await new Detector({ formats: ['qr_code'] }).detect(bitmap)
    const url = codes[0]?.rawValue || ''
    return url ? { ok: true, url } : { ok: false, error: t('二维码里没有订阅链接') }
  } catch (error) {
    return { ok: false, error: String(error) }
  } finally {
    patch({ busy: '' })
  }
}

async function kernelAction(action: string, path: string): Promise<{ ok: boolean; error?: string }> {
  return mutate(action, () => api(path, { method: 'POST', body: '{}' }))
}

export function downloadKernel(): Promise<{ ok: boolean; error?: string }> {
  return kernelAction('download', '/api/kernel/download')
}

export function cancelKernelDownload(): Promise<{ ok: boolean; error?: string }> {
  return Promise.resolve({ ok: false, error: t('当前版本不支持取消下载') })
}

export function restartKernel(): Promise<{ ok: boolean; error?: string }> {
  return kernelAction('restart', '/api/kernel/restart')
}

export function stopKernel(): Promise<{ ok: boolean; error?: string }> {
  return kernelAction('stop', '/api/kernel/stop')
}

export function saveKernelSettings(input: { testUrl: string; testTimeoutMs: number }): Promise<{ ok: boolean; error?: string }> {
  return mutate('kernel-settings', () => api('/api/kernel/settings', {
    method: 'POST',
    body: JSON.stringify(input),
  }))
}

export function removeKernel(): Promise<{ ok: boolean; error?: string }> {
  return kernelAction('remove', '/api/kernel/remove')
}
/** 内核原始节点（含 hysteria2 等直连解析不认的类型）。 */
export async function getKernelNodes(id: string): Promise<Array<{ name: string; selected: boolean; port: number | null }>> {
  const result = await api(`/api/subscriptions/${id}/kernel-nodes`)
  if (result.status !== 200 || !result.body?.ok) throw new Error(String(result.body?.error || `HTTP ${result.status}`))
  return (result.body.nodes || []).map((node: any) => ({
    name: String(node.name), selected: !!node.selected, port: node.port ?? null,
  }))
}

/** 保存手动监听节点；内核运行时会自动按选择重启。 */
export function saveKernelListen(id: string, names: string[]): Promise<{ ok: boolean; error?: string }> {
  return mutate(`listen:${id}`, () => api(`/api/subscriptions/${id}/listen`, {
    method: 'POST',
    body: JSON.stringify({ names }),
  }))
}

/** 通过内核已监听端口做一次 HTTP 可达性测试。 */
export async function testSubscription(id: string): Promise<{ ok: boolean; results?: Array<{ name: string; port: number; ok: boolean; ms: number; error?: string }>; error?: string }> {
  const result = await api(`/api/subscriptions/${id}/test`, { method: 'POST', body: '{}' })
  if (result.status >= 400 || result.body?.ok === false) return { ok: false, error: String(result.body?.error || `HTTP ${result.status}`) }
  return { ok: true, results: result.body.results || [] }
}
