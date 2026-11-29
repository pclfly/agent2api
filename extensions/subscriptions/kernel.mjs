// 代理内核监管：把订阅里的节点转成本机 mixed 监听端口，供 route-sidecar 使用。
// 只依赖 Node 内置模块；内核二进制由用户下载或指定路径。
import { spawn, spawnSync } from 'node:child_process';
import { createWriteStream, openSync, closeSync, existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync, chmodSync } from 'node:fs';
import { connect } from 'node:net';
import { get as httpGet } from 'node:http';
import { get as httpsGet } from 'node:https';
import { dirname, join } from 'node:path';

const DEFAULT_BASE = 19100;
const DEFAULT_END = 19200;
const DOWNLOAD_LIMIT = 200 * 1024 * 1024;

function readJson(file, fallback) {
  try { return JSON.parse(readFileSync(file, 'utf8')); } catch { return fallback; }
}

function writeJson(file, value, mode = 0o600) {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, JSON.stringify(value, null, 2) + '\n', { mode });
  if (process.platform !== 'win32') chmodSync(file, mode);
}

function proxiesBlock(text) {
  const lines = text.split(/\r?\n/);
  const start = lines.findIndex((line) => /^proxies:\s*$/.test(line));
  if (start < 0) return null;
  let end = lines.length;
  for (let i = start + 1; i < lines.length; i += 1) {
    if (lines[i] && !/^\s/.test(lines[i]) && !lines[i].startsWith('-')) { end = i; break; }
  }
  return lines.slice(start, end);
}

function proxyNames(block) {
  const names = [];
  let current = null;
  const flush = () => {
    if (current && !names.includes(current)) names.push(current);
    current = null;
  };
  for (const line of block.slice(1)) {
    if (/^\s*-\s/.test(line)) {
      flush();
      const flow = line.match(/\{.*name:\s*("[^"]*"|'[^']*'|[^,}]+)/);
      if (flow) {
        current = flow[1].trim().replace(/^["']|["']$/g, '');
      } else {
        const match = line.match(/^\s*-\s*name:\s*(.+?)\s*$/);
        if (match) current = match[1].trim().replace(/^["']|["']$/g, '');
      }
    } else if (current === null) {
      const match = line.match(/^\s*name:\s*(.+?)\s*$/);
      if (match) current = match[1].trim().replace(/^["']|["']$/g, '');
    }
  }
  flush();
  return names;
}

function escapeRegex(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function probe(port, timeout = 300) {
  return new Promise((resolve) => {
    const socket = connect({ host: '127.0.0.1', port });
    const done = (value) => { socket.destroy(); resolve(value); };
    socket.setTimeout(timeout);
    socket.once('connect', () => done(true));
    socket.once('timeout', () => done(false));
    socket.once('error', () => done(false));
  });
}

export class Kernel {
  constructor({ dataDir, getSubscriptions, settings }) {
    this.dir = join(dataDir, 'kernel');
    this.settingsFile = join(this.dir, 'settings.json');
    this.stateFile = join(this.dir, 'state.json');
    this.portsFile = join(this.dir, 'ports.json');
    this.configFile = join(this.dir, 'config.yaml');
    this.logFile = join(this.dir, 'kernel.log');
    this.binName = process.platform === 'win32' ? 'mihomo.exe' : 'mihomo';
    this.getSubscriptions = getSubscriptions;
    this.defaults = { portBase: DEFAULT_BASE, portEnd: DEFAULT_END, path: '', downloadUrl: '', proxy: '' };
    if (settings) Object.assign(this.defaults, settings);
    this.child = null;
    this.error = '';
    this.downloading = false;
    this.progress = null;
    this.versionCache = '';
    process.once('exit', () => { try { this.stop(); } catch { /* ignore */ } });
  }

  settings() {
    return { ...this.defaults, ...readJson(this.settingsFile, {}) };
  }

  saveSettings(patch) {
    const current = this.settings();
    const next = { ...current };
    if (patch.portBase !== undefined) next.portBase = Number(patch.portBase);
    if (patch.portEnd !== undefined) next.portEnd = Number(patch.portEnd);
    if (patch.path !== undefined) next.path = String(patch.path || '');
    if (patch.downloadUrl !== undefined) next.downloadUrl = String(patch.downloadUrl || '');
    if (patch.proxy !== undefined) next.proxy = String(patch.proxy || '');
    if (!Number.isInteger(next.portBase) || !Number.isInteger(next.portEnd)
      || next.portBase < 1024 || next.portEnd > 65535 || next.portBase >= next.portEnd) {
      throw new Error('端口区间无效：需 1024-65535 且起始小于结束');
    }
    writeJson(this.settingsFile, next);
    return next;
  }

  binary() {
    const custom = this.settings().path;
    return custom || join(this.dir, 'bin', this.binName);
  }

  installed() {
    try { return statSync(this.binary()).isFile(); } catch { return false; }
  }

  running() {
    return !!this.child && this.child.exitCode === null;
  }

  version() {
    if (this.versionCache) return this.versionCache;
    if (!this.installed()) return '';
    try {
      const result = spawnSync(this.binary(), ['-v'], { encoding: 'utf8', timeout: 3000, windowsHide: true });
      const match = String(result.stdout || '').match(/v\d+\.\d+\.\d+/);
      this.versionCache = match ? match[0] : '';
    } catch { this.versionCache = ''; }
    return this.versionCache;
  }

  status() {
    const settings = this.settings();
    const state = readJson(this.stateFile, {});
    return {
      installed: this.installed(),
      running: this.running(),
      pid: this.child?.pid ?? null,
      version: this.version() || state.version || '',
      error: this.error || state.error || '',
      listeners: this.running() ? (state.listeners || []) : [],
      listenerCount: this.running() ? (state.listeners || []).length : 0,
      downloading: this.downloading,
      progress: this.progress,
      portBase: settings.portBase,
      portEnd: settings.portEnd,
      path: this.binary(),
      downloadUrl: settings.downloadUrl,
    };
  }

  async download(url) {
    const target = url || this.settings().downloadUrl;
    if (!target) throw new Error('缺少内核下载地址');
    if (this.downloading) throw new Error('内核正在下载');
    const file = this.binary();
    mkdirSync(dirname(file), { recursive: true });
    const part = file + '.part';
    this.downloading = true;
    this.progress = { received: 0, total: 0 };
    this.error = '';
    try {
      await this._downloadTo(target, part);
      if (statSync(part).size > DOWNLOAD_LIMIT) throw new Error('内核文件超过 200 MiB');
      rmSync(file, { force: true });
      writeFileSync(file, readFileSync(part));
      rmSync(part, { force: true });
      if (process.platform !== 'win32') chmodSync(file, 0o755);
      return { path: file, bytes: statSync(file).size };
    } catch (error) {
      this.error = String(error.message || error);
      rmSync(part, { force: true });
      throw error;
    } finally {
      this.downloading = false;
      this.progress = null;
    }
  }

  _downloadTo(url, part, redirects = 0) {
    return new Promise((resolve, reject) => {
      if (redirects > 3) { reject(new Error('下载重定向次数过多')); return; }
      const getter = url.startsWith('https:') ? httpsGet : httpGet;
      const request = getter(url, { timeout: 20_000 }, (response) => {
        if ([301, 302, 307, 308].includes(response.statusCode)) {
          response.resume();
          const next = new URL(response.headers.location || '', url).toString();
          this._downloadTo(next, part, redirects + 1).then(resolve, reject);
          return;
        }
        if (response.statusCode !== 200) {
          response.resume();
          reject(new Error(`下载失败：HTTP ${response.statusCode}`));
          return;
        }
        const total = Number(response.headers['content-length'] || 0);
        const out = createWriteStream(part);
        let received = 0;
        response.on('data', (chunk) => {
          received += chunk.length;
          if (received > DOWNLOAD_LIMIT) {
            request.destroy();
            out.destroy();
            reject(new Error('内核文件超过 200 MiB'));
            return;
          }
          this.progress = { received, total };
        });
        response.pipe(out);
        out.on('finish', () => out.close(() => resolve()));
        out.on('error', reject);
        response.on('error', reject);
      });
      request.on('timeout', () => { request.destroy(new Error('下载超时')); });
      request.on('error', reject);
    });
  }

  _providers(subs) {
    const providerDir = join(this.dir, 'providers');
    mkdirSync(providerDir, { recursive: true });
    const providers = [];
    for (const sub of subs) {
      if (sub.enabled === false) continue;
      const rawFile = sub.rawFile;
      if (!rawFile || !existsSync(rawFile)) continue;
      const text = readFileSync(rawFile, 'utf8');
      const block = proxiesBlock(text);
      if (!block) continue;
      const exclude = sub.exclude || [];
      const names = proxyNames(block).filter((name) => !exclude.some((word) => name.includes(word)));
      if (!names.length) continue;
      const file = join(providerDir, `p_${sub.id}.yaml`);
      writeFileSync(file, block.join('\n') + '\n', { mode: 0o600 });
      providers.push({ sub, key: `p_${sub.id}`, file, names });
    }
    return providers;
  }

  async _allocate(providers) {
    const settings = this.settings();
    const saved = readJson(this.portsFile, {});
    const used = new Set();
    const next = {};
    let cursor = settings.portBase;
    const listeners = [];
    for (const provider of providers) {
      for (const name of provider.names) {
        const key = `${provider.sub.id}::${name}`;
        let port = saved[key];
        if (!port || used.has(port) || await probe(port, 200)) {
          port = null;
          while (cursor <= settings.portEnd) {
            if (!used.has(cursor) && !(await probe(cursor, 200))) { port = cursor; break; }
            cursor += 1;
          }
        }
        if (!port || port < settings.portBase || port > settings.portEnd) continue;
        used.add(port);
        next[key] = port;
        listeners.push({ subId: provider.sub.id, name, port, provider: provider.key });
      }
    }
    writeJson(this.portsFile, next);
    return listeners;
  }

  async start() {
    if (this.running()) return this.status();
    const previous = readJson(this.stateFile, {});
    if (previous.pid) {
      try { process.kill(previous.pid); } catch { /* 已退出 */ }
      await new Promise((resolve) => setTimeout(resolve, 300));
    }
    if (!this.installed()) throw new Error('内核未安装：请先下载或填写可执行文件路径');
    const subs = this.getSubscriptions();
    const providers = this._providers(subs);
    if (!providers.length) throw new Error('没有可用的 Clash YAML 订阅（本地节点列表无法交给内核）');
    const listeners = await this._allocate(providers);
    if (!listeners.length) throw new Error('端口区间已满或无效，无法分配监听端口');
    const groups = listeners.map((item, index) => ({
      name: `wl_${index}`, type: 'select', use: [item.provider], filter: `^${escapeRegex(item.name)}$`,
    }));
    const config = {
      mode: 'rule', 'log-level': 'warning', ipv6: false,
      'proxy-providers': Object.fromEntries(providers.map((provider) => [provider.key, { type: 'file', path: provider.file }])),
      proxies: [], 'proxy-groups': groups, rules: ['MATCH,DIRECT'],
      listeners: listeners.map((item, index) => ({
        name: `wl_${index}`, type: 'mixed', port: item.port, listen: '127.0.0.1', proxy: `wl_${index}`,
      })),
    };
    writeJson(this.configFile, config);
    const logFd = openSync(this.logFile, 'a');
    this.child = spawn(this.binary(), ['-d', this.dir, '-f', this.configFile], {
      cwd: this.dir, stdio: ['ignore', logFd, logFd], windowsHide: true, shell: false,
    });
    closeSync(logFd);
    this.error = '';
    const deadline = Date.now() + 10_000;
    for (const item of listeners) {
      let ok = false;
      while (Date.now() < deadline) {
        if (await probe(item.port)) { ok = true; break; }
        await new Promise((resolve) => setTimeout(resolve, 200));
      }
      if (!ok) {
        this.stop();
        this.error = `端口 ${item.port} 未监听，内核可能启动失败（见 kernel.log）`;
        writeJson(this.stateFile, { error: this.error, listeners: [] });
        throw new Error(this.error);
      }
    }
    this.child.once('exit', () => { this.error = '内核进程已退出'; });
    writeJson(this.stateFile, { listeners, pid: this.child.pid, startedAt: new Date().toISOString(), error: '' });
    return this.status();
  }

  stop() {
    if (this.child && this.child.exitCode === null) {
      try { this.child.kill(); } catch { /* ignore */ }
    } else {
      const previous = readJson(this.stateFile, {});
      if (previous.pid) { try { process.kill(previous.pid); } catch { /* 已退出 */ } }
    }
    this.child = null;
    const state = readJson(this.stateFile, {});
    writeJson(this.stateFile, { ...state, listeners: [] });
  }

  async restart() {
    this.stop();
    await new Promise((resolve) => setTimeout(resolve, 300));
    return this.start();
  }

  remove() {
    this.stop();
    rmSync(this.dir, { recursive: true, force: true });
    return { removed: true };
  }

  listenersFor(subId) {
    if (!this.running()) return [];
    return readJson(this.stateFile, {}).listeners?.filter((item) => item.subId === subId) || [];
  }
}