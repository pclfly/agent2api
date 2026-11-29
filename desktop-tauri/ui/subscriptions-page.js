/**
 * 订阅管理页：官方侧边栏固定项，页面实体由本脚本注入。
 *
 * 为什么不改 React 岛产物：本机没有 ui-islands 的 node_modules，手改压缩包不可维护。
 * 这里只做两件事：
 *   1. 在内置页容器里追加一个 `<section class="page" data-page="subscriptions">`，
 *      app.js 的 showPage 会像其它页面一样切换 active；
 *   2. 第一次进入时才给 iframe 设置 src，避免后台常驻请求。
 *
 * 管理页本身由 `extensions/subscriptions/web` 提供（loopback + Bearer token），
 * 默认 http://127.0.0.1:18081；端口不同时改 localStorage：
 *   localStorage.setItem('agent2api-subscriptions-url', 'http://127.0.0.1:18081')
 */
(function () {
  'use strict';

  const PAGE = 'subscriptions';
  const DEFAULT_URL = 'http://127.0.0.1:18081';
  let section = null;
  let frame = null;

  function managerUrl() {
    try {
      const saved = localStorage.getItem('agent2api-subscriptions-url');
      return saved && /^https?:\/\//.test(saved) ? saved : DEFAULT_URL;
    } catch {
      return DEFAULT_URL;
    }
  }

  function build() {
    if (section && section.isConnected) return section;
    const anchor = document.querySelector('.page[data-page="requests"]')
      || document.querySelector('.page[data-page="overview"]');
    if (!anchor || !anchor.parentElement) return null;
    section = document.createElement('section');
    section.className = 'page';
    section.dataset.page = PAGE;
    section.style.cssText = 'padding:0;min-height:0;';
    const wrap = document.createElement('div');
    wrap.style.cssText = 'display:flex;flex-direction:column;height:100%;min-height:0;';
    const hint = document.createElement('div');
    hint.style.cssText = 'padding:8px 16px;font-size:12px;opacity:.7;border-bottom:1px solid rgba(127,127,127,.25);';
    hint.textContent = '订阅管理由独立进程提供；未显示时先运行 extensions/subscriptions/web/server.mjs，或在本页控制台设置 agent2api-subscriptions-url。';
    frame = document.createElement('iframe');
    frame.title = '订阅管理';
    frame.style.cssText = 'flex:1;width:100%;border:0;min-height:0;background:transparent;';
    frame.setAttribute('referrerpolicy', 'no-referrer');
    wrap.append(hint, frame);
    section.append(wrap);
    anchor.parentElement.appendChild(section);
    return section;
  }

  function activate() {
    if (!build()) return;
    if (!frame.getAttribute('src')) frame.setAttribute('src', managerUrl());
  }

  window.wbSubscriptionsPage = { activate };

  // React 外壳可能晚于本脚本挂载，也可能在切页时重渲染页面容器；两处都补一次。
  let attempts = 0;
  function boot() {
    if (!build()) {
      if (attempts++ < 40) setTimeout(boot, 100);
      return;
    }
    if (document.querySelector('.page.active[data-page="' + PAGE + '"]')) activate();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot, { once: true });
  } else {
    boot();
  }
  window.addEventListener('wb:page', (event) => {
    if (event.detail !== PAGE) return;
    setTimeout(() => { build(); activate(); }, 0);
  });
})();