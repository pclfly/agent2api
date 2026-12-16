import { act, useState } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { BatchOperationsPanel } from '../islands/accounts-batch-dialog'
import { applyProxyPick, PROXY_ROTATE_ALL } from '../islands/accounts-data'
import { ProxyCell } from '../islands/accounts-panels'
import { draftOfProxy, ProxyForm } from '../islands/accounts-proxy-form'
import { accountRouteDrafts, readAccountProxyPatch } from './account-proxy-route'
import { AccountSettingsDialog } from '../islands/accounts-settings-dialog'
import { accountPatchConfirmed } from '../islands/accounts-update'
import { acceptProxyPool, invalidateProxyPoolCache } from '../islands/proxy-pool-cache'

const front = { source: 'pool', proxyId: 'first' }
const exit = { source: 'rotate', all: false, proxyIds: ['second'] }
const account = { id: 'chain', frontProxy: { config: front, label: 'First' }, proxy: { config: exit, label: 'Exit' } }

describe('账号代理：草稿与提交', () => {
  it('双跳按 frontProxy → proxy 回填，关闭第二跳只保留第一跳并清除 frontProxy', () => {
    const { first, second, secondEnabled } = accountRouteDrafts(account)
    expect(secondEnabled).toBe(true)
    expect(first).toMatchObject({ mode: 'pool', proxyId: 'first' })
    expect(second).toMatchObject({ mode: 'rotate', rotateAll: false, rotateIds: ['second'] })
    expect(readAccountProxyPatch(first, second, true)).toEqual({ frontProxy: front, proxy: exit })
    expect(readAccountProxyPatch(first, second, false)).toEqual({ frontProxy: null, proxy: front })
  })

  it('旧版平铺代理和直连前置按单跳回填，关闭的第二跳不参与校验', () => {
    const { first, secondEnabled } = accountRouteDrafts({ id: 'single', proxy: front, frontProxy: { source: 'direct' } })
    expect(secondEnabled).toBe(false)
    expect(readAccountProxyPatch(first, draftOfProxy({ source: 'subscription' }))).toEqual({ frontProxy: null, proxy: front })
    expect(accountRouteDrafts(null).first.mode).toBe('system')
  })

  it('保存确认兼容两种第一跳形态，拒绝错误节点，直连按清除第一跳处理', () => {
    expect(accountPatchConfirmed(account, { frontProxy: front, proxy: exit })).toBe(true)
    expect(accountPatchConfirmed({ ...account, frontProxy: front }, { frontProxy: front })).toBe(true)
    expect(accountPatchConfirmed(account, { frontProxy: { ...front, proxyId: 'other' } })).toBe(false)
    expect(accountPatchConfirmed({ ...account, frontProxy: null }, { frontProxy: { source: 'direct' } })).toBe(true)
  })

  it('启用双跳时要求两段完整、第一跳固定，逐跳沿用原表单的校验', () => {
    const { first, second } = accountRouteDrafts(account)
    const empty = draftOfProxy(null)
    expect(() => readAccountProxyPatch(empty, second, true)).toThrow('必须同时配置')
    expect(() => readAccountProxyPatch(first, empty, true)).toThrow('必须同时配置')
    expect(() => readAccountProxyPatch(second, first, true)).toThrow('第一跳不支持轮询')
    expect(() => readAccountProxyPatch({ ...first, proxyId: '' }, second, true)).toThrow('请先选择已保存的代理')
    expect(() => readAccountProxyPatch(first, { ...second, rotateIds: [] }, true)).toThrow('轮询至少要选择一条代理')
    expect(() => readAccountProxyPatch(first, { ...empty, mode: 'custom', host: 'example.test', port: '65536' }, true)).toThrow('代理端口')
  })
})

describe('账号代理：编辑与测试', () => {
  let root: Root
  let container: HTMLDivElement
  const button = (text: string) => Array.from(document.querySelectorAll('button')).find(item => item.textContent === text)!

  beforeEach(() => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true)
    vi.stubGlobal('wbApp', { getState: () => ({ accounts: { accounts: [account] } }), refresh: async () => true })
    container = document.createElement('div')
    document.body.appendChild(container)
    root = createRoot(container)
    acceptProxyPool([{ id: 'first', name: 'First' }, { id: 'second', name: 'Second' }])
  })

  afterEach(async () => {
    await act(async () => root.unmount())
    container.remove()
    invalidateProxyPoolCache()
    vi.unstubAllGlobals()
  })

  it('快捷列只改第一跳，允许移除第一跳，拒绝把第一跳切到轮询', async () => {
    const updateAccount = vi.fn(async () => ({ account: { ...account, frontProxy: null } }))
    vi.stubGlobal('workbuddyDesktop', { updateAccount })
    await act(async () => root.render(<ProxyCell account={account} />))
    expect(container.querySelector('[aria-label="第一跳代理"]')?.textContent).toContain('First')
    expect(container.textContent).toContain('→ Exit')
    await applyProxyPick(account.id, PROXY_ROTATE_ALL, 'pool:first')
    expect(updateAccount).not.toHaveBeenCalled()
    await applyProxyPick(account.id, '', 'pool:first')
    expect(updateAccount).toHaveBeenCalledWith(account.id, { frontProxy: null })
  })

  it('单跳快捷列可显示轮询主备、冷却和已移除的池引用', async () => {
    const proxy = { config: { source: 'rotate' }, rotate: { current: { name: 'A' }, standby: { id: 'B' }, cooled: 1 } }
    await act(async () => root.render(<ProxyCell account={{ id: 'single', proxy }} />))
    expect(container.querySelector('[aria-label="出网代理"]')?.textContent).toContain('轮询（故障切换）')
    expect(container.textContent).toContain('主用 A / 备用 B · 冷却')
    const missing = { config: { source: 'pool', proxyId: 'removed' }, label: 'Removed', error: 'missing' }
    await act(async () => root.render(<ProxyCell account={{ id: 'single', proxy: missing }} />))
    expect(container.textContent).toContain('Removed（不可用）')
  })

  it('双跳只测当前链路，测试中锁定操作，关闭第二跳后恢复单跳测试', async () => {
    let resolve!: (value: unknown) => void
    const testProxy = vi.fn(() => new Promise(done => { resolve = done }))
    const testProxyPoolItem = vi.fn(async () => ({ success: true }))
    vi.stubGlobal('workbuddyDesktop', { testProxy, testProxyPoolItem })
    await act(async () => root.render(<AccountSettingsDialog initialAccount={account} id={account.id} onClose={vi.fn()} />))
    await act(async () => button('网络').click())
    expect(document.querySelector('[aria-label="第一跳代理方式"]')?.textContent).not.toContain('轮询')
    expect(document.querySelector('[aria-label="第二跳代理方式"]')?.textContent).toContain('轮询')
    expect(button('测试出口')).toBeUndefined()
    await act(async () => button('测试当前链路').click())
    expect(testProxy).toHaveBeenCalledWith({ proxy: exit, frontProxy: front })
    expect(button('取消').disabled).toBe(true)
    await act(async () => resolve({ success: true, status: 204, durationMs: 23 }))
    expect(document.body.textContent).toContain('链路可达 · 23ms')
    expect(button('保存更改').disabled).toBe(true)
    await act(async () => document.getElementById('account-second-enabled')!.click())
    expect(button('保存更改').disabled).toBe(false)
    await act(async () => button('测试出口').click())
    expect(testProxyPoolItem).toHaveBeenCalledWith(front.proxyId)
  })

  it('单条保存核对两跳回包，确认后用保存的配置重置草稿', async () => {
    const proxy = { source: 'rotate', all: true }
    const saved = { id: account.id, enabled: true, allowRouteSkip: true, frontProxy: { config: front, label: 'First' }, proxy: { config: proxy } }
    const updateAccount = vi.fn().mockResolvedValueOnce({ account: { ...saved, frontProxy: null } })
      .mockResolvedValue({ account: saved })
    const close = vi.fn()
    vi.stubGlobal('workbuddyDesktop', { updateAccount })
    await act(async () => root.render(<AccountSettingsDialog initialAccount={account} id={account.id} onClose={close} />))
    await act(async () => button('网络').click())
    await act(async () => document.getElementById('account-second-proxy-rotate-all')!.click())
    await act(async () => button('保存更改').click())
    expect(updateAccount).toHaveBeenCalledWith(account.id, expect.objectContaining({ proxy, frontProxy: front }))
    expect(close).not.toHaveBeenCalled()
    expect(document.body.textContent).toContain('账号更新结果未确认')
    await act(async () => button('保存更改').click())
    expect(close).toHaveBeenCalledOnce()
    expect(document.querySelector('.acct-dlg-dirty-dot')).toBeNull()
  })

  it('修改第二跳后不把在途测试结果标到新链路上', async () => {
    let resolve!: (value: unknown) => void
    vi.stubGlobal('workbuddyDesktop', { testProxy: () => new Promise(done => { resolve = done }) })
    await act(async () => root.render(<AccountSettingsDialog initialAccount={account} id={account.id} onClose={vi.fn()} />))
    await act(async () => button('网络').click())
    await act(async () => button('测试当前链路').click())
    await act(async () => document.getElementById('account-second-proxy-rotate-all')!.click())
    await act(async () => resolve({ success: true }))
    expect(document.body.textContent).not.toContain('链路可达')
    expect(button('保存更改').disabled).toBe(false)
  })

  it('仅为选中的未监听订阅开启监听，改选普通代理后忽略迟到的监听状态', async () => {
    const items = [{ id: 'first' }, { id: 'sub', source: 'subscription' }]
    acceptProxyPool(items)
    let resolve!: (value: unknown) => void
    const invoke = vi.fn(() => new Promise(done => { resolve = done }))
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke })
    const getProxyPool = vi.fn(async () => ({ items: [items[0], { ...items[1], port: 8080 }] }))
    vi.stubGlobal('workbuddyDesktop', { getProxyPool })
    function Form() {
      const [draft, setDraft] = useState(() => draftOfProxy({ config: front }))
      return <ProxyForm draft={draft} onChange={setDraft} idPrefix='pick' />
    }
    await act(async () => root.render(<Form />))
    const trigger = document.getElementById('pick-pool-exit')!
    vi.spyOn(trigger, 'getBoundingClientRect').mockReturnValue(new DOMRect(10, 10, 220, 30))
    vi.spyOn(document.documentElement, 'clientWidth', 'get').mockReturnValue(1024)
    vi.spyOn(document.documentElement, 'clientHeight', 'get').mockReturnValue(768)
    async function pick(index: number) {
      await act(async () => trigger.click())
      const option = document.querySelectorAll<HTMLElement>('[role="option"]')[index]
      await act(async () => {
        option.dispatchEvent(new PointerEvent('pointerdown', { pointerType: 'mouse', bubbles: true }))
        option.click()
      })
    }
    await pick(1)
    expect(invoke).toHaveBeenCalledWith('api_request', expect.objectContaining({
      request: { method: 'POST', path: '/api/subscriptions/ensure-listen', body: { proxyId: 'sub' } },
    }))
    expect(container.textContent).toContain('开启监听')
    await pick(0)
    await act(async () => resolve({ port: 8080 }))
    expect(invoke).toHaveBeenCalledTimes(1)
    expect(container.textContent).not.toContain('已自动开启监听')
    await pick(1)
    await act(async () => resolve({ port: 8080 }))
    expect(getProxyPool).toHaveBeenCalledOnce()
    expect(container.textContent).toContain('已自动开启监听')
    expect(trigger.textContent).toBe('sub')
  })

  it('批量修改继续提交单个 proxy 字段', async () => {
    const batchAccounts = vi.fn(async () => ({ ok: [{ id: account.id }], list: { accounts: [{ ...account, proxy: null }] } }))
    vi.stubGlobal('workbuddyDesktop', { batchAccounts })
    const runRef = { current: null as (() => void) | null }
    await act(async () => root.render(<BatchOperationsPanel action='proxy' ids={[account.id]} runRef={runRef} />))
    expect(button('测试出口')).toBeDefined()
    await act(async () => runRef.current!())
    expect(batchAccounts).toHaveBeenCalledWith({ action: 'proxy', ids: [account.id], proxy: null })
  })

  it('导入系统代理期间通知外层忙状态，卸载释放并忽略迟到结果', async () => {
    let resolve!: (value: unknown) => void
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke: () => new Promise(done => { resolve = done }) })
    const onBusy = vi.fn()
    const change = vi.fn()
    await act(async () => root.render(<ProxyForm draft={draftOfProxy({ source: 'custom' })} onChange={change}
      idPrefix='add' allowSystemImport onSystemImportBusy={onBusy} />))
    await act(async () => button('填入系统代理').click())
    expect(onBusy).toHaveBeenLastCalledWith(true)
    await act(async () => root.render(null))
    expect(onBusy).toHaveBeenLastCalledWith(false)
    await act(async () => resolve({ proxy: { ...draftOfProxy(null), source: 'custom', host: 'example.test', port: 8080 } }))
    expect(change).not.toHaveBeenCalled()
  })
})
