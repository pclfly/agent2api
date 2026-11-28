/**
 * 请求日志「发送出口」读数的前端测试。
 *
 * 与 `proxy-column.test.mjs` 同一套做法：纯逻辑（`node-visibility.ts`）直接 import，
 * 组件（`node-visibility-view.tsx`）和真实回放入口用 `typescript.transpileModule`
 * 转成完整 CommonJS 模块，再注入 i18n / UI 原语（保留实际的快照与回放组件链）。
 *
 * 这一组断言的重心**不是**「有没有渲染出字」，而是三条会误导用户的边界：
 *   1. 空 / 缺键 / 畸形 = **未记录**，绝不能显示成「直连」（那是性质完全不同的两件事）；
 *   2. 只保留了一部分历史时，措辞必须从「最后记录」退成「保留记录」，不能冒充定论；
 *   3. 前端**不查代理池** —— 节点名与地址一律取自落库快照。
 */
import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs/promises'
import vm from 'node:vm'
import ts from 'typescript'
import * as React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import * as helpers from '../src/islands/node-visibility.ts'

const { attemptEgressNodes, egressNodesTruncated, nodeAddress, readEgressNode, requestEgressSummary } = helpers

async function compileModule(file) {
  return ts.transpileModule(await fs.readFile(new URL(file, import.meta.url), 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.React },
  }).outputText
}

// 加载完整模块，保留真实 import 与组件调用链；未明确注入的依赖（包括网络／代理池）直接失败。
function moduleExports(compiled, imports) {
  const ctx = { exports: {}, require: name => {
    assert.ok(Object.hasOwn(imports, name), `Unexpected dependency: ${name}`)
    return imports[name]
  } }
  vm.runInNewContext(compiled, ctx)
  return ctx.exports
}

const compiled = await compileModule('../src/islands/node-visibility-view.tsx')

/** 中文即键的 `t()`：把键原样返回并替换 `{param}`，便于逐字断言。 */
const echo = (value, params = {}) => value.replace(/\{(\w+)\}/g, (match, key) => params[key] ?? match)

function fixture(t = echo) {
  return moduleExports(compiled, { react: React, '../i18n': { t }, './node-visibility': helpers })
}

const render = (component, props) => renderToStaticMarkup(React.createElement(component, props))

const proxyA = { id: 'a', name: 'Snapshot A', host: '127.0.0.1', port: 19101, temporary: false, kind: 'proxy' }
const proxyB = { id: 'b', name: 'Snapshot B', host: '::1', port: 19102, temporary: true, kind: 'proxy' }

test('legacy, empty and malformed records mean unrecorded, never a direct connection', () => {
  const { RequestNodeSummary } = fixture()
  for (const value of [undefined, null, {}, [], [null], [{ egressNodes: [] }], [{ egressNodes: ['bad', null, {}] }], 'nonsense']) {
    assert.equal(requestEgressSummary(value).last, null)
    const html = render(RequestNodeSummary, { attemptDetails: value })
    assert.match(html, /本次节点：未记录/)
    assert.doesNotMatch(html, /直连/)
  }
  assert.equal(readEgressNode({}), null, '缺少身份字段的项按坏数据处理')
  assert.equal(requestEgressSummary([{ egressNodes: [proxyA] }], 5).incomplete, true, '明细条数少于尝试次数 = 历史不完整')
})

test('every recorded transition and repeat survives, and switching is judged on the endpoint', () => {
  const { AttemptNodeSequence } = fixture()
  const attempt = { egressNodes: [proxyA, proxyB, proxyA] }
  assert.deepEqual(attemptEgressNodes(attempt), [proxyA, proxyB, proxyA])
  const summary = requestEgressSummary([attempt, { egressNodes: [proxyB] }], 2)
  assert.deepEqual(summary.nodes, [proxyA, proxyB, proxyA, proxyB])
  assert.deepEqual(summary.last, proxyB)
  assert.equal(summary.multiple, true)
  assert.equal(summary.incomplete, false)
  assert.equal(requestEgressSummary([{ egressNodes: [proxyA, proxyA] }]).multiple, false, '同一个出口重复不算切换')
  // 同一条池条目换了监听端口 = 换了端点：只看 id 会漏判，临时监听器重建时正是这个形态
  assert.equal(requestEgressSummary([{ egressNodes: [proxyA, { ...proxyA, port: 19199 }] }]).multiple, true)
  assert.equal(requestEgressSummary([{ egressNodes: [proxyA, { ...proxyA, temporary: true }] }]).multiple, true)
  const html = render(AttemptNodeSequence, { attempt })
  const first = html.indexOf('1. Snapshot A')
  const second = html.indexOf('2. Snapshot B')
  const third = html.indexOf('3. Snapshot A')
  assert.ok(first >= 0 && first < second && second < third, `顺序即发送顺序：${html}`)
})

test('null ports and IPv6 endpoints are formatted without inventing a port', () => {
  assert.equal(nodeAddress(proxyB), '[::1]:19102')
  assert.equal(nodeAddress({ ...proxyB, host: '[::1]' }), '[::1]:19102')
  assert.equal(nodeAddress({ ...proxyA, port: null }), '127.0.0.1')
  assert.equal(nodeAddress({ ...proxyA, host: '' }), '')
  assert.equal(readEgressNode({ ...proxyA, port: 0 }).port, null)
  assert.equal(readEgressNode({ ...proxyA, port: 70000 }).port, null)
})

test('an incomplete or truncated history never claims to be the final sending node', () => {
  const { RequestNodeSummary } = fixture()
  for (const details of [[{ egressNodes: [proxyA] }, {}], [{ egressNodes: [proxyA], egressNodesTruncated: true }]]) {
    const html = render(RequestNodeSummary, { attemptDetails: details, attempts: 2 })
    assert.match(html, /本次节点（保留记录）：/)
    assert.doesNotMatch(html, /本次节点（最后记录）/)
    assert.doesNotMatch(html, /本次节点：未记录/)
  }
  const truncated = { egressNodes: [proxyA, proxyB], egressNodesTruncated: true }
  assert.equal(egressNodesTruncated(truncated), true)
  assert.equal(requestEgressSummary([truncated]).truncated, true)
  const html = render(RequestNodeSummary, { attemptDetails: [truncated] })
  assert.match(html, /节点记录已截断/)
  assert.match(render(fixture().AttemptNodeSequence, { attempt: truncated }), /节点记录已截断/)
  assert.match(render(RequestNodeSummary, { attemptDetails: [{ egressNodes: [proxyA, proxyB] }] }), /曾切换／多个节点/)
  // 完整历史下用「最后记录」，并且不起那些缺数据的提示行
  const complete = render(RequestNodeSummary, { attemptDetails: [{ egressNodes: [proxyA] }], attempts: 1 })
  assert.match(complete, /本次节点（最后记录）：/)
  assert.doesNotMatch(complete, /节点记录已截断|部分尝试未记录节点/)
})

test('static egress kinds render translated labels with no dangling address separator', () => {
  const { RequestNodeSummary, AttemptNodeSequence } = fixture()
  for (const [kind, label] of [['direct', '直连'], ['system', '系统代理自动（端点未知）'], ['unknown', '出口未知']]) {
    const node = { id: '', kind, name: 'backend label', host: '', port: null, temporary: false }
    assert.deepEqual(readEgressNode(node), node)
    const attempt = { egressNodes: [node] }
    const summary = render(RequestNodeSummary, { attemptDetails: [attempt] })
    assert.ok(summary.includes(`节点：${label}`), `静态档位要用固定文案：${summary}`)
    assert.doesNotMatch(summary, /backend label/)
    // 没有端点就不该拼出一个孤零零的 ` · `
    assert.doesNotMatch(summary, / · /)
    const sequence = render(AttemptNodeSequence, { attempt })
    assert.ok(sequence.includes(`title="1. ${label}"`), `悬停提示不该带空地址段：${sequence}`)
    assert.doesNotMatch(sequence, / · /)
  }
  assert.match(render(RequestNodeSummary, { attemptDetails: [{ egressNodes: [{ ...proxyB, name: 'Edge' }] }] }), /节点：Edge（临时）/)
})

test('dynamic names and hosts stay escaped; list summaries truncate but details wrap in full', () => {
  const { RequestNodeSummary, AttemptNodeSequence } = fixture()
  const malicious = { ...proxyB, name: '<img src=x onerror=alert(1)> & '.repeat(20), host: '<script>bad</script>' }
  for (const [component, props] of [[RequestNodeSummary, { attemptDetails: [{ egressNodes: [malicious] }] }], [AttemptNodeSequence, { attempt: { egressNodes: [malicious] } }]]) {
    const html = render(component, props)
    assert.match(html, /&lt;img/)
    assert.doesNotMatch(html, /<img|<script/)
    assert.match(html, /title=/)
    if (component === RequestNodeSummary) assert.match(html, /truncate/)
    else {
      assert.doesNotMatch(html, /truncate|max-w-\[260px\]|whitespace-nowrap/)
      assert.match(html, /whitespace-normal/)
      assert.match(html, /\[overflow-wrap:anywhere\]/)
    }
  }
  const many = { egressNodes: Array.from({ length: 12 }, (unused, index) => ({ ...proxyA, id: `n${index}`, name: `Node ${index}` })) }
  const summary = render(RequestNodeSummary, { attemptDetails: [many] })
  assert.match(summary, /Node 0/, '完整历史从第一条开始列')
  assert.match(summary, /Node 7/)
  assert.doesNotMatch(summary, /Node 8/, '超过 8 条只留省略号，title 太长同样难读')
  assert.match(summary, /…/)
  assert.match(summary, /仅展示已记录的发送节点，不代表唯一最终模型出口/)
})

test('long subscription names keep embedded IP text and never turn a listener address into a public IP', () => {
  const name = `Subscription / ${'very-long-node-name-'.repeat(24)} / 203.0.113.42 / 2001:db8::42`
  const node = { ...proxyB, name }
  assert.equal(helpers.nodeName(node), name)
  const html = render(fixture().AttemptNodeSequence, { attempt: { egressNodes: [node, { ...proxyA, name: 'No public IP recorded' }] } })
  assert.ok(html.includes(`>1. ${name}（临时）</li>`), '完整名称是可见文本，不只是 title')
  assert.ok(html.includes('title="1. ' + name + '（临时） · [::1]:19102"'), '监听地址保留在提示里')
  assert.doesNotMatch(html, /出口 IP|Public IP|fetch|truncate|max-w-\[260px\]/)
})

test('old or malformed attempt sequences remain explicitly unrecorded, even when marked truncated', () => {
  for (const attempt of [undefined, null, {}, { egressNodes: [] }, { egressNodes: 'bad' }, { egressNodes: [null, {}] }]) {
    const html = render(fixture().AttemptNodeSequence, { attempt })
    assert.match(html, /发送节点（记录顺序）/)
    assert.match(html, /<span>未记录<\/span>/)
    assert.doesNotMatch(html, /直连|<li/)
  }
  const html = render(fixture().AttemptNodeSequence, { attempt: { egressNodes: [], egressNodesTruncated: true } })
  assert.match(html, /未记录/)
  assert.match(html, /节点记录已截断/)
  const future = { ...proxyA, kind: 'future-kind' }
  assert.equal(readEgressNode(future).kind, undefined)
  assert.match(render(fixture().AttemptNodeSequence, { attempt: { egressNodes: [future] } }), /1\. Snapshot A/)
})

test('the static kind labels are translated in every target locale and used at runtime', async () => {
  const locales = ['en', 'zh-Hant', 'ja', 'ko', 'pt-BR']
  const keys = [['direct', '直连', 'accounts'], ['system', '系统代理自动（端点未知）', 'requests'], ['unknown', '出口未知', 'requests']]
  for (const locale of locales) {
    const dictionary = { ...JSON.parse(await fs.readFile(new URL(`../../i18n/i18n-src/${locale}/common.json`, import.meta.url), 'utf8')) }
    for (const domain of ['accounts', 'requests']) {
      Object.assign(dictionary, JSON.parse(await fs.readFile(new URL(`../../i18n/i18n-src/${locale}/${domain}.json`, import.meta.url), 'utf8')))
    }
    const translated = (value, params = {}) => (dictionary[value] || value).replace(/\{(\w+)\}/g, (match, key) => params[key] ?? match)
    const { AttemptNodeSequence } = fixture(translated)
    for (const [kind, key] of keys) {
      // zh-Hant 的词典由 build.mjs 用 OpenCC 生成，源文件里允许留空；其余四种必须人工译好
      if (locale !== 'zh-Hant') assert.ok(dictionary[key]?.trim(), `${locale}: ${key} 还没有译文`)
      const node = { ...proxyA, kind, name: 'backend label', host: '', port: null }
      const html = render(AttemptNodeSequence, { attempt: { egressNodes: [node] } })
      const label = dictionary[key]?.trim() || key
      assert.ok(html.includes(label), `${locale}: ${kind} 应该渲染成 ${label}，实际：${html}`)
      assert.doesNotMatch(html, /backend label/)
    }
  }
})

test('the built dictionaries carry the new request-log wording for every locale', async () => {
  // 源 JSON 只是输入，真正进浏览器的是 ui/i18n/<locale>/requests.js（经典脚本，往
  // window.wbI18nDict 上 Object.assign）。**为什么值得单独测一遍**：build.mjs 会跳过值
  // 为空的键，所以「译文忘了填」的表现不是显示中文，而是这个键在产物里**根本不存在** ——
  // 源 JSON 层面看不出来，只有读过产物才发现。
  for (const locale of ['en', 'ja', 'ko', 'pt-BR', 'zh-Hant']) {
    const file = new URL(`../../ui/i18n/${locale}/requests.js`, import.meta.url)
    const script = await fs.readFile(file, 'utf8')
    const window = {}
    vm.runInNewContext(script, { window })
    const dict = window.wbI18nDict
    assert.ok(dict, `${locale}: 产物脚本应把词典挂到 window.wbI18nDict`)
    for (const key of ['节点：{name}', '发送节点（记录顺序）', '节点记录已截断', '（临时）', '出口未知']) {
      assert.ok(dict[key]?.trim(), `${locale}: 「${key}」在产物词典里缺失或为空 —— 检查 i18n-src 的译文`)
    }
    // 静态档位的另外两条分属别的域，跨域查表要成立（运行时是一张扁平表）
    const accounts = {}
    vm.runInNewContext(await fs.readFile(new URL(`../../ui/i18n/${locale}/accounts.js`, import.meta.url), 'utf8'), { window: accounts })
    assert.ok(accounts.wbI18nDict?.['直连']?.trim(), `${locale}: 「直连」该在 accounts 域里有译文`)
  }
})

test('both request-log consumers actually render the snapshot components', async () => {
  const cells = await fs.readFile(new URL('../src/islands/requests/request-cells.tsx', import.meta.url), 'utf8')
  const detail = await fs.readFile(new URL('../src/islands/request-detail.tsx', import.meta.url), 'utf8')
  assert.match(cells, /import \{ RequestNodeSummary \} from '\.\.\/node-visibility-view'/)
  assert.match(cells, /<RequestNodeSummary attemptDetails=\{entry\.attemptDetails\} attempts=\{entry\.attempts\} \/>/)
  assert.match(detail, /import \{ AttemptNodeSequence \} from '\.\/node-visibility-view'/)
  assert.match(detail, /<AttemptNodeSequence attempt=\{item\} \/>/)
  // 出口读数挂在账号格里，表头列数与补齐行的 colSpan 都保持不变
  assert.match(detail, /colSpan=\{7\}/)
})

// UI 原语只保留容器；尝试模型、候选、主时间线、独立回放和节点序列均使用真实模块。
const primitive = tag => function Primitive({ children, className, title }) {
  return React.createElement(tag, { className, title }, children)
}
const ui = {
  cn: (...values) => values.filter(Boolean).join(' '),
  Button: primitive('button'), Badge: primitive('span'), StatusDot: primitive('span'),
  Collapsible: primitive('div'), CollapsibleContent: primitive('div'), CollapsibleTrigger: primitive('button'),
  Dialog: primitive('div'), DialogBody: primitive('div'), DialogContent: primitive('div'), DialogFooter: primitive('div'),
  DialogHeader: primitive('div'), DialogTitle: primitive('h2'), Empty: primitive('div'), SegmentedControl: primitive('div'),
}
const routingUi = {
  RouteIcon: () => null, RouteStateBadge: primitive('span'),
  formatDuration: value => value == null ? '—' : `${value}ms`,
  stickyLabel: value => value || 'off', strategyLabel: value => value || 'priority', timeText: value => String(value),
}
const routingHost = {
  host: () => ({ wbProviders: { labelOf: id => id } }),
  bridge: () => { throw new Error('Replay rendering must not call the backend') },
  errorMessage: error => String(error),
}
const traceModel = moduleExports(await compileModule('../src/islands/routing-trace-model.ts'), {
  '../i18n': { t: echo }, './routing-ui': routingUi, './routing-types': routingHost,
})
const replayImports = {
  react: React, '@ui': ui, '../i18n': { t: echo }, './routing-ui': routingUi,
  './routing-types': routingHost, './routing-trace-model': traceModel, './node-visibility-view': fixture(),
  '../../../ui-shared/model-api-key': { requestClientLabel: () => 'Test client' },
}
const replayAttempt = moduleExports(await compileModule('../src/islands/routing-replay-attempt.tsx'), replayImports)
const replayCandidates = moduleExports(await compileModule('../src/islands/routing-replay-candidates.tsx'), {
  ...replayImports, './routing-state-text': { RoutingStateText: () => null },
})
const { RoutingExecTimeline } = moduleExports(await compileModule('../src/islands/routing-exec-timeline.tsx'), {
  ...replayImports, './routing-replay-attempt': replayAttempt, './routing-replay-candidates': replayCandidates,
})
const { ReplayDetail } = moduleExports((await compileModule('../src/islands/routing-replay.tsx')) + '\nexports.ReplayDetail = ReplayDetail;', {
  ...replayImports, './routing-replay-sticky': { ReplayStickyBinding: () => null },
})
const replayRow = patch => ({ id: 'request-local-fixture', ts: 1000, model: 'test-model', status: 200,
  provider: 'test-provider', accountId: 'account-a', accountName: 'Account A', attempts: 1, ...patch })
const replayViews = row => [
  ['timeline', render(RoutingExecTimeline, { row, now: 2000, onDetail() {}, onConfig() {} })],
  ['dialog', render(ReplayDetail, { row, onDetails() {} })],
]
const visibleNodeLabels = html => [...html.matchAll(/<li[^>]*title="[^"]*">([^<]*)<\/li>/g)].map(match => match[1])

test('both actual replay entry points render A/B/A sending snapshots with numbering, temporary and truncation markers', () => {
  const attempt = { accountId: 'account-a', account: 'Account A', provider: 'test-provider', status: 200,
    egressNodes: [proxyA, proxyB, proxyA], egressNodesTruncated: true }
  const row = replayRow({ attemptDetails: [attempt] })
  const traced = traceModel.traceAttempts(row)[0]
  assert.equal(traced.egressNodes, attempt.egressNodes, 'trace 转换不得重排／丢失快照')
  assert.equal(traced.egressNodesTruncated, true)
  for (const [view, html] of replayViews(row)) {
    assert.match(html, /发送节点（记录顺序）/, view)
    assert.deepEqual(visibleNodeLabels(html), ['1. Snapshot A', '2. Snapshot B（临时）', '3. Snapshot A'], view)
    assert.match(html, /节点记录已截断/, view)
    assert.doesNotMatch(html, /max-w-\[260px\]|无结果记录|上游请求已发出/, view)
  }
})

test('replay candidates never become sending nodes and legacy or pre-send attempts never become direct', () => {
  const candidate = { id: 'candidate-only', name: 'Candidate only', provider: 'test-provider', state: 'ready', reason: '',
    egressNodes: [{ ...proxyA, name: 'UNSENT CANDIDATE NODE' }], egressNodesTruncated: true }
  for (const attempt of [{}, { egressNodes: [] }, { egressNodes: [null, {}] }, { error: 'failed before send' }]) {
    const row = replayRow({ attemptDetails: [{ account: 'Account A', ...attempt }], route: { ordered: [candidate], blocked: [] } })
    for (const [view, html] of replayViews(row)) {
      assert.match(html, /Candidate only/, view)
      assert.match(html, /发送节点（记录顺序）/, view)
      assert.match(html, /<span>未记录<\/span>/, view)
      assert.doesNotMatch(html, /UNSENT CANDIDATE NODE|节点记录已截断|直连|上游请求已发出/, view)
      assert.deepEqual(visibleNodeLabels(html), [], view)
    }
  }
  const inferred = render(RoutingExecTimeline, { row: replayRow({ route: { ordered: [candidate] } }), now: 2000, onDetail() {}, onConfig() {} })
  assert.match(inferred, /未保存完整尝试明细/)
  assert.match(inferred, /<span>未记录<\/span>/)
  assert.doesNotMatch(inferred, /UNSENT CANDIDATE NODE|直连/)
  assert.equal(traceModel.traceAttempts(replayRow({ provider: undefined, accountId: undefined, upstreamModel: undefined,
    route: { ordered: [candidate] } })).length, 0, '候选不能推导成尝试')
})

test('replay keeps attempt boundaries and snapshot names instead of consulting current node state', () => {
  const name = `Snapshot 203.0.113.72 / ${'long-node-'.repeat(48)}`
  const row = replayRow({ attempts: 2, attemptDetails: [
    { account: 'Account A', status: 429, error: 'limited', egressNodes: [{ ...proxyB, name }], egressNodesTruncated: true },
    { account: 'Account B', status: 200, egressNodes: [proxyA] },
  ] })
  for (const [view, html] of replayViews(row)) {
    assert.equal((html.match(/发送节点（记录顺序）/g) || []).length, 2, view)
    assert.deepEqual(visibleNodeLabels(html), [`1. ${name}（临时）`, '1. Snapshot A'], view)
    assert.equal((html.match(/节点记录已截断/g) || []).length, 1, view)
    assert.match(html, /\[overflow-wrap:anywhere\]/, view)
    assert.doesNotMatch(html, /出口 IP|上游请求已发出/, view)
  }
})

test('smart help scopes the anonymous OpenCode exception and ships full translations without deleting old wording', async () => {
  const form = await fs.readFile(new URL('../src/islands/accounts-proxy-form.tsx', import.meta.url), 'utf8')
  const key = form.match(/t\('(智能模式：通用规则[^']+)'\)/)?.[1]
  assert.ok(key)
  assert.match(key, /仅在传输故障或明确的 IP／地区限制/)
  assert.match(key, /不因普通 HTTP 403／429、参数或鉴权错误遍历节点/)
  assert.match(key, /OpenCode 官方匿名免费入口的 429/)
  assert.match(key, /私人 Key／Go 的限流、余额与配额仍按账号处理/)
  for (const locale of ['en', 'zh-Hant', 'ja', 'ko', 'pt-BR']) {
    const dictionary = JSON.parse(await fs.readFile(new URL(`../../i18n/i18n-src/${locale}/accounts.json`, import.meta.url), 'utf8'))
    assert.ok(dictionary[key]?.trim(), `${locale}: smart 帮助缺译文`)
    assert.match(dictionary[key], /OpenCode/)
    assert.match(dictionary[key], /Go/)
    assert.ok(Object.keys(dictionary).some(old => old.startsWith('智能模式：确定性的参数或鉴权错误')), `${locale}: 不应删除既有翻译`)
    const window = {}
    vm.runInNewContext(await fs.readFile(new URL(`../../ui/i18n/${locale}/accounts.js`, import.meta.url), 'utf8'), { window })
    assert.equal(window.wbI18nDict[key], dictionary[key], `${locale}: 运行时帮助应是完整译文`)
  }
})
