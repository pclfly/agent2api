/**
 * 订阅管理页（官方侧边栏固定项，原生 DOM，无 iframe）。
 *
 * 页面本身由网关提供；订阅的增删/同步/导出由本机 sidecar 进程
 * `extensions/subscriptions/web/server.mjs` 完成（loopback + Bearer token）。
 * 因此这里是同页直连管理接口，不嵌 iframe：
 *   - 地址默认 http://127.0.0.1:18081，可用输入框或 localStorage 覆盖；
 *   - 令牌只放 sessionStorage，随 Authorization 头发送，不进 URL。
 */
(function () {
  'use strict';

  const PAGE = 'subscriptions';
  const DEFAULT_BASE = 'http://127.0.0.1:18081';
  const TOKEN_KEY = 'agent2api-sub-token';
  const BASE_KEY = 'agent2api-subscriptions-url';
  const state = { base: DEFAULT_BASE, token: '', subscriptions: [], busy: false };
  let section = null;
  let body = null;
  let status = null;
  let baseInput = null;
  let tokenInput = null;
  let tableBody = null;
  let styled = false;

  const CSS = `
  .sub-page { padding: 18px 22px; display: flex; flex-direction: column; gap: 14px; max-width: 1100px; }
  .sub-head { display: flex; flex-direction: column; gap: 4px; }
  .sub-title { font-size: 16px; font-weight: 600; }
  .sub-note { font-size: 12px; opacity: .7; }
  .sub-connect, .sub-form { display: flex; gap: 10px; flex-wrap: wrap; align-items: end; }
  .sub-label { display: grid; gap: 4px; font-size: 12px; opacity: .85; }
  .sub-input { font: inherit; padding: 6px 8px; border: 1px solid rgba(127,127,127,.35); border-radius: 6px; background: transparent; color: inherit; }
  .sub-btn { font: inherit; padding: 6px 12px; border-radius: 6px; border: 1px solid rgba(127,127,127,.35); background: transparent; color: inherit; cursor: pointer; margin-right: 6px; }
  .sub-primary { border-color: currentColor; }
  .sub-danger { color: #c0392b; }
  .sub-table { width: 100%; border-collapse: collapse; font-size: 13px; }
  .sub-table th, .sub-table td { text-align: left; padding: 7px 8px; border-bottom: 1px solid rgba(127,127,127,.25); }
  .sub-empty { opacity: .6; }
  .sub-actions { display: flex; gap: 8px; }
  .sub-status { font-size: 12px; opacity: .8; white-space: pre-wrap; }
  .sub-error { color: #c0392b; opacity: 1; }
  `;

  function ensureStyle() {
    if (styled) return;
    styled = true;
    const style = document.createElement('style');
    style.dataset.owner = 'subscriptions-page';
    style.textContent = CSS;
    document.head.appendChild(style);
  }

  const el = (tag, props = {}, children = []) => {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(props)) {
      if (key === 'text') node.textContent = value;
      else if (key === 'class') node.className = value;
      else if (key === 'style') node.style.cssText = value;
      else if (key.startsWith('on')) node[key] = value;
      else node.setAttribute(key, value);
    }
    for (const child of [].concat(children)) if (child) node.append(child);
    return node;
  };

  function readBase() {
    try {
      const saved = localStorage.getItem(BASE_KEY);
      return saved && /^https?:\/\//.test(saved) ? saved.replace(/\/$/, '') : DEFAULT_BASE;
    } catch {
      return DEFAULT_BASE;
    }
  }

  function readToken() {
    try { return sessionStorage.getItem(TOKEN_KEY) || ''; } catch { return ''; }
  }

  function setStatus(text, error) {
    if (!status) return;
    status.textContent = text;
    status.className = error ? 'sub-status sub-error' : 'sub-status';
  }

  async function api(path, init = {}) {
    const response = await fetch(state.base + path, {
      ...init,
      headers: {
        authorization: `Bearer ${state.token}`,
        'content-type': 'application/json',
        ...(init.headers || {}),
      },
    });
    const payload = await response.json().catch(() => ({}));
    if (!response.ok || payload.ok === false) {
      throw new Error(payload.error || `HTTP ${response.status}`);
    }
    return payload;
  }

  function busy(run) {
    if (state.busy) return;
    state.busy = true;
    Promise.resolve().then(run).catch((error) => setStatus(error.message, true))
      .finally(() => { state.busy = false; });
  }

  async function load() {
    const data = await api('/api/config');
    state.subscriptions = data.subscriptions || [];
    renderRows();
    setStatus(`已连接：${state.subscriptions.length} 个订阅`);
  }

  function renderRows() {
    if (!tableBody) return;
    if (!state.subscriptions.length) {
      tableBody.replaceChildren(el('tr', {}, [el('td', { colspan: '4', class: 'sub-empty', text: '还没有订阅' })]));
      return;
    }
    tableBody.replaceChildren(...state.subscriptions.map((sub) => el('tr', {}, [
      el('td', { text: sub.id }),
      el('td', { text: sub.host }),
      el('td', { text: sub.url }),
      el('td', {}, [
        el('button', {
          type: 'button', text: '同步', class: 'sub-btn',
          onclick: () => busy(async () => {
            setStatus(`正在同步 ${sub.id}…`);
            const result = await api(`/api/sync/${sub.id}`, { method: 'POST' });
            await load();
            setStatus(`${sub.id}：解析 ${result.counts?.parsed ?? 0}，导出 ${result.exported}，跳过 ${result.counts?.skipped ?? 0}`);
          }),
        }),
        el('button', {
          type: 'button', text: '删除', class: 'sub-btn sub-danger',
          onclick: () => busy(async () => {
            await api(`/api/subscriptions/${sub.id}`, { method: 'DELETE' });
            await load();
            setStatus(`已删除 ${sub.id}`);
          }),
        }),
      ]),
    ])));
  }

  function connect() {
    state.base = (baseInput.value || DEFAULT_BASE).trim().replace(/\/$/, '');
    state.token = tokenInput.value.trim();
    if (!/^https?:\/\//.test(state.base)) { setStatus('管理地址必须以 http:// 或 https:// 开头', true); return; }
    try {
      localStorage.setItem(BASE_KEY, state.base);
      sessionStorage.setItem(TOKEN_KEY, state.token);
    } catch { /* 隐私模式忽略 */ }
    busy(async () => {
      try { await load(); } catch (error) {
        setStatus(`连接失败：${error.message}（先运行 extensions/subscriptions/web/server.mjs）`, true);
      }
    });
  }

  function build() {
    if (section && section.isConnected) return section;
    ensureStyle();
    const anchor = document.querySelector('.page[data-page="requests"]')
      || document.querySelector('.page[data-page="overview"]');
    if (!anchor || !anchor.parentElement) return null;

    baseInput = el('input', { type: 'text', value: readBase(), size: '30', 'aria-label': '管理地址' });
    tokenInput = el('input', { type: 'password', value: readToken(), size: '24', autocomplete: 'off', 'aria-label': '管理令牌' });
    baseInput.className = 'sub-input';
    tokenInput.className = 'sub-input';
    tableBody = el('tbody');
    status = el('div', { class: 'sub-status' });

    const connectButton = el('button', { type: 'button', text: '连接', class: 'sub-btn sub-primary', onclick: connect });
    const applyButton = el('button', {
      type: 'button', text: '导出给 route-sidecar', class: 'sub-btn sub-primary',
      onclick: () => busy(async () => {
        const result = await api('/api/apply', { method: 'POST' });
        setStatus(`已写入 ${result.path}（${result.nodes} 个节点）；在 sidecar 配置里引用后重启生效`);
      }),
    });

    const addForm = el('form', {
      class: 'sub-form',
      onsubmit: (event) => {
        event.preventDefault();
        const data = new FormData(event.target);
        busy(async () => {
          await api('/api/subscriptions', {
            method: 'POST',
            body: JSON.stringify({
              id: String(data.get('id') || '').trim(),
              url: String(data.get('url') || '').trim(),
              allowHosts: String(data.get('hosts') || '').split(',').map((s) => s.trim()).filter(Boolean),
            }),
          });
          event.target.reset();
          await load();
          setStatus('已保存；点“同步”拉取节点');
        });
      },
    }, [
      el('label', { class: 'sub-label' }, ['ID', el('input', { name: 'id', required: 'required', class: 'sub-input', size: '10' })]),
      el('label', { class: 'sub-label' }, ['订阅地址', el('input', { name: 'url', required: 'required', class: 'sub-input', size: '34', placeholder: 'https://…' })]),
      el('label', { class: 'sub-label' }, ['允许主机', el('input', { name: 'hosts', required: 'required', class: 'sub-input', size: '22', placeholder: 'a.example,b.example' })]),
      el('button', { type: 'submit', text: '保存', class: 'sub-btn sub-primary' }),
    ]);

    const content = el('div', { class: 'sub-page' }, [
      el('div', { class: 'sub-head' }, [
        el('div', { class: 'sub-title', text: '订阅管理' }),
        el('div', { class: 'sub-note', text: '由本机 sidecar 进程管理；页面不修改官方 Server，节点经 route-sidecar 的 nodesFile 生效。' }),
      ]),
      el('div', { class: 'sub-connect' }, [
        el('label', { class: 'sub-label' }, ['管理地址', baseInput]),
        el('label', { class: 'sub-label' }, ['管理令牌', tokenInput]),
        connectButton,
      ]),
      el('table', { class: 'sub-table' }, [
        el('thead', {}, [el('tr', {}, [
          el('th', { text: 'ID' }), el('th', { text: '主机' }), el('th', { text: '地址' }), el('th', { text: '操作' }),
        ])]),
        tableBody,
      ]),
      addForm,
      el('div', { class: 'sub-actions' }, [applyButton]),
      status,
    ]);

    section = el('section', { class: 'page', 'data-page': PAGE });
    section.append(content);
    anchor.parentElement.appendChild(section);
    return section;
  }

  function activate() {
    if (!build()) return;
    if (state.token) busy(() => load().catch(() => {}));
  }

  window.wbSubscriptionsPage = { activate };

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