import * as React from 'react'
import { Button, Field, FieldDescription, FieldLabel, Switch } from '@ui'
import { t } from '../i18n'
import { supportsProxyRotate } from '../islands/accounts-domain'
import { ProxyForm, testFailure, testSucceeded } from '../islands/accounts-proxy-form'
import { SettingGroup } from '../islands/accounts-settings-fields'
import { accountProxyField, errorMessage, shared, type AccountRecord } from '../islands/accounts-shared'
import { accountRouteDrafts, readAccountProxyPatch, type AccountRouteDraft } from './account-proxy-route'

export function useAccountProxyRoute(account: AccountRecord | null, actionLock: React.RefObject<boolean>) {
  const [draft, setDraft] = React.useState(() => accountRouteDrafts(account))
  const [baseline, setBaseline] = React.useState(draft)
  const [testing, setTesting] = React.useState(false)
  const [tested, setTested] = React.useState<{ draft: AccountRouteDraft; result: React.ReactNode } | null>(null)

  function reset(saved: AccountRecord) {
    const next = accountRouteDrafts(saved)
    setDraft(next)
    setBaseline(next)
    setTested(null)
  }

  function change(patch: Partial<AccountRouteDraft>) {
    setDraft(previous => ({ ...previous, ...patch }))
    setTested(null)
  }

  const read = () => readAccountProxyPatch(draft.first, draft.second, draft.secondEnabled)
  async function test() {
    if (actionLock.current) return
    actionLock.current = true
    setTesting(true)
    setTested(null)
    try {
      const patch = read()
      const data = await shared().workbuddyDesktop?.testProxy?.(patch)
      const result = testSucceeded(data)
        ? <span className='text-success'>
          {data.ip ? t('出口 IP：{ip}', { ip: data.ip }) : t('链路可达')}
          {data.durationMs == null ? '' : ` · ${String(data.durationMs)}ms`}
        </span>
        : <span className='text-destructive'>{testFailure(data)}</span>
      setTested({ draft, result })
    } catch (error) {
      setTested({ draft, result: <span className='text-destructive'>{errorMessage(error)}</span> })
    } finally {
      actionLock.current = false
      setTesting(false)
    }
  }

  const field = accountProxyField(account)
  return {
    draft, reset, change, read, test, testing,
    dirty: JSON.stringify(draft) !== JSON.stringify(baseline),
    result: tested?.draft === draft ? tested.result : null,
    allowRotate: supportsProxyRotate(account) || draft.first.mode === 'rotate',
    firstError: account?.[field]?.error,
    secondError: field === 'frontProxy' ? account?.proxy?.error : undefined,
  }
}

export function AccountProxyRouteForm({ route, disabled }: {
  route: ReturnType<typeof useAccountProxyRoute>
  disabled: boolean
}) {
  const { draft: { first, second, secondEnabled }, change, allowRotate, firstError, secondError } = route
  return <>
    <SettingGroup title={secondEnabled ? t('第一跳（常规出口）') : t('出网方式')}>
      <ProxyForm draft={first} onChange={next => change({ first: next })}
        idPrefix='account-proxy' ariaLabel={t('第一跳代理方式')}
        allowRotate={allowRotate && !secondEnabled} showTest={!secondEnabled} />
      {firstError ? <p className='detail text-destructive acct-dlg-block'>
        {t('当前代理不可用：{error}（不会自动改为直连）', { error: firstError })}
      </p> : null}
    </SettingGroup>
    <SettingGroup title={t('第二跳（可选）')}>
      <Field className='acct-dlg-toggle-field'>
        <div><FieldLabel htmlFor='account-second-enabled'>{t('启用第二跳')}</FieldLabel>
          <FieldDescription>{t('默认只使用第一跳；开启后按「第一跳 → 第二跳 → 上游」连接。')}</FieldDescription>
        </div>
        <Switch id='account-second-enabled' checked={secondEnabled} onCheckedChange={next => change({ secondEnabled: next })} />
      </Field>
      {secondEnabled ? <>
        <ProxyForm draft={second} onChange={next => change({ second: next })}
          idPrefix='account-second-proxy' ariaLabel={t('第二跳代理方式')} allowRotate={allowRotate} showTest={false} />
        {secondError ? <p className='detail text-destructive acct-dlg-block'>
          {t('第二跳代理不可用：{error}', { error: secondError })}
        </p> : null}
        <div className='field-row mt-3'>
          <Button variant='outline' size='sm' disabled={disabled}
            onClick={() => void route.test()}>{route.testing ? t('测试中…') : t('测试当前链路')}</Button>
          <span className='detail' role='status'>{route.result}</span>
        </div>
      </> : null}
    </SettingGroup>
  </>
}
