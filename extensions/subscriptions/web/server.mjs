// 独立订阅管理页的后端：只监听 loopback、Bearer token；管理订阅清单、
// 触发 extensions/subscriptions/sync.mjs，并把可用的 http/socks 节点导出给
// route-sidecar（nodesFile）。不修改官方 Server，也不碰官方设置页。
import http from 'node:http';
import tls from 'node:tls';
import { spawnSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { Kernel, normalizeTestTimeout, normalizeTestUrl } from '../kernel.mjs';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const SYNC = path.resolve(HERE, '..', 'sync.mjs');
const ID = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const BODY = 6 * 1024 * 1024;
const MAX_CONTENT = 4 * 1024 * 1024;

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
  // 查询串与片段放行：订阅链接常见 ?token=… 形态；内嵌账号密码仍然拒绝。
  if (url.username || url.password) {
    throw new Invalid('URL 不得内嵌账号密码（去掉 user:pass@ 这一段）');
  }
  return url.toString();
}

function normalizeKeywords(value) {
  const list = Array.isArray(value) ? value : String(value || '').split(/[\s,，]+/);
  return [...new Set(list.map((item) => String(item).trim()).filter(Boolean))].slice(0, 20);
}

export class Manager {
  constructor({ dataDir, token, runSync }) {
    this.dataDir = dataDir;
    this.token = token;
    this.runSync = runSync ?? ((sub, dirs) => this._spawnSync(sub, dirs));
    this.configFile = path.join(dataDir, 'subscriptions.json');
    this.testsFile = path.join(dataDir, 'pool-tests.json');
    this.kernel = new Kernel({ dataDir, getSubscriptions: () => this.configSubs() });
  }

  list() {
    const config = readJson(this.configFile, { subscriptions: [] });
    return {
      subscriptions: config.subscriptions.map((sub) => {
        const inventory = readJson(this._dirs(sub.id).inventory, null);
        const kind = sub.kind === 'file' ? 'file' : 'url';
        const schemes = [...new Set((inventory?.nodes ?? []).map((node) => node.scheme))].sort();
        return {
          id: sub.id,
          name: sub.name || sub.id,
          kind,
          fileName: sub.fileName || null,
          url: kind === 'url' ? sub.url : null,
          allowHosts: sub.allowHosts ?? null,
          enabled: sub.enabled !== false,
          host: kind === 'file' ? '本地文件' : new URL(sub.url).hostname,
          lastSyncAt: sub.lastSyncAt || null,
          lastError: sub.lastError || null,
          counts: inventory?.counts ?? null,
          nodes: Array.isArray(inventory?.nodes) ? inventory.nodes.length : 0,
          schemes,
          exclude: sub.exclude || [],
          listen: sub.listen || [],
          kernelAvailable: this.kernel.availableFor({ ...sub, rawFile: path.join(this._dirs(sub.id).state, 'raw.bin') }).length,
          ports: this.kernel.listenersFor(sub.id).map((item) => ({ name: item.name, port: item.port })),
        };
      }),
    };
  }

  kernelNodes(id) {
    const sub = readJson(this.configFile, { subscriptions: [] }).subscriptions.find((item) => item.id === id);
    if (!sub) throw new Invalid('订阅不存在');
    return {
      nodes: this.kernel.availableFor({ ...sub, rawFile: path.join(this._dirs(id).state, 'raw.bin') }),
    };
  }

  async setListen(id, names) {
    if (typeof id !== 'string' || !ID.test(id)) throw new Invalid('id 不合法');
    if (!Array.isArray(names) || names.some((name) => typeof name !== 'string')) throw new Invalid('names 必须是字符串数组');
    const config = readJson(this.configFile, { subscriptions: [] });
    const sub = config.subscriptions.find((item) => item.id === id);
    if (!sub) throw new Invalid('订阅不存在');
    const available = new Set(this.kernel.availableFor({ ...sub, rawFile: path.join(this._dirs(id).state, 'raw.bin') }).map((item) => item.name));
    sub.listen = [...new Set(names)].filter((name) => available.has(name));
    writeJson(this.configFile, config);
    if (this.kernel.running()) {
      try { await this.kernel.restart(); } catch { /* 状态里记录错误 */ }
    }
    return { id, listen: sub.listen, status: this.kernel.status() };
  }

  nodes(id) {
    if (typeof id !== 'string' || !ID.test(id)) throw new Invalid('id 不合法');
    const inventory = readJson(this._dirs(id).inventory, null);
    if (!inventory) throw new Invalid('该订阅还没有同步过');
    return {
      nodes: (inventory.nodes ?? []).slice(0, 1000).map((node) => ({
        scheme: node.scheme, host: node.host, port: node.port,
        name: node.name, credentialSha256: node.credentialSha256,
      })),
      counts: inventory.counts ?? {},
      skippedLines: inventory.skippedLines ?? [],
    };
  }

  add(body) {
    if (!body || typeof body.id !== 'string' || !ID.test(body.id)) {
      throw new Invalid('id 只允许小写字母、数字、_、-，最长 32');
    }
    const config = readJson(this.configFile, { subscriptions: [] });
    const index = config.subscriptions.findIndex((item) => item.id === body.id);
    const previous = index >= 0 ? config.subscriptions[index] : {};
    const name = typeof body.name === 'string' && body.name.trim() ? body.name.trim().slice(0, 64) : (previous.name || body.id);
    const file = this._content(body);
    const entry = {
      id: body.id,
      name,
      enabled: body.enabled !== false,
      exclude: normalizeKeywords(body.excludeKeywords),
      lastSyncAt: file ? null : (previous.lastSyncAt || null),
      lastError: null,
    };
    if (file) {
      entry.kind = 'file';
      entry.fileName = file.fileName;
      this._writeContent(body.id, file.buffer);
    } else {
      if (typeof body.url !== 'string') throw new Invalid('缺少 url');
      const url = checkUrl(body.url);
      if (!Array.isArray(body.allowHosts) || body.allowHosts.length === 0
        || body.allowHosts.some((host) => typeof host !== 'string' || !host || host.length > 253)) {
        throw new Invalid('allowHosts 必须是非空主机名数组');
      }
      entry.kind = 'url';
      entry.url = url;
      entry.allowHosts = body.allowHosts;
    }
    if (index >= 0) config.subscriptions[index] = entry; else config.subscriptions.push(entry);
    writeJson(this.configFile, config);
    return { id: entry.id, kind: entry.kind };
  }

  configSubs() {
    const config = readJson(this.configFile, { subscriptions: [] });
    return config.subscriptions.map((sub) => ({
      ...sub,
      rawFile: path.join(this._dirs(sub.id).state, 'raw.bin'),
    }));
  }

  _content(body) {
    if (typeof body.contentBase64 !== 'string' || !body.contentBase64) return null;
    const buffer = Buffer.from(body.contentBase64, 'base64');
    if (!buffer.length) throw new Invalid('本地文件内容为空');
    if (buffer.length > MAX_CONTENT) throw new Invalid('本地文件超过 4 MiB');
    const fileName = typeof body.fileName === 'string' && body.fileName.trim()
      ? body.fileName.trim().replace(/[\\/]/g, '_').slice(0, 120) : 'subscription.yaml';
    return { buffer, fileName };
  }

  _contentPath(id) {
    return path.join(this._dirs(id).state, 'content.bin');
  }

  _writeContent(id, buffer) {
    mkdirSync(this._dirs(id).state, { recursive: true });
    writeFileSync(this._contentPath(id), buffer, { mode: 0o600 });
    if (process.platform !== 'win32') chmodSync(this._contentPath(id), 0o600);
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
    if (body.excludeKeywords !== undefined) sub.exclude = normalizeKeywords(body.excludeKeywords);
    const file = this._content(body);
    if (file) {
      this._writeContent(sub.id, file.buffer);
      sub.kind = 'file';
      sub.fileName = file.fileName;
      delete sub.url;
      delete sub.allowHosts;
      sub.lastSyncAt = null;
      sub.lastError = null;
    } else if (body.url !== undefined) {
      const url = checkUrl(body.url);
      if (url !== sub.url || sub.kind === 'file') { sub.lastSyncAt = null; sub.lastError = null; }
      sub.kind = 'url';
      sub.url = url;
      delete sub.fileName;
      if (body.allowHosts !== undefined) {
        if (!Array.isArray(body.allowHosts) || body.allowHosts.length === 0
          || body.allowHosts.some((host) => typeof host !== 'string' || !host || host.length > 253)) {
          throw new Invalid('allowHosts 必须是非空主机名数组');
        }
        sub.allowHosts = body.allowHosts;
      }
    } else if (body.allowHosts !== undefined) {
      if (!Array.isArray(body.allowHosts) || body.allowHosts.length === 0
        || body.allowHosts.some((host) => typeof host !== 'string' || !host || host.length > 253)) {
        throw new Invalid('allowHosts 必须是非空主机名数组');
      }
      sub.allowHosts = body.allowHosts;
    }
    writeJson(this.configFile, config);
    return { id: sub.id, kind: sub.kind || 'url' };
  }

  remove(id) {
    if (typeof id !== 'string' || !ID.test(id)) throw new Invalid('id 不合法');
    const config = readJson(this.configFile, { subscriptions: [] });
    const next = config.subscriptions.filter((item) => item.id !== id);
    if (next.length === config.subscriptions.length) return false;
    writeJson(this.configFile, { subscriptions: next });
    rmSync(this._dirs(id).state, { recursive: true, force: true });
    const tests = readJson(this.testsFile, {});
    let cleaned = false;
    for (const key of Object.keys(tests)) {
      if (key.startsWith(`${id}::`)) { delete tests[key]; cleaned = true; }
    }
    if (cleaned) writeJson(this.testsFile, tests);
    return true;
  }

  _dirs(id) {
    const state = path.join(this.dataDir, 'state', id);
    return { state, inventory: path.join(state, 'nodes.json'), sidecar: path.join(state, 'sidecar.json') };
  }

  _spawnSync(sub, dirs) {
    mkdirSync(dirs.state, { recursive: true });
    const stateFile = path.join(dirs.state, 'state.json');
    const isFile = sub.kind === 'file';
    if (!isFile) writeJson(stateFile, { url: sub.url, allowHosts: sub.allowHosts });
    // 同步器是 Node 实现，直接复用当前可执行文件，目标机不再需要 Python。
    const args = isFile
      ? [SYNC, 'parse', '--in', this._contentPath(sub.id), '--out', dirs.state,
        '--emit-sidecar', dirs.sidecar, '--group', sub.id, '--raw-out', path.join(dirs.state, 'raw.bin')]
      : [SYNC, 'fetch', '--state', stateFile, '--out', dirs.state,
        '--emit-sidecar', dirs.sidecar, '--group', sub.id, '--raw-out', path.join(dirs.state, 'raw.bin')];
    if (!isFile) {
      // add() 已把 http 限制在回环地址；这里补上显式本地开关。
      const local = ['127.0.0.1', '::1', 'localhost'].includes(new URL(sub.url).hostname);
      if (local) args.push('--allow-local-http');
    }
    const result = spawnSync(process.execPath, args, { encoding: 'utf8', timeout: 120_000 });
    if (result.status !== 0) {
      const detail = String(result.stderr || '').trim().split(String.fromCharCode(10)).filter(Boolean).pop();
      throw new Error(detail ? `同步失败：${detail}` : `同步失败：sync.mjs 退出码 ${result.status}`);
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
    try {
      const result = await this.runSync(sub, dirs);
      writeJson(dirs.inventory, result.inventory);
      writeJson(dirs.sidecar, result.sidecar);
      sub.lastSyncAt = new Date().toISOString();
      delete sub.lastError;
      writeJson(this.configFile, config);
      return { id, kind: sub.kind || 'url', counts: result.inventory.counts ?? {}, exported: (result.sidecar.nodes ?? []).length };
    } catch (error) {
      sub.lastError = String(error.message || error).slice(0, 300);
      writeJson(this.configFile, config);
      throw error;
    }
  }

  async prepareKernel() {
    const config = readJson(this.configFile, { subscriptions: [] });
    for (const sub of config.subscriptions) {
      if (sub.enabled === false) continue;
      const raw = this._dirs(sub.id).state + '/raw.bin';
      if (!existsSync(raw)) {
        try { await this.sync(sub.id); } catch { /* 错误已记录，内核启动时会给出具体原因 */ }
      }
    }
  }

  async autoRefresh() {
    const config = readJson(this.configFile, { subscriptions: [] });
    let changed = false;
    for (const sub of config.subscriptions) {
      if (sub.enabled === false || sub.kind === 'file') continue;
      const last = sub.lastSyncAt ? Date.parse(sub.lastSyncAt) : 0;
      if (Date.now() - last < 24 * 60 * 60 * 1000) continue;
      try { await this.sync(sub.id); changed = true; }
      catch { /* 下一轮再试，错误已记录 */ }
    }
    if (changed && this.kernel.running()) {
      try { await this.kernel.restart(); } catch { /* 状态里有错误 */ }
    }
    return changed;
  }


  _readTests() {
    if (!this.testsFile) return {};
    const raw = readJson(this.testsFile, {});
    return raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
  }

  _recordTest(subId, name, result) {
    const entry = {
      ok: !!result?.ok,
      ms: Number.isFinite(result?.ms) && result.ms >= 0 ? Math.round(result.ms) : 0,
      at: Date.now(),
      ...(result?.ok ? {} : { error: String(result?.error || '测速失败') }),
    };
    if (this.testsFile) {
      const tests = this._readTests();
      tests[`${subId}::${name}`] = entry;
      writeJson(this.testsFile, tests);
    }
    return entry;
  }

  pool() {
    const config = readJson(this.configFile, { subscriptions: [] });
    const tests = this._readTests();
    const rows = [];
    for (const sub of config.subscriptions) {
      const available = this.kernel.availableFor({ ...sub, rawFile: path.join(this._dirs(sub.id).state, 'raw.bin') });
      for (const item of available) {
        rows.push({
          subId: sub.id,
          subName: sub.name || sub.id,
          subEnabled: sub.enabled !== false,
          name: item.name,
          enabled: item.enabled !== false,
          listening: !!item.listening,
          selected: !!item.listening,
          port: item.port ?? null,
          lastTest: tests[`${sub.id}::${item.name}`] || null,
        });
      }
    }
    return { rows };
  }

  async setNodeEnabled(subId, name, enabled) {
    if (typeof subId !== 'string' || !ID.test(subId) || typeof name !== 'string' || !name.trim()) {
      throw new Invalid('缺少有效的订阅或节点名');
    }
    const config = readJson(this.configFile, { subscriptions: [] });
    const sub = config.subscriptions.find((item) => item.id === subId);
    if (!sub) throw new Invalid('订阅不存在');
    const disabled = new Set(sub.disabled || []);
    const listen = new Set(sub.listen || []);
    let listenChanged = false;
    if (enabled) {
      disabled.delete(name);
    } else {
      disabled.add(name);
      if (listen.delete(name)) listenChanged = true;
    }
    sub.disabled = [...disabled];
    sub.listen = [...listen];
    writeJson(this.configFile, config);
    if (listenChanged && this.kernel.running()) {
      try { await this.kernel.restart(); } catch { /* 状态里记录错误 */ }
    }
    return { pool: this.pool(), kernel: this.kernel.status() };
  }

  async setNodeListen(subId, name, listening) {
    if (typeof subId !== 'string' || !ID.test(subId) || typeof name !== 'string' || !name.trim()) {
      throw new Invalid('缺少有效的订阅或节点名');
    }
    const config = readJson(this.configFile, { subscriptions: [] });
    const sub = config.subscriptions.find((item) => item.id === subId);
    if (!sub) throw new Invalid('订阅不存在');
    const listen = new Set(sub.listen || []);
    const disabled = new Set(sub.disabled || []);
    if (listening) {
      listen.add(name);
      disabled.delete(name);
    } else {
      listen.delete(name);
    }
    sub.listen = [...listen];
    sub.disabled = [...disabled];
    writeJson(this.configFile, config);
    if (listening) {
      if (this.kernel.running()) {
        try { await this.kernel.restart(); } catch { /* 状态里记录错误 */ }
      } else if (this.kernel.installed()) {
        try { await this.prepareKernel(); await this.kernel.start(); } catch { /* 状态里记录错误 */ }
      }
    } else if (this.kernel.running()) {
      try { await this.kernel.restart(); } catch { /* 状态里记录错误 */ }
    }
    const port = this.kernel.listenersFor(subId).find((item) => item.name === name)?.port ?? null;
    return { pool: this.pool(), kernel: this.kernel.status(), port };
  }

  async ensureListen(subId, name) {
    if (typeof subId !== 'string' || !ID.test(subId) || typeof name !== 'string' || !name.trim()) {
      throw new Invalid('缺少有效的订阅或节点名');
    }
    const config = readJson(this.configFile, { subscriptions: [] });
    const sub = config.subscriptions.find((item) => item.id === subId);
    if (!sub) throw new Invalid('订阅不存在');
    if (sub.enabled === false) throw new Invalid('所属订阅已禁用，请先在订阅管理中启用');
    const existingPort = this.kernel.running()
      ? (this.kernel.listenersFor(subId).find((item) => item.name === name)?.port ?? null)
      : null;
    const disabled = new Set(sub.disabled || []);
    const listen = new Set(sub.listen || []);
    if (existingPort && listen.has(name) && !disabled.has(name)) {
      return { alreadyListening: true, port: existingPort, pool: this.pool(), kernel: this.kernel.status() };
    }
    if (!this.kernel.installed()) throw new Invalid('内核未安装，无法开启节点监听，请先在代理池下载内核');
    disabled.delete(name);
    listen.add(name);
    sub.disabled = [...disabled];
    sub.listen = [...listen];
    writeJson(this.configFile, config);
    await this.prepareKernel();
    if (this.kernel.running()) await this.kernel.restart();
    else await this.kernel.start();
    const port = this.kernel.listenersFor(subId).find((item) => item.name === name)?.port ?? null;
    if (!port) throw new Error('未能为该节点分配监听端口，请检查内核状态或端口区间');
    return { alreadyListening: false, port, pool: this.pool(), kernel: this.kernel.status() };
  }

  async toggleNode(subId, name, enabled) {
    return this.setNodeListen(subId, name, enabled);
  }

  async testNode(subId, name, options) {
    if (typeof subId !== 'string' || !ID.test(subId) || typeof name !== 'string' || !name.trim()) throw new Invalid('缺少有效的订阅或节点名');
    const result = await this.kernel.testByName(subId, name, options);
    if (options?.signal?.aborted) return result;
    const saved = this._recordTest(subId, name, result);
    return { ...result, at: saved.at };
  }

  async batchAction(items, action) {
    const config = readJson(this.configFile, { subscriptions: [] });
    const bySub = new Map();
    for (const item of items) {
      if (!item?.subId || !item?.name) continue;
      if (!bySub.has(item.subId)) bySub.set(item.subId, new Set());
      bySub.get(item.subId).add(item.name);
    }
    let listenChanged = false;
    for (const [subId, names] of bySub) {
      const sub = config.subscriptions.find((entry) => entry.id === subId);
      if (!sub) continue;
      const disabled = new Set(sub.disabled || []);
      const listen = new Set(sub.listen || []);
      for (const name of names) {
        if (action === 'enable') {
          disabled.delete(name);
        } else if (action === 'disable') {
          disabled.add(name);
          if (listen.delete(name)) listenChanged = true;
        } else if (action === 'listen') {
          disabled.delete(name);
          if (!listen.has(name)) { listen.add(name); listenChanged = true; }
        } else if (action === 'unlisten') {
          if (listen.delete(name)) listenChanged = true;
        }
      }
      sub.disabled = [...disabled];
      sub.listen = [...listen];
    }
    writeJson(this.configFile, config);
    if (action === 'listen' && !this.kernel.running() && this.kernel.installed()) {
      try { await this.prepareKernel(); await this.kernel.start(); } catch { /* 状态记录错误 */ }
    } else if (listenChanged && this.kernel.running()) {
      try { await this.kernel.restart(); } catch { /* 状态记录错误 */ }
    }
    return { pool: this.pool(), kernel: this.kernel.status() };
  }

  async batchToggle(items, enabled) {
    return this.batchAction(items, enabled ? 'enable' : 'disable');
  }

  // 旧客户端仍收一次 JSON；新页面使用 /pool/test，谁先完成就先显示谁。
  async batchTest(items, { signal } = {}) {
    const unique = new Map();
    for (const item of items) {
      if (typeof item?.subId !== 'string' || !ID.test(item.subId) || typeof item?.name !== 'string' || !item.name.trim()) throw new Invalid('批次包含无效节点');
      unique.set(`${item.subId}::${item.name}`, item);
    }
    const entries = [...unique];
    const results = {};
    let next = 0;
    const worker = async () => {
      while (next < entries.length && !signal?.aborted) {
        const [key, { subId, name }] = entries[next++];
        try { results[key] = await this.testNode(subId, name, { signal }); }
        catch (error) { results[key] = { ok: false, ms: 0, error: error.message }; }
      }
    };
    await Promise.all(Array.from({ length: Math.min(4, entries.length) }, worker));
    return { results };
  }

  _probeProxy(port) {
    const settings = typeof this.kernel?.settings === 'function' ? this.kernel.settings() : {};
    const target = new URL(normalizeTestUrl(settings.testUrl));
    const timeoutMs = normalizeTestTimeout(settings.testTimeoutMs);
    const started = Date.now();
    if (target.protocol === 'http:') {
      return new Promise((resolve) => {
        const request = http.request({
          host: '127.0.0.1', port, method: 'GET',
          path: `${target.protocol}//${target.host}${target.pathname}${target.search}`,
          headers: { host: target.host }, timeout: timeoutMs,
        }, (response) => {
          response.resume();
          resolve({ ok: response.statusCode >= 200 && response.statusCode < 400, ms: Date.now() - started, status: response.statusCode });
        });
        request.on('timeout', () => { request.destroy(); resolve({ ok: false, ms: Date.now() - started, error: 'timeout' }); });
        request.on('error', (error) => resolve({ ok: false, ms: Date.now() - started, error: error.message }));
        request.end();
      });
    }
    return new Promise((resolve) => {
      let finished = false;
      let timer = null;
      let request = null;
      let socket = null;
      const finish = (value) => {
        if (finished) return;
        finished = true;
        if (timer) clearTimeout(timer);
        try { request?.destroy(); } catch { /* ignore */ }
        try { socket?.destroy(); } catch { /* ignore */ }
        resolve(value);
      };
      const fail = (error, status) => finish({
        ok: false, ms: Date.now() - started, ...(status === undefined ? {} : { status }), error,
      });
      timer = setTimeout(() => fail('timeout'), timeoutMs);
      const hostForHeader = target.port ? target.host : target.hostname;
      const authority = `${target.hostname.includes(':') ? `[${target.hostname}]` : target.hostname}:${target.port || 443}`;
      request = http.request({ host: '127.0.0.1', port, method: 'CONNECT', path: authority, headers: { host: authority }, timeout: timeoutMs });
      request.on('timeout', () => fail('timeout'));
      request.on('error', (error) => fail(error.message));
      request.on('connect', (response, tunnel) => {
        if (response.statusCode !== 200) {
          response.resume?.();
          fail(`CONNECT ${response.statusCode}`, response.statusCode);
          return;
        }
        const options = { socket: tunnel, ALPNProtocols: ['http/1.1'] };
        if (!/^[\d.]+$/.test(target.hostname) && !target.hostname.includes(':')) options.servername = target.hostname;
        const secured = tls.connect(options);
        socket = secured;
        secured.once('secureConnect', () => {
          secured.write(`GET ${target.pathname || '/'}${target.search} HTTP/1.1\r\nHost: ${hostForHeader}\r\nUser-Agent: agent2api-probe\r\nConnection: close\r\n\r\n`);
        });
        let buffer = '';
        secured.on('data', (chunk) => {
          buffer += chunk.toString('latin1');
          const lineEnd = buffer.indexOf('\r\n');
          if (lineEnd >= 0) {
            const match = /^HTTP\/\d(?:\.\d)?\s+(\d{3})/.exec(buffer.slice(0, lineEnd));
            if (!match) { fail('invalid_response'); return; }
            const status = Number(match[1]);
            finish({ ok: status >= 200 && status < 400, ms: Date.now() - started, status });
          } else if (buffer.length > 4096) {
            fail('invalid_response');
          }
        });
        secured.on('error', (error) => fail(error.message));
        secured.on('close', () => { if (!finished) fail('connection_closed'); });
      });
      request.end();
    });
  }

  async testListeners(id) {
    if (!this.kernel.running()) throw new Invalid('内核未运行，请先启动内核并启用节点');
    const listeners = this.kernel.listenersFor(id);
    if (!listeners.length) throw new Invalid('该订阅没有监听节点，请先在“监听”里勾选');
    const results = [];
    for (const item of listeners) results.push({ name: item.name, port: item.port, ...(await this._probeProxy(item.port)) });
    return { results };
  }

  async syncAll() {
    const config = readJson(this.configFile, { subscriptions: [] });
    const results = [];
    for (const sub of config.subscriptions) {
      if (sub.enabled === false) continue;
      try { results.push({ ok: true, ...(await this.sync(sub.id)) }); }
      catch (error) { results.push({ id: sub.id, ok: false, error: error.message }); }
    }
    return results;
  }

  apply() {
    const config = readJson(this.configFile, { subscriptions: [] });
    const nodes = new Map();
    const skipped = [];
    for (const sub of config.subscriptions) {
      if (sub.enabled === false) { skipped.push(sub.id); continue; }
      const kernelNodes = this.kernel.listenersFor(sub.id).map((item) => ({
        id: `kernel-${sub.id}-${item.port}`, protocol: 'http', host: '127.0.0.1',
        port: item.port, tier: 'cold', group: sub.id, username: '', password: '', ready: true,
      }));
      if (kernelNodes.length) {
        for (const node of kernelNodes) nodes.set(node.id, node);
        continue;
      }
      const sidecar = readJson(this._dirs(sub.id).sidecar, null);
      if (!sidecar) { skipped.push(sub.id); continue; }
      const exclude = sub.exclude || [];
      for (const node of sidecar.nodes ?? []) {
        if (!node?.id) continue;
        if (exclude.some((word) => String(node.name || '').includes(word))) continue;
        nodes.set(node.id, node);
      }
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
        version: 2,
        features: ['file', 'nodes', 'syncAll', 'lastError', 'listen', 'kernel', 'poolNodeDelay', 'poolPersistTest', 'poolListenColumn'],
        subscriptions: subscriptions.length,
        enabled: subscriptions.filter((sub) => sub.enabled).length,
        synced: subscriptions.filter((sub) => sub.lastSyncAt).length,
      });
    }
    if (request.method === 'POST' && url.pathname === '/api/apply') {
      try { return send(200, { ok: true, ...manager.apply() }); }
      catch (error) { return send(400, { ok: false, error: error.message }); }
    }
    if (request.method === 'GET' && url.pathname === '/api/kernel') {
      return send(200, { ok: true, ...manager.kernel.status() });
    }
    if (request.method === 'GET' && url.pathname === '/api/kernel/settings') {
      return send(200, { ok: true, ...manager.kernel.settings() });
    }
    const kernelAction = url.pathname.match(/^\/api\/kernel\/(start|stop|restart|remove|download)$/);
    if (request.method === 'POST' && kernelAction && kernelAction[1] !== 'download') {
      const action = kernelAction[1];
      let work;
      if (action === 'start') work = manager.prepareKernel().then(() => manager.kernel.start());
      else if (action === 'stop') work = Promise.resolve(manager.kernel.stop());
      else if (action === 'restart') work = manager.prepareKernel().then(() => manager.kernel.restart());
      else work = Promise.resolve(manager.kernel.remove());
      work.then((result) => send(200, { ok: true, ...(result && result.listeners ? result : manager.kernel.status()) }))
        .catch((error) => send(500, { ok: false, error: error.message }));
      return;
    }
    if (request.method === 'GET' && url.pathname === '/api/pool') {
      return send(200, { ok: true, ...manager.pool() });
    }
    const testMatch = url.pathname.match(/^\/api\/subscriptions\/([a-z0-9_-]{1,32})\/test$/);
    if (request.method === 'POST' && testMatch) {
      manager.testListeners(testMatch[1])
        .then((result) => send(200, { ok: true, ...result }))
        .catch((error) => send(400, { ok: false, error: error.message }));
      return;
    }
    const kernelNodesMatch = url.pathname.match(/^\/api\/subscriptions\/([a-z0-9_-]{1,32})\/kernel-nodes$/);
    if (request.method === 'GET' && kernelNodesMatch) {
      try { return send(200, { ok: true, ...manager.kernelNodes(kernelNodesMatch[1]) }); }
      catch (error) { return send(400, { ok: false, error: error.message }); }
    }
    const listenMatch = url.pathname.match(/^\/api\/subscriptions\/([a-z0-9_-]{1,32})\/listen$/);
    if (request.method === 'POST' && listenMatch) {
      // body 在下面的统一解析器里读取
    }
    const nodesMatch = url.pathname.match(/^\/api\/subscriptions\/([a-z0-9_-]{1,32})\/nodes$/);
    if (request.method === 'GET' && nodesMatch) {
      try { return send(200, { ok: true, ...manager.nodes(nodesMatch[1]) }); }
      catch (error) { return send(400, { ok: false, error: error.message }); }
    }
    if (request.method === 'POST' && url.pathname === '/api/sync') {
      manager.syncAll()
        .then((results) => send(200, { ok: true, results }))
        .catch((error) => send(400, { ok: false, error: error.message }));
      return;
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
      if (request.method === 'POST' && url.pathname === '/api/kernel/settings') {
        try { return send(200, { ok: true, ...manager.kernel.saveSettings(body) }); }
        catch (error) { return send(400, { ok: false, error: error.message }); }
      }
      if (request.method === 'POST' && url.pathname === '/api/kernel/download') {
        manager.kernel.download(body?.url)
          .then(async (result) => {
            try { await manager.prepareKernel(); await manager.kernel.start(); } catch { /* 安装成功但启动失败时由状态显示原因 */ }
            send(200, { ok: true, ...result, kernel: manager.kernel.status() });
          })
          .catch((error) => send(400, { ok: false, error: error.message }));
        return;
      }
      if (request.method === 'POST' && url.pathname === '/api/pool/enable') {
        manager.setNodeEnabled(body?.subId, body?.name, body?.enabled !== false)
          .then((result) => send(200, { ok: true, ...result }))
          .catch((error) => send(400, { ok: false, error: error.message }));
        return;
      }
      if (request.method === 'POST' && url.pathname === '/api/pool/listen') {
        manager.setNodeListen(body?.subId, body?.name, body?.listening !== false)
          .then((result) => send(200, { ok: true, ...result }))
          .catch((error) => send(400, { ok: false, error: error.message }));
        return;
      }
      if (request.method === 'POST' && url.pathname === '/api/pool/ensure-listen') {
        manager.ensureListen(body?.subId, body?.name)
          .then((result) => send(200, { ok: true, ...result }))
          .catch((error) => send(400, { ok: false, error: error.message }));
        return;
      }
      if (request.method === 'POST' && url.pathname === '/api/pool/toggle') {
        manager.toggleNode(body?.subId, body?.name, body?.enabled !== false)
          .then((result) => send(200, { ok: true, ...result }))
          .catch((error) => send(400, { ok: false, error: error.message }));
        return;
      }
      if (request.method === 'POST' && (url.pathname === '/api/pool/test' || url.pathname === '/api/pool/batch')) {
        if (url.pathname.endsWith('/batch') && body?.action !== 'test') {
          if (!['enable', 'disable', 'listen', 'unlisten'].includes(body?.action) || !Array.isArray(body.items)) return send(400, { ok: false, error: '批量操作参数无效' });
          manager.batchAction(body.items, body.action).then((result) => send(200, { ok: true, ...result }))
            .catch((error) => send(400, { ok: false, error: error.message }));
          return;
        }
        const batch = url.pathname.endsWith('/batch');
        if (batch && (!Array.isArray(body.items) || body.items.length > 1000)) return send(400, { ok: false, error: '请提供最多 1000 个测速节点' });
        const abort = new AbortController();
        const closed = () => { if (!response.writableEnded) abort.abort(); };
        response.once('close', closed);
        const work = batch ? manager.batchTest(body.items, { signal: abort.signal })
          : manager.testNode(body?.subId, body?.name, { signal: abort.signal });
        work.then((result) => { if (!abort.signal.aborted) send(200, { ok: true, ...result }); })
          .catch((error) => { if (!abort.signal.aborted) send(400, { ok: false, error: error.message }); })
          .finally(() => response.off('close', closed));
        return;
      }
      const listenMatch = url.pathname.match(/^\/api\/subscriptions\/([a-z0-9_-]{1,32})\/listen$/);
      if (request.method === 'POST' && listenMatch) {
        manager.setListen(listenMatch[1], body?.names || [])
          .then((result) => send(200, { ok: true, ...result }))
          .catch((error) => send(400, { ok: false, error: error.message }));
        return;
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
    // 在线订阅每 24 小时自动更新一次；本地文件不刷新。
    const timer = setInterval(() => { manager.autoRefresh().catch(() => {}); }, 10 * 60 * 1000);
    timer.unref();
    manager.autoRefresh().catch(() => {});
    // 已安装内核时自动运行；没有可交给内核的订阅时保持停止状态并记录原因。
    if (manager.kernel.installed() && manager.configSubs().some((sub) => sub.enabled !== false)) {
      manager.prepareKernel().then(() => manager.kernel.start()).catch(() => {});
    }
  });
}