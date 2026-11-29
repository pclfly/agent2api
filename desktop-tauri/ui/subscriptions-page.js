/**
 * 订阅管理页（官方侧边栏固定项，原生 DOM，无 iframe）。
 *
 * 进程由宿主在启动时拉起，页面通过同一网关的 `/api/subscriptions/manage`
 * 拿到 {base, token} 后自动连接，不需要用户填地址或令牌。
 * 订阅的抓取/解析/导出由 `extensions/subscriptions/web/server.mjs` 完成。
 */
(function () {
  'use strict';

  const PAGE = 'subscriptions';
  const state = { base: '', token: '', subs: [], busy: false, connected: false };
  let section = null;
  let grid = null;
  let status = null;
  let dialog = null;
  let form = null;
  let editing = null;
  let styled = false;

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

  const CSS = `
  .sub-page { padding: 18px 22px 32px; display: flex; flex-direction: column; gap: 16px; max-width: 1180px; }
  .sub-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; flex-wrap: wrap; }
  .sub-title { font-size: 17px; font-weight: 600; }
  .sub-note { font-size: 12px; opacity: .68; margin-top: 4px; max-width: 720px; line-height: 1.6; }
  .sub-toolbar { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
  .sub-btn { font: inherit; font-size: 13px; padding: 6px 12px; border-radius: 7px; border: 1px solid rgba(127,127,127,.35); background: transparent; color: inherit; cursor: pointer; }
  .sub-btn:hover { background: rgba(127,127,127,.1); }
  .sub-btn:disabled { opacity: .5; cursor: default; }
  .sub-primary { background: #2563eb; border-color: #2563eb; color: #fff; }
  .sub-primary:hover { background: #1d4ed8; }
  .sub-danger { color: #c0392b; border-color: rgba(192,57,43,.4); }
  .sub-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(330px, 1fr)); gap: 12px; }
  .sub-card { border: 1px solid rgba(127,127,127,.28); border-radius: 10px; padding: 14px 15px; display: flex; flex-direction: column; gap: 10px; min-height: 150px; }
  .sub-card.off { opacity: .62; }
  .sub-card-top { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
  .sub-name { font-weight: 600; font-size: 14px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .sub-id { font-size: 11px; opacity: .55; margin-left: 6px; }
  .sub-url { font-size: 12px; opacity: .7; word-break: break-all; line-height: 1.5; }
  .sub-meta { display: flex; gap: 14px; font-size: 12px; opacity: .78; flex-wrap: wrap; }
  .sub-meta b { font-weight: 600; }
  .sub-actions { display: flex; gap: 6px; margin-top: auto; flex-wrap: wrap; }
  .sub-switch { display: inline-flex; align-items: center; gap: 6px; font-size: 12px; cursor: pointer; user-select: none; }
  .sub-switch input { accent-color: #2563eb; }
  .sub-empty { padding: 44px 16px; text-align: center; border: 1px dashed rgba(127,127,127,.35); border-radius: 10px; opacity: .7; font-size: 13px; }
  .sub-status { font-size: 12px; opacity: .8; white-space: pre-wrap; min-height: 16px; }
  .sub-error { color: #c0392b; opacity: 1; }
  .sub-dialog { border: 1px solid rgba(127,127,127,.35); border-radius: 12px; padding: 0; width: min(520px, 92vw); background: Canvas; color: CanvasText; }
  .sub-dialog::backdrop { background: rgba(0,0,0,.45); }
  .sub-form { display: grid; gap: 12px; padding: 18px 20px 16px; }
  .sub-form h3 { margin: 0; font-size: 15px; }
  .sub-field { display: grid; gap: 5px; font-size: 12px; }
  .sub-field input[type=text] { font: inherit; font-size: 13px; padding: 7px 9px; border-radius: 7px; border: 1px solid rgba(127,127,127,.4); background: transparent; color: inherit; }
  .sub-hint { font-size: 11px; opacity: .6; }
  .sub-dialog-actions { display: flex; justify-content: flex-end; gap: 8px; margin-top: 4px; }
  `;

  function ensureStyle() {
    if (styled) return;
    styled = true;
    const style = document.createElement('style');
    style.dataset.owner = 'subscriptions-page';
    style.textContent = CSS;
    document.head.appendChild(style);
  }

  function setStatus(text, error) {
    if (!status) return;
    status.textContent = text;
    status.className = error ? 'sub-status sub-error' : 'sub-status';
  }

  function busy(run) {
    if (state.busy) return;
    state.busy = true;
    Promise.resolve().then(run).catch((error) => setStatus(error.message, true))
      .finally(() => { state.busy = false; });
  }

  async function manageInfo() {
    const response = await fetch('/api/subscriptions/manage', { credentials: 'same-origin' });
    const body = await response.json().catch(() => ({}));
    if (!response.ok || body.ok === false) throw new Error(body.error || `HTTP ${response.status}`);
    return body;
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
    if (!response.ok || payload.ok === false) throw new Error(payload.error || `HTTP ${response.status}`);
    return payload;
  }

  async function connect() {
    const info = await manageInfo();
    state.base = String(info.base || '').replace(/\/$/, '');
    state.token = info.token || '';
    state.connected = true;
  }

  async function load() {
    const data = await api('/api/config');
    state.subs = data.subscriptions || [];
    render();
  }

  function fmtTime(iso) {
    if (!iso) return '未同步';
    const date = new Date(iso);
    if (Number.isNaN(date.getTime())) return '未同步';
    return date.toLocaleString('zh-CN', { hour12: false });
  }

  function countsText(sub) {
    const c = sub.counts || {};
    const parsed = Number(c.parsed ?? sub.nodes ?? 0);
    const exported = Number(c.exported ?? 0);
    const skipped = Number(c.skipped ?? 0);
    return `节点 ${parsed}${exported ? ` · 可导出 ${exported}` : ''}${skipped ? ` · 跳过 ${skipped}` : ''}`;
  }

  function card(sub) {
    const toggle = el('input', {
      type: 'checkbox',
      onchange: (event) => busy(async () => {
        await api(`/api/subscriptions/${sub.id}`, { method: 'PATCH', body: JSON.stringify({ enabled: event.target.checked }) });
        await load();
        setStatus(`${sub.name} 已${event.target.checked ? '启用' : '停用'}；导出时${event.target.checked ? '会' : '不会'}包含它的节点`);
      }),
    });
    toggle.checked = sub.enabled !== false;
    return el('div', { class: 'sub-card' + (sub.enabled === false ? ' off' : '') }, [
      el('div', { class: 'sub-card-top' }, [
        el('div', { class: 'sub-name', title: sub.url }, [sub.name || sub.id, el('span', { class: 'sub-id', text: sub.id })]),
        el('label', { class: 'sub-switch' }, [toggle, sub.enabled === false ? '已停用' : '启用']),
      ]),
      el('div', { class: 'sub-url', text: sub.url }),
      el('div', { class: 'sub-meta' }, [
        el('span', {}, ['主机 ', el('b', { text: sub.host })]),
        el('span', { text: countsText(sub) }),
        el('span', { text: `同步 ${fmtTime(sub.lastSyncAt)}` }),
      ]),
      el('div', { class: 'sub-actions' }, [
        el('button', {
          type: 'button', class: 'sub-btn', text: '强制刷新',
          onclick: () => busy(async () => {
            setStatus(`正在同步 ${sub.name || sub.id}…`);
            const result = await api(`/api/sync/${sub.id}`, { method: 'POST' });
            await load();
            const parsed = result.counts?.parsed ?? 0;
            const hint = result.exported === 0 && parsed > 0 ? '（这些节点不是 http/socks，需要内核转本地端口后才能转发）' : '';
            setStatus(`${sub.name || sub.id}：解析 ${parsed}，导出 ${result.exported}${hint}`);
          }),
        }),
        el('button', { type: 'button', class: 'sub-btn', text: '编辑', onclick: () => openDialog(sub) }),
        el('button', {
          type: 'button', class: 'sub-btn sub-danger', text: '删除',
          onclick: () => busy(async () => {
            if (!window.confirm(`删除订阅「${sub.name || sub.id}」？已同步的节点文件不会自动删除。`)) return;
            await api(`/api/subscriptions/${sub.id}`, { method: 'DELETE' });
            await load();
            setStatus(`已删除 ${sub.name || sub.id}`);
          }),
        }),
      ]),
    ]);
  }

  function render() {
    if (!grid) return;
    grid.replaceChildren(...(state.subs.length
      ? state.subs.map(card)
      : [el('div', { class: 'sub-empty', text: '还没有订阅。点“新建订阅”添加第一条。' })]));
  }

  function openDialog(sub) {
    editing = sub || null;
    form.querySelector('[name="id"]').value = sub?.id || '';
    form.querySelector('[name="id"]').disabled = !!sub;
    form.querySelector('[name="name"]').value = sub?.name || '';
    form.querySelector('[name="url"]').value = sub?.url || '';
    form.querySelector('[name="hosts"]').value = (sub?.allowHosts || []).join(',');
    form.querySelector('[name="enabled"]').checked = sub ? sub.enabled !== false : true;
    dialog.showModal();
  }

  function build() {
    if (section && section.isConnected) return section;
    ensureStyle();
    const anchor = document.querySelector('.page[data-page="requests"]')
      || document.querySelector('.page[data-page="overview"]');
    if (!anchor || !anchor.parentElement) return null;

    grid = el('div', { class: 'sub-grid' });
    status = el('div', { class: 'sub-status' });
    dialog = el('dialog', { class: 'sub-dialog' });
    form = el('form', {
      class: 'sub-form',
      onsubmit: (event) => {
        event.preventDefault();
        const data = new FormData(event.target);
        const payload = {
          id: String(data.get('id') || '').trim(),
          name: String(data.get('name') || '').trim(),
          url: String(data.get('url') || '').trim(),
          allowHosts: String(data.get('hosts') || '').split(',').map((s) => s.trim()).filter(Boolean),
          enabled: data.get('enabled') === 'on',
        };
        busy(async () => {
          if (editing) await api(`/api/subscriptions/${editing.id}`, { method: 'PATCH', body: JSON.stringify(payload) });
          else await api('/api/subscriptions', { method: 'POST', body: JSON.stringify(payload) });
          dialog.close();
          await load();
          setStatus(editing ? '已保存修改' : '已保存；点“强制刷新”拉取节点');
        });
      },
    }, [
      el('h3', { text: '订阅' }),
      el('label', { class: 'sub-field' }, ['ID（小写字母/数字/_-，保存后不可改）', el('input', { name: 'id', type: 'text', required: 'required', pattern: '[a-z0-9][a-z0-9_-]{0,31}' })]),
      el('label', { class: 'sub-field' }, ['名称', el('input', { name: 'name', type: 'text', placeholder: '留空则用 ID' })]),
      el('label', { class: 'sub-field' }, ['订阅地址', el('input', { name: 'url', type: 'text', required: 'required', placeholder: 'https://…' })]),
      el('label', { class: 'sub-field' }, ['允许主机（逗号分隔）', el('input', { name: 'hosts', type: 'text', required: 'required', placeholder: 'a.example,b.example' })]),
      el('label', { class: 'sub-switch' }, [el('input', { name: 'enabled', type: 'checkbox' }), '启用（导出节点时包含）']),
      el('div', { class: 'sub-dialog-actions' }, [
        el('button', { type: 'button', class: 'sub-btn', text: '取消', onclick: () => dialog.close() }),
        el('button', { type: 'submit', class: 'sub-btn sub-primary', text: '保存' }),
      ]),
    ]);
    dialog.append(form);

    const content = el('div', { class: 'sub-page' }, [
      el('div', { class: 'sub-head' }, [
        el('div', {}, [
          el('div', { class: 'sub-title', text: '订阅管理' }),
          el('div', { class: 'sub-note', text: '由宿主启动的本机 sidecar 管理；节点通过 route-sidecar 的 nodesFile 生效。停用的订阅不会导出节点。内核由 route-sidecar 监管，不在此页重复下载。' }),
        ]),
        el('div', { class: 'sub-toolbar' }, [
          el('button', { type: 'button', class: 'sub-btn sub-primary', text: '新建订阅', onclick: () => openDialog(null) }),
          el('button', {
            type: 'button', class: 'sub-btn', text: '导出给 route-sidecar',
            onclick: () => busy(async () => {
              const result = await api('/api/apply', { method: 'POST' });
              setStatus(`已写入 ${result.path}（${result.nodes} 个节点${result.skipped?.length ? `，跳过 ${result.skipped.length} 条未同步/停用` : ''}）；sidecar 重启后生效`);
            }),
          }),
          el('button', { type: 'button', class: 'sub-btn', text: '刷新列表', onclick: () => busy(() => load().then(() => setStatus('已刷新'))) }),
        ]),
      ]),
      grid,
      status,
      dialog,
    ]);

    section = el('section', { class: 'page', 'data-page': PAGE });
    section.append(content);
    anchor.parentElement.appendChild(section);
    return section;
  }

  async function activate() {
    const page = build();
    if (!page) return;
    // showPage 先切换 .active 再派发 wb:page；本页若在事件里才创建，
    // 必须自己补上 active，否则 section 因 .page 默认 display:none 而空白。
    page.classList.add('active');
    if (state.connected) { busy(() => load()); return; }
    busy(async () => {
      try {
        await connect();
        await load();
        setStatus(`已自动连接本机订阅服务（${state.base}）`);
      } catch (error) {
        setStatus(`订阅服务不可用：${error.message}。确认启动的是 server 二进制，或设置 AGENT2API_SUBSCRIPTIONS_MANAGER 指向 extensions/subscriptions/web/server.mjs。`, true);
      }
    });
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

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot, { once: true });
  else boot();
  let seenPage = PAGE;
  window.addEventListener('wb:page', (event) => {
    seenPage = event.detail;
    if (event.detail !== PAGE) return;
    // 同步补建并立即标 active；异步再挂一次数据，避免脚本晚于首次点击加载。
    activate();
  });
  window.addEventListener('wb:page', (event) => {
    if (event.detail !== PAGE) return;
    setTimeout(() => { if (seenPage === PAGE) activate(); }, 0);
  });
})();