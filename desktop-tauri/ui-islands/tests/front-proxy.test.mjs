import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs/promises'
import vm from 'node:vm'
import ts from 'typescript'
import { rotateDraftOf, rotatePayloadOf } from '../src/islands/proxy-rotate-config.ts'

async function functionsFrom(file, names) {
  const source = await fs.readFile(new URL(file, import.meta.url), 'utf8')
  const ast = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)
  return ast.statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text))
    .map(node => node.getText(ast)).join('\n')
}
const snippet = await functionsFrom('../src/islands/accounts-shared.ts', ['accountProxyField']) + '\n'
  + await functionsFrom('../src/islands/accounts-proxy-form.tsx', ['draftOfProxy', 'readProxyDraft', 'accountRouteDrafts', 'readAccountProxyPatch', 'accountRouteTestBlocked']) + '\n'
  + await functionsFrom('../src/islands/accounts-update.ts', ['objectOf', 'sameValue', 'accountPatchConfirmed'])
const sandbox = { exports: {}, t: key => key, rotateDraftOf, rotatePayloadOf }
vm.runInNewContext(ts.transpileModule(snippet, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
}).outputText, sandbox)
const { draftOfProxy, accountRouteDrafts, readAccountProxyPatch, accountPatchConfirmed, accountRouteTestBlocked } = sandbox.exports
const plain = value => JSON.parse(JSON.stringify(value))
const second = { config: { source: 'custom', protocol: 'http', host: 'second.example', port: 14322, username: '', password: '' } }
const first = { config: { source: 'pool', proxyId: 'subscription-node-stable-id' } }

test('single hop occupies first slot; disabling second hop preserves first and clears frontProxy', () => {
  const draft = accountRouteDrafts({ proxy: first })
  assert.equal(draft.first.proxyId, first.config.proxyId)
  assert.equal(draft.second.mode, 'none')
  assert.equal(draft.secondEnabled, false)
  assert.deepEqual(plain(readAccountProxyPatch(draft.first, draft.second, true)), { proxy: first.config, frontProxy: null })
  assert.deepEqual(plain(readAccountProxyPatch(draft.first, { ...draftOfProxy(second), port: '' }, true, false)), {
    proxy: first.config, frontProxy: null,
  })
})

test('existing chain preserves frontProxy then proxy; flat and direct public shapes refill safely', () => {
  const draft = accountRouteDrafts({ proxy: second, frontProxy: first })
  assert.equal(draft.first.proxyId, first.config.proxyId)
  assert.equal(draft.second.host, 'second.example')
  assert.equal(draft.secondEnabled, true)
  assert.deepEqual(plain(readAccountProxyPatch(draft.first, draft.second, true, true)), { proxy: second.config, frontProxy: first.config })
  assert.equal(accountRouteDrafts({ proxy: second, frontProxy: { source: 'direct' } }).secondEnabled, false)
  assert.equal(draftOfProxy(first.config).proxyId, first.config.proxyId)
  assert.equal(draftOfProxy(second.config).host, 'second.example')
})

test('direct accounts remain direct; built-ins never submit frontProxy', () => {
  const draft = accountRouteDrafts(undefined)
  assert.deepEqual(plain(readAccountProxyPatch(draft.first, draft.second, true)), { proxy: null, frontProxy: null })
  assert.deepEqual(plain(readAccountProxyPatch(draftOfProxy(first), draftOfProxy(second), false, true)), { proxy: first.config })
})

test('two hops require both HTTP CONNECT proxies, reject first-hop rotation and invalid input', () => {
  assert.throws(() => readAccountProxyPatch(draftOfProxy(first), draftOfProxy(null), true, true), /同时配置/)
  assert.throws(() => readAccountProxyPatch(draftOfProxy(null), draftOfProxy(second), true, true), /同时配置/)
  assert.throws(() => readAccountProxyPatch({ ...draftOfProxy(first), proxyId: '' }, draftOfProxy(second), true, true), /选择/)
  assert.throws(() => readAccountProxyPatch(draftOfProxy(first), { ...draftOfProxy(second), port: '70000' }, true, true), /端口/)
  const socks = { ...draftOfProxy(second), protocol: 'socks5' }
  assert.throws(() => readAccountProxyPatch(socks, draftOfProxy(second), true, true), /HTTP CONNECT/)
  assert.throws(() => readAccountProxyPatch(draftOfProxy(first), socks, true, true), /HTTP CONNECT/)
  assert.throws(() => readAccountProxyPatch({ ...draftOfProxy(first), mode: 'rotate' }, draftOfProxy(second), true, true), /不支持轮询/)
  assert.equal(readAccountProxyPatch(socks, draftOfProxy(null), true).proxy.protocol, 'socks5')
  assert.equal(readAccountProxyPatch(draftOfProxy(first), { ...draftOfProxy(second), mode: 'rotate' }, true, true).proxy.source, 'rotate')
})

test('save readback confirms both wrapped and flat frontProxy, rejects dropped or reordered hops', () => {
  const patch = { proxy: second.config, frontProxy: first.config }
  assert.equal(accountPatchConfirmed({ proxy: second, frontProxy: first }, patch), true)
  assert.equal(accountPatchConfirmed({ proxy: second.config, frontProxy: first.config }, patch), true)
  assert.equal(accountPatchConfirmed({ proxy: second }, patch), false)
  assert.equal(accountPatchConfirmed({ proxy: first, frontProxy: second }, patch), false)
  assert.equal(accountPatchConfirmed({ proxy: first, frontProxy: null }, { proxy: first.config, frontProxy: null }), true)
  assert.equal(accountPatchConfirmed({ proxy: first, frontProxy: { config: { source: 'direct' } } }, { frontProxy: null }), true)
  assert.equal(accountPatchConfirmed({ proxy: first, frontProxy: second }, { frontProxy: null }), false)
})

test('route test refuses unsaved provider protocol/origin/TLS and unloaded providers', () => {
  const provider = { protocol: 'vertex', baseUrl: 'https://upstream.example/v1', insecureTls: false }
  const draft = { ...provider }
  assert.equal(accountRouteTestBlocked(provider, draft), false)
  assert.equal(accountRouteTestBlocked(provider, { ...draft, baseUrl: provider.baseUrl + '/' }), false)
  assert.equal(accountRouteTestBlocked(null, draft), true)
  for (const patch of [{ protocol: 'responses' }, { baseUrl: 'https://other.example/v1' }, { insecureTls: true }]) {
    assert.equal(accountRouteTestBlocked(provider, { ...draft, ...patch }), true)
  }
})

test('dialog wires both drafts into dirty check, confirmed save/refill and a single contextual test', async () => {
  const source = await fs.readFile(new URL('../src/islands/accounts-settings-dialog.tsx', import.meta.url), 'utf8')
  assert.match(source, /network:.*secondEnabled !== before.secondEnabled\s*\|\| !same\(secondProxyDraft, before.secondProxyDraft\)/)
  assert.match(source, /readAccountProxyPatch\(proxyDraft, secondProxyDraft, isCustomAccount, secondEnabled\)/)
  assert.match(source, /const savedRoute = accountRouteDrafts\(saved\)/)
  assert.match(source, /setSecondProxyDraft\(savedRoute.second\)/)
  assert.match(source, /testProxy\?\.\(\{ accountId: id, \.\.\.route \}\)/)
  assert.match(source, /accountRouteTestBlocked\(provider/)
  assert.match(source, /showTest=\{!isCustomAccount\}/)
  assert.match(source, /allowRotate=\{allowRotate && !secondEnabled\}/)
  assert.match(source, /insecureTls: providerInsecureTls/)
})

test('web bridge forwards account context and both draft proxies including explicit null', async () => {
  const code = await fs.readFile(new URL('../../src-tauri/server/src/web_shim.rs', import.meta.url), 'utf8')
  const start = code.indexOf('testProxy:')
  const end = code.indexOf('\n    },', start)
  const method = code.slice(start, end + 7).replace(/,\s*$/, '')
  const calls = []
  const ctx = { call: (...args) => { calls.push(args) } }
  vm.runInNewContext(`this.bridge = ({${method}})`, ctx)
  for (const payload of [{ accountId: 'acct', proxy: second.config, frontProxy: first.config },
    { accountId: 'acct', proxy: null, frontProxy: null }, { proxy: null }, { id: 'saved-item' }]) {
    ctx.bridge.testProxy({ ...payload, insecureTls: true, targetUrl: 'https://untrusted.example' })
    assert.deepEqual(plain(calls.pop()), ['POST', '/api/proxies/test', payload])
  }
})

test('provider update forwards TLS true and false without adding absent TLS fields', async () => {
  const code = await fs.readFile(new URL('../../ui/custom-provider-ui.js', import.meta.url), 'utf8')
  const calls = []
  const ctx = { window: { wbProviders: { customRequest: async (...args) => calls.push(args), refreshCustom: async () => [] } },
    wbApp: { esc: value => value, toast: () => {}, refresh: async () => {} }, wbI18n: { t: value => value } }
  vm.runInNewContext(code, ctx)
  for (const insecureTls of [true, false, undefined]) {
    await ctx.window.wbCustomProvidersUi.update({ id: 'custom-test', name: 'test', protocol: 'vertex', baseUrl: 'https://example.com', insecureTls })
    const body = calls.pop()[2]
    assert.equal(body.insecureTls, insecureTls)
    assert.equal(Object.hasOwn(body, 'insecureTls'), insecureTls !== undefined)
  }
})
