import { t } from '../i18n'
import { draftOfProxy, readProxyDraft, type ProxyDraft, type ProxyPayload } from '../islands/accounts-proxy-form'
import { accountProxyField, type AccountRecord } from '../islands/accounts-shared'

export type AccountRouteDraft = { first: ProxyDraft; second: ProxyDraft; secondEnabled: boolean }

export function accountRouteDrafts(account: AccountRecord | null | undefined): AccountRouteDraft {
  const field = accountProxyField(account)
  const secondEnabled = field === 'frontProxy'
  return {
    first: draftOfProxy(account?.[field]),
    second: draftOfProxy(secondEnabled ? account?.proxy : null),
    secondEnabled,
  }
}

export function readAccountProxyPatch(
  firstDraft: ProxyDraft,
  secondDraft: ProxyDraft,
  secondEnabled = false,
): { proxy: ProxyPayload; frontProxy: ProxyPayload } {
  const first = readProxyDraft(firstDraft)
  if (!secondEnabled) return { proxy: first, frontProxy: null }
  const second = readProxyDraft(secondDraft)
  if (!first || !second) throw new Error(t('启用第二跳时必须同时配置第一跳和第二跳代理'))
  if (firstDraft.mode === 'rotate') throw new Error(t('链式代理的第一跳不支持轮询，请选择固定代理'))
  return { proxy: second, frontProxy: first }
}
