import test from 'node:test'
import assert from 'node:assert/strict'
import {
  downloadPercent,
  emptySnapshot,
  isKernelAction,
  isKernelBody,
  kernelPhase,
  kernelWatchTimeout,
  mergePayload,
  watchDone,
} from '../src/islands/proxies-sub-kernel.ts'

const kernelBody = (overrides = {}) => ({
  installed: true,
  running: false,
  version: 'v1.19.32',
  asset: 'mihomo-windows-amd64-v1.19.32.zip',
  kernelDir: 'C:/cfg/proxy-kernel',
  kernelDirDefault: 'C:/cfg/proxy-kernel',
  listenerCount: 0,
  controllerPort: null,
  testPort: null,
  halted: false,
  lastError: null,
  download: { state: 'idle', received: 0, total: 0, error: null },
  providerSync: {},
  ...overrides,
})

const kernel = kernelBody

test('isKernelBody separates kernel-shaped responses from list responses', () => {
  assert.equal(isKernelBody(kernelBody()), true)
  assert.equal(isKernelBody({ items: [], kernel: kernelBody() }), false)
  assert.equal(isKernelBody({}), false)
  assert.equal(isKernelBody({ download: {} }), false)
})

test('kernel-shaped responses update the kernel even without items', () => {
  const merged = mergePayload(emptySnapshot, kernelBody({ running: false }))
  assert.equal(merged.kernel.installed, true)
  assert.equal(merged.kernel.running, false)
  assert.equal(kernelPhase(merged.kernel), 'stopped')

  const running = mergePayload(merged, kernelBody({ running: true, listenerCount: 12 }))
  assert.equal(running.kernel.running, true)
  assert.equal(running.kernel.listenerCount, 12)
  assert.equal(kernelPhase(running.kernel), 'running')
  // 内核本体没有 items，订阅列表原样保留
  assert.deepEqual(running.items, [])
})

test('list responses still update items and preserve kernel on items-only bodies', () => {
  const withList = mergePayload(emptySnapshot, {
    items: [{
      id: 'sub-1',
      name: '机场 A',
      kind: 'url',
      url: 'https://example.com/sub',
      fileName: '',
      exclude: '到期',
      enabled: true,
      nodeCount: 7,
      createdAt: 1,
      updatedAt: 2,
    }],
    kernel: kernelBody({ running: true }),
  })
  assert.equal(withList.items.length, 1)
  assert.equal(withList.items[0].nodeCount, 7)
  assert.equal(withList.kernel.running, true)

  const itemsOnly = mergePayload(withList, { items: [] })
  assert.equal(itemsOnly.items.length, 0)
  assert.equal(itemsOnly.kernel.running, true)
})

test('malformed payloads mark the snapshot as error', () => {
  assert.equal(mergePayload(emptySnapshot, null).status, 'error')
  assert.equal(mergePayload(emptySnapshot, 'nope').status, 'error')
  assert.equal(mergePayload(emptySnapshot, 42).status, 'error')
})

test('isKernelAction covers the async kernel actions', () => {
  for (const action of ['restart', 'stop', 'download', 'cancel', 'remove']) {
    assert.equal(isKernelAction(action), true, action)
  }
  for (const action of ['add', 'save', 'refresh', 'toggle', 'decode']) {
    assert.equal(isKernelAction(action), false, action)
  }
})

test('watchDone follows each kernel action terminal state', () => {
  assert.equal(watchDone('restart', null), false)
  assert.equal(watchDone('restart', kernel({ running: false })), false)
  assert.equal(watchDone('restart', kernel({ running: true })), true)
  assert.equal(watchDone('restart', kernel({ running: false, lastError: '启动失败' })), true)

  assert.equal(watchDone('stop', kernel({ running: true })), false)
  assert.equal(watchDone('stop', kernel({ running: false })), true)

  assert.equal(watchDone('download', kernel({ download: { state: 'downloading', received: 1, total: 2, error: null } })), false)
  assert.equal(watchDone('download', kernel({ download: { state: 'done', received: 2, total: 2, error: null } })), true)
  assert.equal(watchDone('download', kernel({ download: { state: 'error', received: 1, total: 2, error: '失败' } })), true)
  assert.equal(watchDone('cancel', kernel({ download: { state: 'downloading', received: 0, total: 0, error: null } })), false)
  assert.equal(watchDone('cancel', kernel({ download: { state: 'canceled', received: 0, total: 0, error: null } })), true)

  assert.equal(watchDone('remove', kernel({ installed: true })), false)
  assert.equal(watchDone('remove', kernel({ installed: false })), true)
})

test('kernelWatchTimeout gives downloads a wider budget', () => {
  assert.ok(kernelWatchTimeout('download') > kernelWatchTimeout('restart'))
  assert.ok(kernelWatchTimeout('restart') >= 30_000)
})

test('downloadPercent and kernelPhase stay sane', () => {
  assert.equal(downloadPercent(null), 0)
  assert.equal(downloadPercent(kernel({ download: { state: 'downloading', received: 5, total: 10, error: null } })), 50)
  assert.equal(downloadPercent(kernel({ download: { state: 'downloading', received: 0, total: 0, error: null } })), 0)
  assert.equal(kernelPhase(null), 'missing')
  assert.equal(kernelPhase(kernel({ installed: false })), 'missing')
  assert.equal(kernelPhase(kernel({ installed: true, running: false })), 'stopped')
})
