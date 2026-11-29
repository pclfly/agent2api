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
  const state = { base: '', token: '', subs: [], busy: false, connected: false, stale: false, kernel: null, kernelSettings: false };
  let section = null;
  let grid = null;
  let status = null;
  let dialog = null;
  let form = null;
  let nodesDialog = null;
  let nodesBody = null;
  let nodesTitle = null;
  let kernelBox = null;
  let kernelList = null;
  let listenSub = null;
  let nodesStatus = null;
  let editing = null;
  let syncKindFields = null;
  let styled = false;

  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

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
  .sub-kernel { display: flex; flex-direction: column; gap: 8px; padding: 12px 14px; border: 1px solid rgba(127,127,127,.3); border-radius: 10px; background: rgba(127,127,127,.04); }
  .sub-kernel-head { display: flex; align-items: baseline; gap: 10px; flex-wrap: wrap; }
  .sub-kernel-state { font-size: 12px; font-weight: 500; color: #2563eb; }
  .sub-kernel-meta { font-size: 11px; opacity: .6; overflow-wrap: anywhere; }
  .sub-kernel-list { display: flex; flex-direction: column; gap: 6px; max-height: 260px; overflow: auto; padding: 8px; border: 1px solid rgba(127,127,127,.25); border-radius: 8px; }
  .sub-kernel-node { display: flex; align-items: center; gap: 8px; font-size: 12px; }
  .sub-kernel-node span:first-of-type { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .sub-badge { font-size: 10px; padding: 1px 6px; border-radius: 999px; border: 1px solid rgba(127,127,127,.4); opacity: .8; }
  .sub-badge.file { border-color: rgba(220,147,46,.5); color: #b9770e; opacity: 1; }
  .sub-schemes { font-size: 11px; opacity: .6; }
  .sub-error-line { font-size: 11.5px; color: #c0392b; word-break: break-all; }
  .sub-tabs { display: inline-flex; gap: 4px; padding: 2px; border: 1px solid rgba(127,127,127,.3); border-radius: 8px; }
  .sub-tab { font: inherit; font-size: 12px; padding: 4px 10px; border: 0; border-radius: 6px; background: transparent; color: inherit; cursor: pointer; opacity: .7; }
  .sub-tab.on { background: rgba(37,99,235,.14); color: inherit; opacity: 1; }
  .sub-nodes-table { width: 100%; border-collapse: collapse; font-size: 12px; }
  .sub-nodes-table th, .sub-nodes-table td { text-align: left; padding: 6px 8px; border-bottom: 1px solid rgba(127,127,127,.22); }
  .sub-nodes-table td.mono { font-family: ui-monospace, monospace; font-size: 11.5px; }
  .sub-error { color: #c0392b; }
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
    try {
      const health = await api('/api/health');
      state.stale = !Array.isArray(health.features) || !health.features.includes('listen');
    } catch {
      state.stale = false;
    }
  }

  async function load() {
    const data = await api('/api/config');
    state.subs = data.subscriptions || [];
    render();
    await refreshKernel();
  }

  async function refreshKernel() {
    try { state.kernel = await api('/api/kernel'); } catch { return; }
    renderKernel();
  }

  function renderKernel() {
    if (!kernelBox || !state.kernel) return;
    const k = state.kernel;
    const status = k.downloading
      ? `下载中 ${k.progress?.total ? Math.floor((k.progress.received / k.progress.total) * 100) + '%' : '…'}`
      : k.running ? `运行中 · ${k.listenerCount} 个节点在监听` : k.installed ? '已安装，未运行' : '未安装';
    const actions = [
      el('button', { type: 'button', class: 'sub-btn', text: '内核设置', onclick: () => { state.kernelSettings = !state.kernelSettings; renderKernel(); } }),
    ];
    if (!k.downloading && !k.running && !k.installed) {
      actions.push(el('button', {
        type: 'button', class: 'sub-btn sub-primary', text: '下载内核',
        onclick: () => busy(async () => {
          setStatus('正在下载内核…');
          const timer = setInterval(() => refreshKernel(), 800);
          try {
            const result = await api('/api/kernel/download', { method: 'POST', body: JSON.stringify({ url: k.downloadUrl }) });
            setStatus(`内核已下载：${result.path}（${result.bytes} 字节）`);
          } finally { clearInterval(timer); await refreshKernel(); }
        }),
      }));
    }
    if (k.installed && !k.running) actions.push(el('button', { type: 'button', class: 'sub-btn sub-primary', text: '启动内核', onclick: () => busy(() => kernelAction('start', '内核已启动')) }));
    if (k.running) actions.push(el('button', { type: 'button', class: 'sub-btn', text: '重启内核', onclick: () => busy(() => kernelAction('restart', '内核已重启')) }));
    if (k.running) actions.push(el('button', { type: 'button', class: 'sub-btn', text: '停止内核', onclick: () => busy(() => kernelAction('stop', '内核已停止')) }));
    if (k.installed && !k.running) {
      actions.push(el('button', {
        type: 'button', class: 'sub-btn sub-danger', text: '删除内核',
        onclick: () => busy(async () => {
          if (!window.confirm('删除内核可执行文件与配置？')) return;
          await api('/api/kernel/remove', { method: 'POST' });
          await refreshKernel();
          setStatus('内核已删除');
        }),
      }));
    }

    const meta = [
      `版本 ${k.version || '—'}`,
      `端口区间 ${k.portBase}-${k.portEnd}`,
      k.pid ? `PID ${k.pid}` : '',
      k.path ? `路径 ${k.path}` : '',
    ].filter(Boolean).join(' · ');

    const settingsForm = !state.kernelSettings ? null : el('form', {
      class: 'sub-form', style: 'padding:0',
      onsubmit: (event) => {
        event.preventDefault();
        const data = new FormData(event.target);
        busy(async () => {
          await api('/api/kernel/settings', { method: 'POST', body: JSON.stringify({
            portBase: Number(data.get('portBase')), portEnd: Number(data.get('portEnd')),
            path: String(data.get('path') || ''), downloadUrl: String(data.get('downloadUrl') || ''),
          }) });
          state.kernelSettings = false;
          await refreshKernel();
          setStatus('内核设置已保存；端口区间变更需重启内核生效');
        });
      },
    }, [
      el('div', { style: 'display:flex; gap:10px; flex-wrap:wrap' }, [
        el('label', { class: 'sub-field' }, ['起始端口', el('input', { name: 'portBase', type: 'number', min: '1024', max: '65535', value: String(k.portBase), required: 'required' })]),
        el('label', { class: 'sub-field' }, ['结束端口', el('input', { name: 'portEnd', type: 'number', min: '1024', max: '65535', value: String(k.portEnd), required: 'required' })]),
      ]),
      el('label', { class: 'sub-field' }, ['内核可执行文件路径（留空用数据目录 kernel/bin）', el('input', { name: 'path', type: 'text', value: k.path || '', placeholder: '例如 D:\tools\mihomo.exe' })]),
      el('label', { class: 'sub-field' }, ['下载地址（留空使用官方默认包）', el('input', { name: 'downloadUrl', type: 'text', value: k.downloadUrl || '', placeholder: k.defaultDownloadUrl || 'https://…' })]),
      el('div', { class: 'sub-hint', text: k.defaultDownloadUrl ? `留空时下载官方 mihomo ${k.defaultVersion}（${k.defaultDownloadUrl.split('/').pop()}），并校验 sha256。` : '当前平台没有内置默认包，请填写下载地址。' }),
      el('div', { class: 'sub-dialog-actions' }, [el('button', { type: 'submit', class: 'sub-btn sub-primary', text: '保存设置' })]),
    ]);

    kernelBox.replaceChildren(...[
      el('div', { class: 'sub-kernel-head' }, [
        el('b', { text: '代理内核' }),
        el('span', { class: 'sub-kernel-state', text: status }),
        el('span', { class: 'sub-kernel-meta', text: meta }),
      ]),
      k.error ? el('div', { class: 'sub-error-line', text: k.error }) : null,
      el('div', { class: 'sub-actions' }, actions),
      settingsForm,
    ].filter(Boolean));
  }

  async function kernelAction(action, done) {
    await api(`/api/kernel/${action}`, { method: 'POST' });
    await load();
    setStatus(done);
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
    return `直连节点 ${parsed}${exported ? ` · 可导出 ${exported}` : ''}${skipped ? ` · 跳过 ${skipped}` : ''}`;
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
    const source = sub.kind === 'file' ? (sub.fileName || '本地文件') : sub.url;
    return el('div', { class: 'sub-card' + (sub.enabled === false ? ' off' : '') }, [
      el('div', { class: 'sub-card-top' }, [
        el('div', { class: 'sub-name', title: source }, [
          sub.name || sub.id,
          el('span', { class: 'sub-id', text: sub.id }),
          el('span', { class: 'sub-badge' + (sub.kind === 'file' ? ' file' : ''), text: sub.kind === 'file' ? '本地文件' : '链接' }),
        ]),
        el('label', { class: 'sub-switch' }, [toggle, sub.enabled === false ? '已停用' : '启用']),
      ]),
      el('div', { class: 'sub-url', text: source }),
      el('div', { class: 'sub-meta' }, [
        el('span', {}, ['主机 ', el('b', { text: sub.host })]),
        el('span', { text: countsText(sub) }),
        el('span', { text: `同步 ${fmtTime(sub.lastSyncAt)}` }),
      ]),
      (sub.schemes || []).length ? el('div', { class: 'sub-schemes', text: '直连解析 ' + sub.schemes.join(' / ') }) : null,
      sub.kernelAvailable ? el('div', { class: 'sub-schemes', text: `内核可监听 ${sub.kernelAvailable} 个，已选 ${(sub.listen || []).length} 个` }) : null,
      (sub.ports || []).length ? el('div', { class: 'sub-schemes', text: '监听端口 ' + sub.ports.map((item) => item.port).join(', ') }) : null,
      (sub.exclude || []).length ? el('div', { class: 'sub-schemes', text: '过滤词 ' + sub.exclude.join(' / ') }) : null,
      sub.lastError ? el('div', { class: 'sub-error-line', text: `上次失败：${sub.lastError}` }) : null,
      el('div', { class: 'sub-actions' }, [
        sub.nodes > 0 ? el('button', { type: 'button', class: 'sub-btn', text: `节点 ${sub.nodes}`, onclick: () => openNodes(sub) }) : null,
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
            if (!window.confirm(`删除订阅「${sub.name || sub.id}」？已同步的节点目录也会一并删除。`)) return;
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

  async function openNodes(sub) {
    busy(async () => {
      listenSub = sub;
      const [parsed, kernel] = await Promise.all([
        api(`/api/subscriptions/${sub.id}/nodes`).catch(() => ({ nodes: [], counts: {} })),
        api(`/api/subscriptions/${sub.id}/kernel-nodes`).catch(() => ({ nodes: [] })),
      ]);
      nodesTitle.textContent = `${sub.name || sub.id}：解析 ${parsed.nodes.length} 个 · 内核可监听 ${kernel.nodes.length} 个`;
      const rows = parsed.nodes.map((node) => el('tr', {}, [
        el('td', { text: (node.scheme || '').toUpperCase() }),
        el('td', { text: node.name || '' }),
        el('td', { class: 'mono', text: node.host }),
        el('td', { text: String(node.port ?? '') }),
        el('td', { class: 'mono', text: (node.credentialSha256 || '').slice(0, 12) }),
      ]));
      nodesBody.replaceChildren(...(rows.length ? rows : [el('tr', {}, [el('td', { colspan: '5', text: '没有解析出的节点' })])]));

      const selected = kernel.nodes.filter((node) => node.selected).length;
      nodesStatus.textContent = '';
      nodesStatus.className = 'sub-status';
      kernelList.replaceChildren(
        el('div', { class: 'sub-hint', text: `勾选后分配监听端口（已选 ${selected} / 共 ${kernel.nodes.length}）。不勾选不会监听。` }),
        ...(kernel.nodes.length ? kernel.nodes.map((node) => {
          const box = el('input', { type: 'checkbox', value: node.name });
          box.checked = !!node.selected;
          return el('label', { class: 'sub-kernel-node' }, [
            box,
            el('span', { text: node.name }),
            node.port ? el('span', { class: 'sub-schemes', text: `端口 ${node.port}` }) : null,
          ]);
        }) : [el('div', { class: 'sub-hint', text: '没有可交给内核的 Clash 节点；纯节点列表无法监听。' })]),
      );
      nodesDialog.showModal();
      setStatus(`已载入解析节点 ${parsed.nodes.length} 个，内核节点 ${kernel.nodes.length} 个`);
    });
  }


  function qrButton(urlInput, hostsInput) {
    if (typeof window.BarcodeDetector !== 'function') return null;
    const input = el('input', { type: 'file', accept: 'image/*', style: 'display:none' });
    const button = el('button', {
      type: 'button', class: 'sub-btn', text: '从二维码导入',
      onclick: () => input.click(),
    });
    input.onchange = async () => {
      const file = input.files && input.files[0];
      if (!file) return;
      try {
        const bitmap = await createImageBitmap(file);
        const codes = await new window.BarcodeDetector({ formats: ['qr_code'] }).detect(bitmap);
        const value = codes[0]?.rawValue || '';
        if (!/^https?:\/\//.test(value)) throw new Error('二维码里没有订阅链接');
        urlInput.value = value;
        if (!hostsInput.value.trim()) {
          try { hostsInput.value = new URL(value).hostname; } catch { /* 忽略 */ }
        }
        setStatus('已从二维码读取订阅地址');
      } catch (error) {
        setStatus(`二维码识别失败：${error.message}`, true);
      } finally {
        input.value = '';
      }
    };
    return el('span', {}, [input, button]);
  }

  function openDialog(sub) {
    editing = sub || null;
    form.querySelector('[name="id"]').value = sub?.id || '';
    form.querySelector('[name="id"]').disabled = !!sub;
    form.querySelector('[name="name"]').value = sub?.name || '';
    const kindSelect = form.querySelector('[name="kind"]');
    kindSelect.value = sub?.kind === 'file' ? 'file' : 'url';
    form.querySelector('[name="url"]').value = sub?.url || '';
    form.querySelector('[name="hosts"]').value = (sub?.allowHosts || []).join(',');
    form.querySelector('[name="exclude"]').value = (sub?.exclude || []).join(' ');
    form.querySelector('[name="file"]').value = '';
    form.querySelector('[data-role="file-hint"]').textContent = sub?.kind === 'file'
      ? `当前文件：${sub.fileName || '本地文件'}；不选新文件则保持不变。` : '选择一个本地 YAML 或节点列表文件。';
    form.querySelector('[name="enabled"]').checked = sub ? sub.enabled !== false : true;
    syncKindFields?.();
    dialog.showModal();
  }

  function build() {
    if (section && section.isConnected) return section;
    ensureStyle();
    const anchor = document.querySelector('.page[data-page="requests"]')
      || document.querySelector('.page[data-page="overview"]');
    if (!anchor || !anchor.parentElement) return null;

    grid = el('div', { class: 'sub-grid' });
    kernelBox = el('div', { class: 'sub-kernel' });
    status = el('div', { class: 'sub-status' });
    dialog = el('dialog', { class: 'sub-dialog' });
    nodesTitle = el('h3', { text: '节点' });
    nodesBody = el('tbody');
    kernelList = el('div', { class: 'sub-kernel-list' });
    nodesStatus = el('div', { class: 'sub-status' });
    nodesDialog = el('dialog', { class: 'sub-dialog' }, [
      el('div', { class: 'sub-form' }, [
        nodesTitle,
        el('div', { style: 'max-height:min(60vh,520px); overflow:auto; border:1px solid rgba(127,127,127,.25); border-radius:8px' }, [
          el('table', { class: 'sub-nodes-table' }, [
            el('thead', {}, [el('tr', {}, [
              el('th', { text: '协议' }), el('th', { text: '名称' }), el('th', { text: '主机' }),
              el('th', { text: '端口' }), el('th', { text: '凭据哈希' }),
            ])]),
            nodesBody,
          ]),
        ]),
        el('h3', { text: '内核节点（手动勾选监听）' }),
        kernelList,
        nodesStatus,
        el('div', { class: 'sub-dialog-actions' }, [
          el('button', {
            type: 'button', class: 'sub-btn sub-primary', text: '保存监听',
            onclick: () => busy(async () => {
              if (!listenSub) return;
              const names = [...kernelList.querySelectorAll('input[type=checkbox]:checked')].map((box) => box.value);
              try {
                await api(`/api/subscriptions/${listenSub.id}/listen`, { method: 'POST', body: JSON.stringify({ names }) });
                await load();
                nodesStatus.textContent = `已保存 ${names.length} 个监听节点；内核已按选择重启`;
                nodesStatus.className = 'sub-status';
              } catch (error) {
                nodesStatus.textContent = `保存失败：${error.message}。若提示版本过旧，请先点“重启 sidecar”。`;
                nodesStatus.className = 'sub-status sub-error';
              }
            }),
          }),
          el('button', { type: 'button', class: 'sub-btn', text: '关闭', onclick: () => nodesDialog.close() }),
        ]),
      ]),
    ]);
    form = el('form', {
      class: 'sub-form',
      onsubmit: (event) => {
        event.preventDefault();
        const data = new FormData(event.target);
        const id = String(data.get('id') || '').trim();
        const name = String(data.get('name') || '').trim();
        const kind = String(data.get('kind') || 'url');
        const enabled = data.get('enabled') === 'on';
        const file = form.querySelector('[name="file"]').files?.[0] || null;
        busy(async () => {
          const payload = { id, name, enabled, excludeKeywords: String(data.get('exclude') || '') };
          if (kind === 'file') {
            if (!file && !editing) throw new Error('请选择本地订阅文件');
            if (file) {
              const bytes = new Uint8Array(await file.arrayBuffer());
              let binary = '';
              for (let i = 0; i < bytes.length; i += 0x8000) {
                binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
              }
              payload.contentBase64 = btoa(binary);
              payload.fileName = file.name;
            }
          } else {
            payload.url = String(data.get('url') || '').trim();
            payload.allowHosts = String(data.get('hosts') || '').split(',').map((s) => s.trim()).filter(Boolean);
          }
          if (editing) await api(`/api/subscriptions/${editing.id}`, { method: 'PATCH', body: JSON.stringify(payload) });
          else await api('/api/subscriptions', { method: 'POST', body: JSON.stringify(payload) });
          dialog.close();
          await load();
          setStatus(editing ? '已保存修改' : '已保存；点“强制刷新”拉取节点');
        });
      },
    }, (() => {
      const kind = el('select', { name: 'kind', class: 'sub-input' }, [
        el('option', { value: 'url', text: '链接订阅' }),
        el('option', { value: 'file', text: '本地文件' }),
      ]);
      const urlInput = el('input', { name: 'url', type: 'text', placeholder: 'https://…' });
      const hostsInput = el('input', { name: 'hosts', type: 'text', placeholder: 'a.example,b.example' });
      const fileInput = el('input', { name: 'file', type: 'file', accept: '.yaml,.yml,.txt,text/plain' });
      const urlFields = el('div', { class: 'sub-form', style: 'padding:0; gap:10px', 'data-fields': 'url' }, [
        el('label', { class: 'sub-field' }, ['订阅地址', urlInput]),
        el('div', { style: 'display:flex; gap:8px; align-items:center; flex-wrap:wrap' }, [
          el('label', { class: 'sub-field', style: 'flex:1; min-width:220px' }, ['允许主机（逗号分隔，可填父域）', hostsInput]),
          qrButton(urlInput, hostsInput),
        ]),
      ]);
      const fileFields = el('div', { class: 'sub-form', style: 'padding:0; gap:10px', 'data-fields': 'file', hidden: 'hidden' }, [
        el('label', { class: 'sub-field' }, ['本地订阅文件（YAML / 节点列表，最大 4 MiB）', fileInput]),
        el('div', { class: 'sub-hint', 'data-role': 'file-hint' }),
      ]);
      const syncKind = () => {
        const current = kind.value;
        urlFields.hidden = current !== 'url';
        fileFields.hidden = current !== 'file';
        urlInput.required = current === 'url';
        hostsInput.required = current === 'url';
        fileInput.required = current === 'file' && !editing;
      };
      kind.onchange = syncKind;
      syncKindFields = syncKind;
      return [
        el('h3', { text: '订阅' }),
        el('label', { class: 'sub-field' }, ['类型', kind]),
        el('label', { class: 'sub-field' }, ['ID（小写字母/数字/_-，保存后不可改）', el('input', { name: 'id', type: 'text', required: 'required', pattern: '[a-z0-9][a-z0-9_-]{0,31}' })]),
        el('label', { class: 'sub-field' }, ['名称', el('input', { name: 'name', type: 'text', placeholder: '留空则用 ID' })]),
        urlFields,
        fileFields,
        el('label', { class: 'sub-field' }, ['节点名过滤词（空格或逗号分隔，命中则不交给内核/导出）', el('input', { name: 'exclude', type: 'text', placeholder: '剩余流量 到期 招代理' })]),
        el('label', { class: 'sub-switch' }, [el('input', { name: 'enabled', type: 'checkbox' }), '启用（导出节点时包含）']),
        el('div', { class: 'sub-dialog-actions' }, [
          el('button', { type: 'button', class: 'sub-btn', text: '取消', onclick: () => dialog.close() }),
          el('button', { type: 'submit', class: 'sub-btn sub-primary', text: '保存' }),
        ]),
      ];
    })());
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
            type: 'button', class: 'sub-btn', text: '重启 sidecar',
            onclick: () => busy(async () => {
              if (!window.confirm('重启订阅管理 sidecar？正在进行的同步会中断，随后页面会自动重连。')) return;
              const response = await fetch('/api/subscriptions/restart', { method: 'POST', credentials: 'same-origin' });
              const payload = await response.json().catch(() => ({}));
              if (!response.ok || payload.ok === false) throw new Error(payload.error || `HTTP ${response.status}`);
              state.connected = false;
              state.stale = false;
              setStatus('sidecar 重启中，等待新进程监听…');
              let lastError = null;
              for (let attempt = 0; attempt < 40; attempt += 1) {
                try {
                  await connect();
                  await load();
                  setStatus(`sidecar 已重启并重新连接（${state.base}）`);
                  return;
                } catch (error) {
                  lastError = error;
                  await sleep(250);
                }
              }
              throw lastError || new Error('sidecar 重启后未能连接');
            }),
          }),
          el('button', {
            type: 'button', class: 'sub-btn', text: '导出给 route-sidecar',
            onclick: () => busy(async () => {
              const result = await api('/api/apply', { method: 'POST' });
              setStatus(`已写入 ${result.path}（${result.nodes} 个节点${result.skipped?.length ? `，跳过 ${result.skipped.length} 条未同步/停用` : ''}）；sidecar 重启后生效`);
            }),
          }),
          el('button', {
            type: 'button', class: 'sub-btn', text: '同步全部',
            onclick: () => busy(async () => {
              const result = await api('/api/sync', { method: 'POST' });
              await load();
              const ok = result.results.filter((item) => item.ok).length;
              const failed = result.results.length - ok;
              setStatus(`同步完成：成功 ${ok} 条${failed ? `，失败 ${failed} 条` : ''}`);
            }),
          }),
          el('button', { type: 'button', class: 'sub-btn', text: '刷新列表', onclick: () => busy(() => load().then(() => setStatus('已刷新'))) }),
        ]),
      ]),
      kernelBox,
      grid,
      status,
      dialog,
      nodesDialog,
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
        if (state.stale) setStatus('后台订阅服务版本过旧：当前只能查看/编辑基础订阅，请重启 Server 后使用同步全部、本地文件和节点明细', true);
        else setStatus(`已自动连接本机订阅服务（${state.base}）`);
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