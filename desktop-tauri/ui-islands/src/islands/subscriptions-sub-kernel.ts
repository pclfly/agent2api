/**
 * 订阅 / 内核的无副作用定义（纯函数 + 类型，不碰 fetch / 快照 / i18n）。
 *
 * ── 为什么从 `proxies-sub-state` 拆出来 ───────────────────────
 * 状态层里真正需要契约测试的是两块判据：
 *   1. 回包形状（`{items, kernel}` 与「内核本体」两种）如何认、如何并入快照；
 *   2. 内核动作的「终态谓词」—— 前端何时停止短轮询（见 `watchDone`）。
 * 状态层本身依赖 `../i18n`（窗口注入的词典垫片）与浏览器 `fetch`，在 Node
 * 单测里加载不起来；把判据放这里之后，`tests/*.test.mjs` 可以直接
 * `import` 本文件用 `--experimental-strip-types` 跑，不必为了测试去构造
 * 浏览器环境。状态层只做「请求 + 用这些定义拼快照」的薄胶水。
 *
 * 词典垫片的后果：这两个判据永不许往这里塞文案（`t`）或网络请求 —— 塞了
 * 就退回「单测加载不起」的形态。需要提示文案的落点仍在状态层与视图层。
 */

/** 一条订阅（形状见 `proxies-sub-state` 模块头）。 */
export type SubscriptionItem = {
  id: string
  name: string
  /** `url` = 链接订阅；`file` = 本地配置文件 */
  kind: string
  url: string
  fileName: string
  /** 节点名过滤词（空格 / 逗号分隔；空串 = 不过滤）。命中的节点不进内核、不进代理池 */
  exclude: string
  enabled: boolean
  /** 本轮内核同步到的节点数（0 = 没拉到 / 还没同步） */
  nodeCount: number
  createdAt: number
  updatedAt: number
}

/** 内核下载进度。 */
export type KernelDownload = {
  /** `idle` / `downloading` / `done` / `failed` */
  state: string
  received: number
  total: number
  error: string | null
}

/** 内核状态（形状见 `proxies-sub-state` 模块头）。 */
export type KernelStatus = {
  installed: boolean
  running: boolean
  /** **内核自己上报的**版本（如 `v1.19.33`）；没探到时后端回落成 pin 值 */
  version: string
  /** 仓库 pin 的版本（下载 / 校验用的那一版）。与 `version` 不同 = 装的是别的版本 */
  pinnedVersion: string
  asset: string
  kernelDir: string
  kernelDirDefault: string
  listenerCount: number
  controllerPort: number | null
  testPort: number | null
  /** 节点测速与监听探测使用的目标地址 / 超时（毫秒） */
  testUrl?: string
  testTimeoutMs?: number
  /** 用户显式停过（`halted` = 不自动拉起） */
  halted: boolean
  lastError: string | null
  download: KernelDownload
  /** 每个订阅最近一次同步的结果 */
  providerSync: Record<string, { at: number; count: number; name: string }>
}

export type SubscriptionSnapshot = {
  status: 'idle' | 'loading' | 'ready' | 'error'
  error: string
  items: SubscriptionItem[]
  kernel: KernelStatus | null
  /** 正在提交的动作（禁用按钮用；空串 = 空闲） */
  busy: string
}

/**
 * 订阅列表的空快照（初始值）。
 *
 * 放在纯定义文件里而不是状态层：状态层拥有它只做「单例当前值」的初值，
 * 而单测（以及将来任何独立于状态层的纯逻辑消费者）只需要一份「空」。
 */
export const emptySnapshot: SubscriptionSnapshot = {
  status: 'idle',
  error: '',
  items: [],
  kernel: null,
  busy: '',
}

/**
 * 内核动作发出后页面收敛的短轮询 —— 全部节奏都在这里定量。
 */
export const KERNEL_WATCH_POLL_MS = 1000

/** 起 / 停内核落到终态的超时：跨境拉取 + 二次重建的最坏情形再留一倍余量。 */
export const KERNEL_WATCH_TIMEOUT_MS = 90_000

/**
 * 下载字节要多久取决于网速，超时兜底比启停宽松得多；下完自动拉起
 *（有启用订阅时）也一并含进去。
 */
export const KERNEL_DOWNLOAD_TIMEOUT_MS = 30 * 60_000

/**
 * 这份回包是不是「内核本体」（`status_json`）而不是 `{items, kernel}`。
 * 用 `download` 的形状判：只有内核状态里才有它，列表回包的顶层没有。
 *
 * 这条区分是本次修复的核心：内核动作（启停 / 下载 / 删除）的回包直接是
 * 内核本体，旧逻辑只认 `object.kernel` 会把它们整体丢弃 —— 页面停在
 * 投命令前的旧状态上。
 * */
export function isKernelBody(object: Record<string, unknown>): boolean {
  return Boolean(
    object.download
    && typeof object.download === 'object'
    && 'state' in (object.download as Record<string, unknown>),
  )
}

/** 把一次后端回包并入快照（纯逻辑；状态层只负责持有结果）。 */
export function mergePayload(
  previous: SubscriptionSnapshot,
  data: unknown,
): SubscriptionSnapshot {
  if (!data || typeof data !== 'object') {
    return { ...previous, status: 'error', error: '订阅响应形状不对' }
  }
  const object = data as Record<string, unknown>
  const items = Array.isArray(object.items)
    ? (object.items as SubscriptionItem[]).map(normalizeItem)
    : previous.items
  const kernel = object.kernel && typeof object.kernel === 'object'
    ? normalizeKernel(object.kernel as Record<string, unknown>)
    : isKernelBody(object)
      ? normalizeKernel(object)
      : previous.kernel
  return { ...previous, status: 'ready', error: '', items, kernel }
}

/** 是否是「后端异步执行、前端要短轮询收敛」的内核动作。 */
export function isKernelAction(action: string): boolean {
  return action === 'restart' || action === 'stop'
    || action === 'download' || action === 'cancel' || action === 'remove'
}

/** 按动作选终态谓词（`done` = 轮询可以停、状态已经收敛）。 */
export function watchDone(action: string, kernel: KernelStatus | null): boolean {
  if (!kernel) return false
  switch (action) {
    // 启动 / 重启：等到「在跑」或失败。失败时快照里有 `lastError` 且不在跑。
    case 'restart':
      return kernel.running || (!!kernel.lastError && !kernel.running)
    // 停止：等到「不在跑」（含探活收敛下来的那一下）。
    case 'stop':
      return !kernel.running
    // 下载：下载状态机落到终态（done / error / canceled）；下完有启用
    // 订阅还会自动拉起，超时在 `kernelWatchTimeout` 里兜底。
    case 'download':
      return kernel.download.state !== 'downloading'
    // 删除：等到二进制真的从磁盘消失（`installed=false`）。
    case 'remove':
      return !kernel.installed
    // 取消下载：等到下载状态离开 `downloading`。
    case 'cancel':
      return kernel.download.state !== 'downloading'
    default:
      return true
  }
}

/** 某个内核动作的轮询超时（下载按网速放宽）。 */
export function kernelWatchTimeout(action: string): number {
  return action === 'download' ? KERNEL_DOWNLOAD_TIMEOUT_MS : KERNEL_WATCH_TIMEOUT_MS
}

/** 内核下载进度百分比（`0` 时调用方显示「准备中」而不是 0%）。 */
export function downloadPercent(kernel: KernelStatus | null): number {
  const total = kernel?.download.total ?? 0
  const received = kernel?.download.received ?? 0
  if (!total) return 0
  return Math.min(100, Math.max(0, Math.round((received / total) * 100)))
}

/** 内核三态：未安装 / 已停止 / 运行中。 */
export function kernelPhase(kernel: KernelStatus | null): 'missing' | 'stopped' | 'running' {
  if (!kernel?.installed) return 'missing'
  return kernel.running ? 'running' : 'stopped'
}

function normalizeItem(raw: SubscriptionItem): SubscriptionItem {
  return {
    id: String(raw?.id ?? ''),
    name: String(raw?.name ?? ''),
    kind: String(raw?.kind ?? 'url'),
    url: String(raw?.url ?? ''),
    fileName: String(raw?.fileName ?? ''),
    exclude: String(raw?.exclude ?? ''),
    enabled: raw?.enabled !== false,
    nodeCount: Number(raw?.nodeCount) || 0,
    createdAt: Number(raw?.createdAt) || 0,
    updatedAt: Number(raw?.updatedAt) || 0,
  }
}

/** 内核本体 → 归一化后的状态（`mergePayload` 与轻量探测共用）。 */
export function normalizeKernel(raw: Record<string, unknown>): KernelStatus {
  const download = (raw.download ?? {}) as Record<string, unknown>
  return {
    installed: raw.installed === true,
    running: raw.running === true,
    version: String(raw.version ?? ''),
    pinnedVersion: String(raw.pinnedVersion ?? ''),
    asset: String(raw.asset ?? ''),
    kernelDir: String(raw.kernelDir ?? ''),
    kernelDirDefault: String(raw.kernelDirDefault ?? ''),
    listenerCount: Number(raw.listenerCount) || 0,
    controllerPort: typeof raw.controllerPort === 'number' ? raw.controllerPort : null,
    testPort: typeof raw.testPort === 'number' ? raw.testPort : null,
    testUrl: typeof raw.testUrl === 'string' ? raw.testUrl : '',
    testTimeoutMs: Number(raw.testTimeoutMs) || 0,
    halted: raw.halted === true,
    lastError: raw.lastError ? String(raw.lastError) : null,
    download: {
      state: String(download.state ?? 'idle'),
      received: Number(download.received) || 0,
      total: Number(download.total) || 0,
      error: download.error ? String(download.error) : null,
    },
    providerSync: (raw.providerSync ?? {}) as KernelStatus['providerSync'],
  }
}
