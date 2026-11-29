/**
 * 订阅管理页岛：挂载旧版「订阅管理」弹窗（1:1 还原）。
 *
 * 页面骨架仍由官方外壳提供；这里只负责在 subscriptions 页创建 React root，
 * 默认打开旧版弹窗。关闭后保留一个入口按钮，再次打开。
 */
import * as React from 'react'
import { createRoot } from 'react-dom/client'
import { mountOnPage } from '../island-lazy'
import { t } from '../i18n'
import { SubscriptionManagerDialog } from './subscriptions-sub-view'

function SubscriptionPage(): React.ReactElement {
  const [open, setOpen] = React.useState(true)
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: 12, padding: 16 }}>
      <button type="button" className="wb-btn" onClick={() => setOpen(true)}>
        {t('打开订阅管理')}
      </button>
      {open ? <SubscriptionManagerDialog onClose={() => setOpen(false)} /> : null}
    </div>
  )
}

function ensureSection(): void {
  if (document.querySelector('.page[data-page="subscriptions"]')) return
  const anchor = document.querySelector('.page[data-page="proxies"]')
  const parent = anchor?.parentElement
  if (!parent) return
  const section = document.createElement('section')
  section.className = 'page'
  section.dataset.page = 'subscriptions'
  parent.appendChild(section)
}

// 官方外壳的固定页面清单没有 subscriptions，先补一个 section，事件才能挂上。
ensureSection()

mountOnPage('subscriptions', '.page[data-page="subscriptions"]', () => {
  const host = document.querySelector<HTMLElement>('.page[data-page="subscriptions"]')
  if (!host) return
  host.replaceChildren()
  const container = document.createElement('div')
  host.appendChild(container)
  createRoot(container).render(<SubscriptionPage />)
})