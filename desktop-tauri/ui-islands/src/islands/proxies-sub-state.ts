/**
 * 订阅与内核的状态层（「网络代理 → 订阅」区块与内核弹窗共用）。
 *
 * ── 为什么单独一个文件而不是塞进 proxies-state ─────────────────
 * 两块数据的**刷新时机不同**：代理池在页面上任何时候都可能变（测试结果、
 * Clash 同步），而订阅列表只在用户动作后变（增删改 / 刷新 / 内核状态）。
 * 放进同一个快照会让「每次测个代理就把订阅列表整份重拉」—— 订阅刷新是
 * 网络请求（部分订阅要拉几十 KB），不该被无关动作带着跑。
 *
 * ── 状态层只做胶水，判据在 proxies-sub-kernel ──────────────────
 * 回包形状（`{items, kernel}` 与「内核本体」两种）、内核动作的终态谓词
 * 与轮询节奏都集中在 `./proxies-sub-kernel`（无副作用、无 i18n、无 fetch，
 * 可在 Node 单测里直接加载）；这里只做「发请求 + 把判据结果落进快照」。
 * 旧版把「认回包形状」与「看懂内核动作」都摊在状态层里，还只认了
 * `{items, kernel}` 一种形状 —— 内核动作（启停 / 下载 / 删除）的回包是
 * 内核本体、没有 `kernel` 字段，整份被丢弃，页面停在投命令前的旧状态，
 * 用户只能关弹窗重开或点「刷新列表」补上。这正是「启动、停止内核时
 * 页面没及时更新」的根因（另一半是启停为异步投命令，必须短轮询收敛）。
 */

import { t } from '../i18n'
import {
  downloadPercent,
  emptySnapshot,
  isKernelAction,
  kernelPhase,
  kernelWatchTimeout,
  mergePayload,
  normalizeKernel,
  watchDone,
  type KernelStatus,
  type SubscriptionItem,
  type SubscriptionSnapshot,
} from './proxies-sub-kernel'

export {
  downloadPercent,
  kernelPhase,
  watchDone,
  type KernelStatus,
  type SubscriptionItem,
  type SubscriptionSnapshot,
} from './proxies-sub-kernel'

const BASE = '/api/subscriptions'

let snapshot: SubscriptionSnapshot = emptySnapshot
const listeners = new Set<() => void>()

export function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function getSnapshot(): SubscriptionSnapshot {
  return snapshot
}

function patch(next: Partial<SubscriptionSnapshot>): void {
  snapshot = { ...snapshot, ...next }
  listeners.forEach(listener => listener())
}

/** 面板请求（与 proxies-state 同一套 cookie + 401 处理口径）。 */
async function panel(path: string, init?: RequestInit): Promise<Response> {
  const response = await fetch(`${BASE}${path}`, {
    credentials: 'same-origin',
    ...init,
    headers: {
      ...(init?.body ? { 'Content-Type': 'application/json' } : {}),
      ...(init?.headers || {}),
    },
  })
  return response
}

/** 读一次订阅 + 内核状态。 */
export async function loadSubscriptions(): Promise<void> {
  patch({ status: snapshot.status === 'ready' ? 'ready' : 'loading', error: '' })
  try {
    const response = await panel('')
    if (!response.ok) {
      patch({ status: 'error', error: t('读取订阅失败（HTTP {code}）', { code: response.status }) })
      return
    }
    const payload = await response.json()
    applyPayload((payload as { data?: unknown } | null)?.data ?? payload)
  } catch (error) {
    patch({ status: 'error', error: t('读取订阅失败：{error}', { error: String(error) }) })
  }
}

/**
 * 把一次回包并入快照（`{items, kernel}` 与「内核本体」两种形状，
 * 详见 `./proxies-sub-kernel` 的 `mergePayload`）。
 */
export function applyPayload(data: unknown): void {
  snapshot = mergePayload(snapshot, data)
  listeners.forEach(listener => listener())
}

/**
 * 内核动作发出后页面收敛的短轮询。
 *
 * ── 为什么是短轮询而不是等接口回包 ──────────────────────────
 * 启停 / 下载 / 删除在后端只是「往命令队列投一条、立刻回当刻快照」：队列
 * 是串行的，真正执行（重建配置、spawn 内核、轮询拉节点）要几秒到几十秒，
 * 响应返回时 worker 多半还没开始。等不到 worker 落状态就解锁按钮、解除
 * busy，页面就是停在投命令前那份旧状态 —— 用户看到的正是「点了没反应」。
 *
 * 所以内核动作（启动 / 重启 / 停止 / 下载 / 删除）发出后，这里每秒查一次
 * 内核状态，直到落到这次动作的终态（`watchDone`）或超时；`busy` 从请求
 * 发出起一直留到收敛完，弹窗按钮在这段时间里继续禁用 —— worker 还在
 * 执行时用户没法重复点，也就不会往队列里堆几条重复的 Restart。
 *
 * 只在内核动作上挂这个短轮询：订阅增删改也投重启命令，但它们的回包是
 * `{items, kernel}` 整份，列表已经当场刷新；节点数与同步时刻靠下一次
 * `GET`（关弹窗重开 / 点「刷新列表」）补上即可，不值得为每一次改名都
 * 让页面 busy 几十秒。
 */
const KERNEL_WATCH_POLL_MS = 1000

/** 在一次内核动作之后短轮询内核状态，直到收敛或超时。 */
async function watchKernel(action: string, startedAt: number): Promise<void> {
  const timeout = kernelWatchTimeout(action)
  for (;;) {
    await new Promise<void>(resolve => {
      window.setTimeout(resolve, KERNEL_WATCH_POLL_MS)
    })
    if (Date.now() - startedAt > timeout) break
    // 轻量探测：只读内核状态而非整份列表（把订阅 `items` 一起重拉会
    // 让每轮轮询变成一次重复网络请求）。
    let kernel: KernelStatus | null = null
    try {
      const response = await panel('/kernel')
      if (!response.ok) return
      const payload = await response.json().catch(() => null)
      const data = (payload as { data?: unknown } | null)?.data ?? payload
      if (data && typeof data === 'object') {
        kernel = normalizeKernel(data as Record<string, unknown>)
        // 只收敛内核字段，不顺带改订阅列表
        patch({ status: 'ready', kernel })
      }
    } catch {
      // 单次探测失败不终止（worker 还在跑时管理面也可能很忙）；
      // 真连不上时超时兜底走开，页面保持上一轮读数可用按钮重试。
      if (Date.now() - startedAt > timeout) return
      continue
    }
    if (watchDone(action, kernel)) return
  }
}

/** 统一的一次写操作：设 busy → 发请求 → 用回包刷新 → 清 busy。 */
async function mutate(
  action: string,
  path: string,
  body?: unknown,
): Promise<{ ok: boolean; error?: string }> {
  patch({ busy: action })
  const startedAt = Date.now()
  try {
    const response = await panel(path, {
      method: 'POST',
      body: body === undefined ? '{}' : JSON.stringify(body),
    })
    const payload = await response.json().catch(() => null)
    if (!response.ok) {
      const message = (payload as { error?: unknown; data?: { error?: unknown } } | null)?.error
        || (payload as { data?: { error?: unknown } } | null)?.data?.error
        || t('操作失败（HTTP {code}）', { code: response.status })
      return { ok: false, error: String(message) }
    }
    applyPayload((payload as { data?: unknown } | null)?.data ?? payload)
    // 内核动作（启停 / 下载 / 删除 / 取消）是异步投命令：响应返回时
    // worker 还没落状态，必须继续盯着直到收敛 —— 否则停在旧状态上，
    // 就是「启动、停止内核时页面没及时更新」。
    if (isKernelAction(action)) {
      await watchKernel(action, startedAt)
      // 收敛后一次整份刷新补上节点数 / 监听器等随内核走的读数（探测只
      // 收敛了内核字段）；失败不影响本次结果判断。
      await loadSubscriptions()
    }
    return { ok: true }
  } catch (error) {
    return { ok: false, error: String(error) }
  } finally {
    patch({ busy: '' })
  }
}

export function addSubscription(input: { name: string; url: string; exclude: string }): Promise<{ ok: boolean; error?: string }> {
  return mutate('add', '/add', input)
}

/**
 * 新增**本地 YAML 文件**订阅（`kind: local`）。
 *
 * ── 为什么传 base64 而不是文本 ──────────────────────────────────
 * 后端 `attach_local_content` 认的是 `contentBase64`（它自己解 base64 并校验
 * UTF-8），传 `content` 会被 `normalize_item` 当成「没带内容」而报
 * 「请先选择要导入的 YAML 文件」。用 FileReader 的 data URL 直接喂最省事。
 */
export function addLocalSubscription(input: {
  name: string
  contentBase64: string
  fileName: string
  exclude: string
}): Promise<{ ok: boolean; error?: string }> {
  return mutate('add', '/add', input)
}

export function saveSubscription(input: {
  id: string
  name: string
  url: string
  /** 节点名过滤词（空格 / 逗号分隔；空串 = 清除过滤） */
  exclude: string
  /** 本地订阅换了文件时带这两项（后端 `attach_local_content` 认 base64） */
  contentBase64?: string
  fileName?: string
}): Promise<{ ok: boolean; error?: string }> {
  return mutate('save', '/save', input)
}

export function removeSubscription(id: string): Promise<{ ok: boolean; error?: string }> {
  return mutate('remove', '/remove', { id })
}

/** 刷新一条订阅（重新拉取内容并把节点写进代理池）。 */
export function refreshSubscription(id: string): Promise<{ ok: boolean; error?: string }> {
  return mutate('refresh', '/refresh', { id })
}

/**
 * 行内启停。
 *
 * ── 为什么必须回传 name / url / kind ──────────────────────────
 * `/save` 走的是**整条重建**（`normalize_item`），`name` 是必填项 —— 只发
 * `{id, enabled}` 会被 400「请填写订阅名称」。后端注释里写明这类调用
 * （「行内启停 / 老客户端只回传 name/url/enabled」）就是要回传这几项。
 *
 * `kind` 也要带上：本地文件订阅的 `url` 是空串，不带 `kind` 时后端按
 * 「无 kind → 沿用旧条目的 kind」处理，但那样在条目刚被改名后存在竞态；
 * 显式带上最稳。
 */
export function setSubscriptionEnabled(item: SubscriptionItem, enabled: boolean): Promise<{ ok: boolean; error?: string }> {
  return mutate('toggle', '/save', {
    id: item.id,
    name: item.name,
    url: item.url,
    kind: item.kind,
    fileName: item.fileName,
    enabled,
  })
}

/** 从二维码截图里解出订阅链接（body 是 data URL 或 base64）。 */
export async function decodeSubscriptionQr(image: string): Promise<{ ok: boolean; url?: string; error?: string }> {
  patch({ busy: 'decode' })
  try {
    // 后端读的键是 `imageBase64`（可带 data URL 前缀，它自己会剥）
    const response = await panel('/decode-qr', { method: 'POST', body: JSON.stringify({ imageBase64: image }) })
    const payload = await response.json().catch(() => null)
    if (!response.ok) {
      return { ok: false, error: String(payload?.error || t('识别失败')) }
    }
    const url = (payload as { data?: { url?: unknown } } | null)?.data?.url ?? (payload as { url?: unknown } | null)?.url ?? ''
    return url ? { ok: true, url: String(url) } : { ok: false, error: t('二维码里没有订阅链接') }
  } catch (error) {
    return { ok: false, error: String(error) }
  } finally {
    patch({ busy: '' })
  }
}

// ─── 内核动作 ──────────────────────────────────────────────

export function downloadKernel(proxy?: unknown): Promise<{ ok: boolean; error?: string }> {
  return mutate('download', '/kernel/download', proxy === undefined ? {} : { proxy })
}

export function cancelKernelDownload(): Promise<{ ok: boolean; error?: string }> {
  return mutate('cancel', '/kernel/download/cancel')
}

export function restartKernel(): Promise<{ ok: boolean; error?: string }> {
  return mutate('restart', '/kernel/restart')
}

export function stopKernel(): Promise<{ ok: boolean; error?: string }> {
  return mutate('stop', '/kernel/stop')
}

export function removeKernel(): Promise<{ ok: boolean; error?: string }> {
  return mutate('remove', '/kernel/remove')
}
