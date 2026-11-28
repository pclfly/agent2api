/**
 * 请求日志与路由回放里「这一轮实际从哪儿出去」的共享渲染。
 *
 * 共用一份读数（`node-visibility.ts`），差别只在版面：
 *   · 列表：账号格下面挤一行小字，只够放**最后一次**出口；完整历史（换过哪些
 *     节点、是否截断）全部放 `title` —— 与账号页的轮询状态同一套取舍（见
 *     `accounts-panels.tsx` 的 `CurrentRotateNode`：长节点名在窄列里必然折行）；
 *   · 详情：那一栏有整行宽度，于是把序列铺开成有序列表，顺序即发送顺序。
 */
import * as React from 'react'
import { t } from '../i18n'
import {
  attemptEgressNodes, egressNodesTruncated, nodeAddress, nodeName, requestEgressSummary,
  type EgressNode,
} from './node-visibility'

/**
 * 一个出口的短标签。
 *
 * 静态档位（直连 / 系统代理 / 出口未知）用**固定文案**而不是后端给的 `name`：
 * 后者是落库时的快照，翻译不可能跟着走（用户切语言时它还是老语言的原文）。
 * 动态名字（池条目 label）才用快照 —— 那是订阅里的原文，本来就该照搬。
 */
function nodeLabel(node: EgressNode): string {
  const name = node.kind === 'direct' ? t('直连')
    : node.kind === 'system' ? t('系统代理自动（端点未知）')
      : node.kind === 'unknown' ? t('出口未知') : nodeName(node)
  return `${name}${node.temporary ? t('（临时）') : ''}`
}

function nodeTitle(node: EgressNode): string {
  // 静态档位没有端点，`nodeAddress` 返回空串 —— 不拼出一个孤零零的 ` · `
  return [nodeLabel(node), nodeAddress(node)].filter(Boolean).join(' · ')
}

/**
 * 列表账号格下的出口汇总。
 *
 * ── 为什么只有一行主文案 ────────────────────────────────────
 * 请求日志的账号列本来就窄，而这一格已经有账号名了。三行小字会把行高撑成
 * 参差不齐的一片，反而更难扫；所以只有「需要提醒用户这份读数不完整」时才多出
 * 第二/第三行 —— 那两个状态是真的会误导人，不能埋进 title 里。
 */
export function RequestNodeSummary({ attemptDetails, attempts }: { attemptDetails: unknown; attempts?: unknown }) {
  const summary = requestEgressSummary(attemptDetails, attempts)
  const name = summary.last ? nodeLabel(summary.last) : ''
  // 残缺（有尝试没记出口 / 明细被截断）时改口径：不能说「最后记录」——
  // 那听起来像是完整序列的末尾，而它其实只是一段保留记录
  const partial = summary.truncated || summary.incomplete
  const detail = summary.last
    ? partial ? t('本次节点（保留记录）：{name}', { name }) : t('本次节点（最后记录）：{name}', { name })
    : t('本次节点：未记录')
  const label = t('节点：{name}', { name: summary.last ? name : t('未记录') })
  const switched = summary.multiple ? t('曾切换／多个节点') : ''
  const missing = summary.last && summary.incomplete ? t('部分尝试未记录节点') : ''
  const truncated = summary.truncated ? t('节点记录已截断') : ''
  const title = [
    detail, switched, missing, truncated,
    // 悬停面板里的完整历史：最多列 8 条，再多就只剩省略号 —— title 太长同样难读
    ...summary.nodes.slice(0, 8).map(nodeTitle),
    summary.nodes.length > 8 ? '…' : '',
    t('仅展示已记录的发送节点，不代表唯一最终模型出口'),
  ].filter(Boolean).join('\n')
  return <span className='block min-w-0 max-w-full text-xs text-muted-foreground' title={title}>
    <span className='block truncate'>{label}</span>
    {switched ? <span className='block truncate'>{switched}</span> : null}
    {missing ? <span className='block truncate'>{missing}</span> : null}
    {truncated ? <span className='block truncate'>{truncated}</span> : null}
  </span>
}

/**
 * 详情「尝试明细」与回放时间线里那一轮的发送节点序列。
 *
 * 顺序有意义（先 A 后 B = 先试 A 不行才换 B），所以是有序列表而不是一堆徽章。
 * 空表如实写「未记录」：旧行读出来就是这样，说成「直连」是在编。
 */
export function AttemptNodeSequence({ attempt }: { attempt: unknown }) {
  const nodes = attemptEgressNodes(attempt)
  return <div className='mt-1 min-w-0 max-w-full whitespace-normal text-xs text-muted-foreground [overflow-wrap:anywhere]'>
    <div title={t('仅展示已记录的发送节点，不代表唯一最终模型出口')}>{t('发送节点（记录顺序）')}</div>
    {nodes.length ? <ol className='m-0 list-none p-0'>
      {nodes.map((node, index) => <li key={index} className='min-w-0 whitespace-normal [overflow-wrap:anywhere]' title={`${index + 1}. ${nodeTitle(node)}`}>
        {index + 1}. {nodeLabel(node)}
      </li>)}
    </ol> : <span>{t('未记录')}</span>}
    {egressNodesTruncated(attempt) ? <div>{t('节点记录已截断')}</div> : null}
  </div>
}
