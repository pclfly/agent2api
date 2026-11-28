import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs/promises'
import vm from 'node:vm'
import ts from 'typescript'
import * as React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

async function functionsFrom(file, names) {
  const source = await fs.readFile(new URL(file, import.meta.url), 'utf8')
  const ast = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)
  return ast.statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text))
    .map(node => node.getText(ast)).join('\n')
}
const source = await functionsFrom('../src/islands/accounts-shared.ts', ['accountProxyField', 'poolItemAddress', 'poolItemLabel']) + '\n'
  + await functionsFrom('../src/islands/accounts-data.ts', ['applyProxyPick']) + '\n'
  + await functionsFrom('../src/islands/accounts-panels.tsx', ['ProxyCell', 'CurrentRotateNode'])
const compiled = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.React },
}).outputText
const plain = value => JSON.parse(JSON.stringify(value))
function fixture(account, pool = []) {
  const calls = [], errors = []
  let refreshed = 0, opened = 0
  const ctx = { React, exports: {}, t: (value, params = {}) => value.replace(/\{(\w+)\}/g, (match, key) => params[key] ?? match),
    POOL_VALUE_PREFIX: 'pool:', PROXY_CUSTOM_EDIT: '__proxy_custom_edit__', PROXY_CUSTOM_CURRENT: '__proxy_custom__',
    PROXY_ROTATE_ALL: '__proxy_rotate_all__', findAccount: () => account, openSettingsDialog: () => { opened++ },
    toast: (text, kind) => { if (kind === 'err') errors.push(text) }, errorMessage: e => e.message,
    updateAccountWithChanges: async (...args) => { calls.push(args); return { changes: [] } },
    refreshSavedAccounts: async () => { refreshed++ }, refreshProxyPool: async () => {},
    proxyPoolSnapshot: () => pool, poolError: () => '', poolItemLabel: item => item.name || item.id,
    poolItemSelectable: item => item.gone !== true && item.sourceEnabled !== false,
    cn: (...parts) => parts.filter(Boolean).join(' '),
    Select: ({ children }) => React.createElement('div', null, children),
    SelectTrigger: 'button', SelectValue: 'span', SelectContent: 'div', SelectItem: ({ children }) => React.createElement('span', null, children),
  }
  vm.runInNewContext(compiled, ctx)
  return { ...ctx.exports, calls, errors, refreshed: () => refreshed, opened: () => opened }
}
function cell(account, pool = []) {
  const f = fixture(account, pool)
  const tree = f.ProxyCell({ account })
  const [select, currentNode] = React.Children.toArray(tree.props.children)
  const [trigger, content] = React.Children.toArray(select.props.children)
  return { ...f, select, currentNode, trigger, items: React.Children.toArray(content.props.children),
    html: renderToStaticMarkup(React.createElement(f.ProxyCell, { account })) }
}
const chain = { id: 'acct', proxy: { config: { source: 'custom', host: 'second.example', port: 14322 } },
  frontProxy: { config: { source: 'pool', proxyId: 'first' }, label: 'First node' } }

test('quick selection and removal only edit the chain first hop, not its second hop', async () => {
  const f = fixture(chain)
  assert.equal(f.accountProxyField(chain), 'frontProxy')
  assert.equal(f.accountProxyField({ proxy: chain.proxy, frontProxy: { source: 'direct' } }), 'proxy')
  await f.applyProxyPick('acct', 'pool:new-first', 'pool:first')
  await f.applyProxyPick('acct', '', 'pool:first')
  assert.deepEqual(plain(f.calls), [['acct', { frontProxy: { source: 'pool', proxyId: 'new-first' } }], ['acct', { frontProxy: null }]])
  assert.equal(f.refreshed(), 2)
  assert.equal(chain.proxy.config.host, 'second.example')
  const single = fixture({ id: 'single', proxy: chain.proxy })
  await single.applyProxyPick('single', '', '__proxy_custom__')
  assert.deepEqual(plain(single.calls), [['single', { proxy: null }]])
})

test('unchanged/edit options do not write; missing accounts and first-hop rotation fail closed', async () => {
  const f = fixture(chain)
  await f.applyProxyPick('acct', 'pool:first', 'pool:first')
  await f.applyProxyPick('acct', '__proxy_custom__', '')
  await f.applyProxyPick('acct', '__proxy_custom_edit__', '')
  assert.equal(f.opened(), 1)
  assert.equal(f.calls.length, 0)
  await f.applyProxyPick('acct', '__proxy_rotate_all__', 'pool:first')
  assert.equal(f.calls.length, 0)
  assert.match(f.errors[0], /第一跳不支持轮询/)
  const missing = fixture(null)
  await missing.applyProxyPick('missing', 'pool:new', '')
  assert.equal(missing.calls.length, 0)
  assert.match(missing.errors[0], /账号不存在/)
})

test('chain cell presents first-hop errors, omits rotation shortcut and retains second-hop status', () => {
  const account = { ...chain, frontProxy: { ...chain.frontProxy, error: 'missing first' },
    proxy: { config: { source: 'rotate' }, current: { label: 'Second primary', port: null } } }
  const f = cell(account)
  assert.equal(f.select.props.value, 'pool:first')
  assert.equal(f.items.some(item => item.props.value === '__proxy_rotate_all__'), false)
  assert.match(f.trigger.props.title, /不会回退直连/)
  assert.match(f.trigger.props.title, /missing first/)
  assert.equal(f.currentNode.props.proxy, account.proxy)
  assert.equal(f.currentNode.props.chained, true)
  assert.match(f.html, /移除第一跳（仅用第二跳）/)
})

test('single-hop rotation still saves all candidates and does not rewrite selected strategy', async () => {
  const f = cell({ id: 'acct', proxy: { config: { source: 'rotate', all: true, failureMode: 'all_errors' } } })
  assert.equal(f.select.props.value, '__proxy_rotate_all__')
  await f.applyProxyPick('acct', '__proxy_rotate_all__', f.select.props.value)
  assert.equal(f.calls.length, 0)
  const single = fixture({ id: 'acct', provider: 'custom-other' })
  await single.applyProxyPick('acct', '__proxy_rotate_all__', '')
  assert.deepEqual(plain(single.calls), [['acct', { proxy: { source: 'rotate', all: true, failureMode: 'smart' } }]])
})

test('shared pool labels treat on-demand subscription ports as expected, preserving real failures', () => {
  const f = fixture({})
  const node = { id: 'subscription', name: 'On-demand node', source: 'subscription', onDemand: true,
    listenerState: 'on-demand', port: null, resolveError: 'not allocated a listener port yet' }
  assert.match(f.poolItemLabel(node), /按需/)
  assert.doesNotMatch(f.poolItemLabel(node), /解析失败/)
  assert.match(f.poolItemLabel({ ...node, onDemand: false, listenerState: null, source: 'manual' }), /解析失败/)
  assert.match(f.poolItemLabel({ ...node, gone: true, listenerState: 'gone' }), /解析失败/)
})

test('primary/standby distinguishes waiting from prepared temporary listeners', () => {
  const f = fixture({})
  const html = renderToStaticMarkup(React.createElement(f.CurrentRotateNode, { proxy: {
    config: { source: 'rotate' }, current: { label: 'Primary on demand', port: null },
    standby: { label: 'Standby local', protocol: 'http', host: '127.0.0.1', port: 7890 },
  } }))
  assert.match(html, /主用 · Primary on demand · 等待监听/)
  assert.match(html, /备用 · Standby local · http:\/\/127.0.0.1:7890/)
  assert.doesNotMatch(html, /不可用|失败|destructive/)
  const prepared = renderToStaticMarkup(React.createElement(f.CurrentRotateNode, { proxy: {
    config: { source: 'rotate' }, current: { name: 'Prepared temporary', host: '127.0.0.1', port: 19123, onDemand: true },
  } }))
  assert.match(prepared, /主用 · Prepared temporary · 临时监听/)
  assert.match(prepared, /http:\/\/127.0.0.1:19123/)
  assert.doesNotMatch(prepared, /当前无常驻监听端口/)
  assert.match(prepared, /主内核没有给这个节点分配常驻监听端口/)
  assert.match(prepared, /备用 · 等待监听/)
  assert.match(prepared, /不代表上游健康/)
  const legacy = renderToStaticMarkup(React.createElement(f.CurrentRotateNode, { proxy: {
    source: 'rotate', rotate: { currentId: 'old-primary', standby: { name: 'Old standby', onDemand: true } },
  } }))
  assert.match(legacy, /主用 · old-primary · 等待监听/)
  assert.match(legacy, /备用 · Old standby · 等待监听/)
  assert.equal(renderToStaticMarkup(React.createElement(f.CurrentRotateNode, { proxy: null })), '')
})
