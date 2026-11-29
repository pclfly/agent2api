// 独立订阅管理页的后端：只监听 loopback、Bearer token；管理订阅清单、
// 触发 extensions/subscriptions/sync.py，并把可用的 http/socks 节点导出给
// route-sidecar（nodesFile）。不修改官方 Server，也不碰官方设置页。
import http from 'node:http';
import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const SYNC = path.resolve(HERE, '..', 'sync.py');
const ID = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const BODY = 64 * 1024;

export class Invalid extends Error {}

function writeJson(file, value) {
  mkdirSync(path.dirname(file), { recursive: true });
  writeFileSync(file, JSON.stringify(value, null, 2) + '\n', { mode: 0o600 });
  if (process.platform !== 'win32') chmodSync(file, 0o600);
}

function readJson(file, fallback) {
  try { return JSON.parse(readFileSync(file, 'utf8')); } catch { return fallback; }
}

function checkUrl(text) {
  let url;
  try { url = new URL(text); } catch { throw new Invalid('URL 不合法'); }
  const loopback = ['127.0.0.1', '::1', 'localhost'].includes(url.hostname);
  if (url.protocol !== 'https:' && !(url.protocol === 'http:' && loopback)) {
    throw new Invalid('订阅地址必须是 https（本机回环可用 http）');
  }
  if (url.username || url.password || url.search || url.hash) {
    throw new Invalid('URL 不得内嵌凭据、查询串或片段');
  }
  return url.toString();
}

export class Manager {
  constructor({ dataDir, token, runSync }) {
    this.dataDir = dataDir;
    this.token = token;
    this.runSync = runSync ?? ((sub, dirs) => this._spawnSync(sub, dirs));
    this.configFile = path.join(dataDir, 'subscriptions.json');
  }

  list() {
    const config = readJson(this.configFile, { subscriptions: [] });
    return {
      subscriptions: config.subscriptions.map((sub) => {
        const inventory = readJson(this._dirs(sub.id).inventory, null);
        return {
          id: sub.id,
          name: sub.name || sub.id,
          url: sub.url,
          allowHosts: sub.allowHosts,
          enabled: sub.enabled !== false,
          host: new URL(sub.url).hostname,
          lastSyncAt: sub.lastSyncAt || null,
          counts: inventory?.counts ?? null,
          nodes: Array.isArray(inventory?.nodes) ? inventory.nodes.length : 0,
        };
      }),
    };
  }

  add(body) {
    if (!body || typeof body.id !== 'string' || !ID.test(body.id)) {
      throw new Invalid('id 只允许小写字母、数字、_、-，最长 32');
    }
    if (typeof body.url !== 'string') throw new Invalid('缺少 url');
    const url = checkUrl(body.url);
    if (!Array.isArray(body.allowHosts) || body.allowHosts.length === 0
      || body.allowHosts.some((host) => typeof host !== 'string' || !host || host.length > 253)) {
      throw new Invalid('allowHosts 必须是非空主机名数组');
    }
    const config = readJson(this.configFile, { subscriptions: [] });
    const index = config.subscriptions.findIndex((item) => item.id === body.id);
    const previous = index >= 0 ? config.subscriptions[index] : {};
    const entry = {
      id: body.id,
      name: typeof body.name === 'string' && body.name.trim() ? body.name.trim().slice(0, 64) : (previous.name || body.id),
      url,
      allowHosts: body.allowHosts,
      enabled: body.enabled !== false,
      lastSyncAt: previous.lastSyncAt || null,
    };
    if (index >= 0) config.subscriptions[index] = entry; else config.subscriptions.push(entry);
    writeJson(this.configFile, config);
    return { id: entry.id, host: new URL(url).hostname };
  }

  patch(id, body) {
    if (typeof id !== 'string' || !ID.test(id)) throw new Invalid('id 不合法');
    if (!body || typeof body !== 'object') throw new Invalid('请求体不合法');
    const config = readJson(this.configFile, { subscriptions: [] });
    const sub = config.subscriptions.find((item) => item.id === id);
    if (!sub) throw new Invalid('订阅不存在');
    if (body.name !== undefined) {
      if (typeof body.name !== 'string' || !body.name.trim()) throw new Invalid('名称不能为空');
      sub.name = body.name.trim().slice(0, 64);
    }
    if (body.enabled !== undefined) sub.enabled = body.enabled !== false;
    if (body.url !== undefined) {
      const url = checkUrl(body.url);
      if (url !== sub.url) { sub.url = url; sub.lastSyncAt = null; }
    }
    if (body.allowHosts !== undefined) {
      if (!Array.isArray(body.allowHosts) || body.allowHosts.length === 0
        || body.allowHosts.some((host) => typeof host !== 'string' || !host || host.length > 253)) {
        throw new Invalid('allowHosts 必须是非空主机名数组');
      }
      sub.allowHosts = body.allowHosts;
    }
    writeJson(this.configFile, config);
    return { id: sub.id };
  }

  remove(id) {
    if (typeof id !== 'string' || !ID.test(id)) throw new Invalid('id 不合法');
    const config = readJson(this.configFile, { subscriptions: [] });
    const next = config.subscriptions.filter((item) => item.id !== id);
    if (next.length === config.subscriptions.length) return false;
    writeJson(this.configFile, { subscriptions: next });
    return true;
  }

  _dirs(id) {
    const state = path.join(this.dataDir, 'state', id);
    return { state, inventory: path.join(state, 'nodes.json'), sidecar: path.join(state, 'sidecar.json') };
  }

  _spawnSync(sub, dirs) {
    mkdirSync(dirs.state, { recursive: true });
    const stateFile = path.join(dirs.state, 'state.json');
    writeJson(stateFile, { url: sub.url, allowHosts: sub.allowHosts });
    // Linux/OpenWrt 通常只有 python3，Windows 的启动器是 python。
    const python = process.env.AGENT2API_PYTHON || (process.platform === 'win32' ? 'python' : 'python3');
    // add() 已把 http 限制在回环地址；这里补上 sync.py 的显式本地开关，
    // 否则本机测试订阅会被“必须是 https”拒绝（公网地址仍走 https）。
    const local = ['127.0.0.1', '::1', 'localhost'].includes(new URL(sub.url).hostname);
    const args = [SYNC, 'fetch', '--state', stateFile, '--out', dirs.state,
      '--emit-sidecar', dirs.sidecar, '--group', sub.id];
    if (local) args.push('--allow-local-http');
    const result = spawnSync(python, args, { encoding: 'utf8', timeout: 120_000 });
    if (result.status !== 0) {
      const detail = String(result.stderr || '').trim().split(String.fromCharCode(10)).filter(Boolean).pop();
      throw new Error(detail ? `同步失败：${detail}` : `同步失败：sync.py 退出码 ${result.status}`);
    }
    return {
      inventory: readJson(dirs.inventory, { nodes: [], counts: {} }),
      sidecar: readJson(dirs.sidecar, { nodes: [] }),
    };
  }

  async sync(id) {
    const config = readJson(this.configFile, { subscriptions: [] });
    const sub = config.subscriptions.find((item) => item.id === id);
    if (!sub) throw new Invalid('订阅不存在');
    const dirs = this._dirs(id);
    const result = await this.runSync(sub, dirs);
    writeJson(dirs.inventory, result.inventory);
    writeJson(dirs.sidecar, result.sidecar);
    sub.lastSyncAt = new Date().toISOString();
    writeJson(this.configFile, config);
    return { id, counts: result.inventory.counts ?? {}, exported: (result.sidecar.nodes ?? []).length };
  }

  apply() {
    const config = readJson(this.configFile, { subscriptions: [] });
    const nodes = new Map();
    const skipped = [];
    for (const sub of config.subscriptions) {
      if (sub.enabled === false) { skipped.push(sub.id); continue; }
      const sidecar = readJson(this._dirs(sub.id).sidecar, null);
      if (!sidecar) { skipped.push(sub.id); continue; }
      for (const node of sidecar.nodes ?? []) if (node?.id) nodes.set(node.id, node);
    }
    const generated = path.join(this.dataDir, 'generated-nodes.json');
    writeJson(generated, { nodes: [...nodes.values()] });
    return { path: generated, nodes: nodes.size, skipped };
  }
}

export function createServer(manager) {
  return http.createServer((request, response) => {
    const send = (status, body) => {
      const text = JSON.stringify(body);
      response.writeHead(status, {
        'content-type': 'application/json; charset=utf-8',
        'content-length': Buffer.byteLength(text),
      });
      response.end(text);
    };
    // 管理页与 sidecar 不同端口，需要 CORS；令牌仍必须随 Authorization 头发送，
    // 因此放行来源不等于放行操作。不使用 Cookie。
    response.setHeader('access-control-allow-origin', '*');
    response.setHeader('access-control-allow-headers', 'authorization, content-type');
    response.setHeader('access-control-allow-methods', 'GET, POST, PATCH, DELETE, OPTIONS');
    if (request.method === 'OPTIONS') {
      response.writeHead(204);
      return response.end();
    }
    const url = new URL(request.url ?? '/', 'http://127.0.0.1');
    if (request.method === 'GET' && url.pathname === '/') {
      const page = readFileSync(path.join(HERE, 'index.html'));
      response.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': page.length });
      return response.end(page);
    }
    if (!url.pathname.startsWith('/api/')) return send(404, { ok: false, error: 'not_found' });
    if (request.headers.authorization !== `Bearer ${manager.token}`) {
      return send(401, { ok: false, error: 'unauthorized' });
    }
    if (request.method === 'GET' && url.pathname === '/api/config') {
      return send(200, { ok: true, ...manager.list() });
    }
    if (request.method === 'GET' && url.pathname === '/api/health') {
      const { subscriptions } = manager.list();
      return send(200, {
        ok: true,
        subscriptions: subscriptions.length,
        enabled: subscriptions.filter((sub) => sub.enabled).length,
        synced: subscriptions.filter((sub) => sub.lastSyncAt).length,
      });
    }
    if (request.method === 'POST' && url.pathname === '/api/apply') {
      try { return send(200, { ok: true, ...manager.apply() }); }
      catch (error) { return send(400, { ok: false, error: error.message }); }
    }
    const syncMatch = url.pathname.match(/^\/api\/sync\/([a-z0-9_-]{1,32})$/);
    if (request.method === 'POST' && syncMatch) {
      manager.sync(syncMatch[1])
        .then((result) => send(200, { ok: true, ...result }))
        .catch((error) => send(400, { ok: false, error: error.message }));
      return;
    }
    if (request.method === 'DELETE') {
      try {
        return send(200, { ok: true, removed: manager.remove(url.pathname.split('/').pop()) });
      } catch (error) {
        return send(400, { ok: false, error: error.message });
      }
    }
    let size = 0;
    const chunks = [];
    request.on('data', (chunk) => {
      size += chunk.length;
      if (size > BODY) {
        send(413, { ok: false, error: 'body_too_large' });
        request.destroy();
        return;
      }
      chunks.push(chunk);
    });
    request.on('end', () => {
      if (size > BODY) return;
      let body;
      try { body = JSON.parse(Buffer.concat(chunks).toString('utf8')); }
      catch { return send(400, { ok: false, error: 'invalid_json' }); }
      if (request.method === 'POST' && url.pathname === '/api/subscriptions') {
        try { return send(200, { ok: true, ...manager.add(body) }); }
        catch (error) { return send(400, { ok: false, error: error.message }); }
      }
      const patchMatch = url.pathname.match(/^\/api\/subscriptions\/([a-z0-9_-]{1,32})$/);
      if (request.method === 'PATCH' && patchMatch) {
        try { return send(200, { ok: true, ...manager.patch(patchMatch[1], body) }); }
        catch (error) { return send(400, { ok: false, error: error.message }); }
      }
      return send(404, { ok: false, error: 'not_found' });
    });
  });
}

if (process.argv[1] && import.meta.url === new URL(`file://${process.argv[1]}`).href) {
  const arg = (name, fallback) => {
    const index = process.argv.indexOf(name);
    return index > 0 ? process.argv[index + 1] : fallback;
  };
  const dataDir = arg('--data', path.join(HERE, 'data'));
  const token = readFileSync(arg('--token-file', ''), 'utf8').trim();
  const manager = new Manager({ dataDir, token });
  const port = Number(arg('--port', '18081'));
  const parent = Number(arg('--parent-pid', '0'));
  if (parent > 0) {
    setInterval(() => {
      try { process.kill(parent, 0); } catch { process.exit(0); }
    }, 5000).unref();
  }
  createServer(manager).listen(port, '127.0.0.1', () => {
    console.log(`subscription manager listening on http://127.0.0.1:${port}`);
  });
}