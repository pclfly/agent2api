/**
 * 请求日志里的「这一轮实际从哪儿出去」读数。
 *
 * ── 为什么不拿节点 id 去代理池里现查 ────────────────────────────
 * 池条目会被删、会被改名、订阅刷新后端口会重建，而请求日志回答的是**当时**
 * 发生了什么。拿今天的池去解释昨天的请求，得到的是「查不到」或者更糟 ——
 * 一个今天同名但根本不是同一条的节点。所以这里**只读后端落库的快照**，
 * 一个字段都不补。
 *
 * ── 空表为什么不能当直连 ───────────────────────────────────────
 * `egressNodes` 缺键 / 空表 = **没记录**：旧行（本字段引入前落盘的）与压根没走到
 * 发送的轮次都是这个形态，而真正直连的一轮会明确留下一条 `kind: 'direct'`。
 * 把两者混起来会让用户以为某次请求裸奔出去了 —— 那是性质完全不同的两件事。
 */

/** 后端 `core::egress::EgressNode` 的前端形态（字段名与落库 JSON 一一对应）。 */
export type EgressNode = {
  /** 池条目 id（轮询 / 池档才有；直连、系统代理与手填 host:port 为空串） */
  id: string
  /** 展示名：池条目的 label（订阅节点即节点名），静态档位是固定文案 */
  name: string
  /** 出口主机（静态档位为空串 —— 那几种档位没有已知端点） */
  host: string
  port: number | null
  /** 按需拉起的临时监听器（订阅节点的临时端点） */
  temporary: boolean
  /**
   * 档位。取值为后端当前认识的五种，但**只做白名单式放行、不认识就整项丢掉
   * kind**：老前端遇到新档位时按「动态名字」渲染（名字与地址照常显示），
   * 而不是把整条记录判成坏数据丢进「未记录」。
   */
  kind?: 'proxy' | 'direct' | 'system' | 'unknown' | 'chain'
}

const KINDS = ['proxy', 'direct', 'system', 'unknown', 'chain'] as const

/** 一条快照；形状不对返回 null（调用方按「未记录」处理，不猜）。 */
export function readEgressNode(value: unknown): EgressNode | null {
  if (!value || typeof value !== 'object') return null
  const node = value as Record<string, unknown>
  // 三个身份字段缺一不可：没有它们这条记录连「哪个出口」都答不上来
  if (typeof node.id !== 'string' || typeof node.name !== 'string' || typeof node.host !== 'string') return null
  const kind = KINDS.includes(node.kind as (typeof KINDS)[number]) ? (node.kind as EgressNode['kind']) : undefined
  return {
    id: node.id,
    name: node.name,
    host: node.host,
    // 端口只认 1-65535 的整数：后端落库是 null 或真实端口，别的值只可能来自手改的库，
    // 而编一个 0 出来会让「没有端口」显示成「连 0 端口」
    port: typeof node.port === 'number' && Number.isInteger(node.port) && node.port > 0 && node.port <= 65535 ? node.port : null,
    temporary: node.temporary === true,
    ...(kind ? { kind } : {}),
  }
}

/** `主机:端口`；没有端口就只给主机（不编一个 0 出来），空主机返回空串。 */
export function nodeAddress(node: EgressNode): string {
  if (!node.host.trim()) return ''
  // IPv6 裸地址必须加方括号，否则 `::1:8080` 读起来像是另一条地址
  const host = node.host.includes(':') && !node.host.startsWith('[') ? `[${node.host}]` : node.host
  return node.port === null ? host : `${host}:${node.port}`
}

/** 展示名；名字为空时退回 id，再退回地址（三者全空返回空串）。 */
export function nodeName(node: EgressNode): string {
  return node.name.trim() || node.id || nodeAddress(node)
}

/** 一条尝试记录的出口序列（按后端给的顺序，**不合并重复**）。 */
export function attemptEgressNodes(attempt: unknown): EgressNode[] {
  const values = attempt && typeof attempt === 'object' ? (attempt as { egressNodes?: unknown }).egressNodes : null
  return Array.isArray(values) ? values.map(readEgressNode).filter((node): node is EgressNode => node !== null) : []
}

/** 这条尝试的出口记录是否被上限截断（保头）。 */
export function egressNodesTruncated(attempt: unknown): boolean {
  return !!attempt && typeof attempt === 'object' && (attempt as { egressNodesTruncated?: unknown }).egressNodesTruncated === true
}

/**
 * 一条请求的出口汇总（列表列用）。
 *
 * `multiple` 的判据是**身份**而不是 id：临时监听器的端口会随租约重建而变、
 * 静态档位根本没有 id，只看 id 会把「换了出口」判成没换。身份 = 档位 + id +
 * 主机 + 端口 + 是否临时 —— 恰好是「这次出去的是不是同一个端点」。
 *
 * `incomplete` 有两种成因，都意味着 `last` 不是「唯一的最终出口」：
 *   · 某条明细没有出口记录（旧行，或那一轮没走到发送）；
 *   · 明细本身被截断了（后端只保留最早的 N 条，见 `attempts` 与明细条数之差）。
 * 有它就得改用「保留记录」的措辞，不能让一个残缺的读数冒充定论。
 */
export function requestEgressSummary(attemptDetails: unknown, attempts?: unknown) {
  const details = Array.isArray(attemptDetails) ? attemptDetails : []
  const sequences = details.map(attemptEgressNodes)
  const nodes = sequences.flat()
  const identities = new Set(nodes.map(node => JSON.stringify([node.kind ?? 'proxy', node.id, node.host, node.port, node.temporary])))
  return {
    last: nodes.at(-1) ?? null,
    multiple: identities.size > 1,
    truncated: details.some(egressNodesTruncated),
    incomplete: sequences.some(sequence => !sequence.length) || (Number(attempts) || 0) > details.length,
    nodes,
  }
}
