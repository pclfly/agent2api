// 代理内核监管：把订阅里的节点转成本机 mixed 监听端口，供 route-sidecar 使用。
// 只依赖 Node 内置模块；内核二进制由用户下载或指定路径。
import { spawn, spawnSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { gunzipSync } from 'node:zlib';
import { createWriteStream, openSync, closeSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync, chmodSync, renameSync, copyFileSync } from 'node:fs';
import { connect, createServer } from 'node:net';
import { get as httpGet } from 'node:http';
import { get as httpsGet } from 'node:https';
import { basename, dirname, join } from 'node:path';

const DEFAULT_BASE = 19100;
const DEFAULT_END = 19200;
const DOWNLOAD_LIMIT = 200 * 1024 * 1024;
const DELAY_QUERY = `url=${encodeURIComponent('http://www.gstatic.com/generate_204')}&timeout=5000`;
const DELAY_DEADLINE_MS = 6000;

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

const DEFAULT_RELEASE = 'v1.19.33';
const ASSETS = {
  'win32-x64': ['mihomo-windows-amd64-v1.19.33.zip', '6ab2180875f9f6fff8b19386d760daec257f66b45f72b3afc650634272fa837a'],
  'win32-arm64': ['mihomo-windows-arm64-v1.19.33.zip', 'a2a26869a14634c49f3fbcecc593b498ed8591fbdd7616b24475b3d60b148da3'],
  'darwin-x64': ['mihomo-darwin-amd64-v1.19.33.gz', '551ae54ef8d77a5e21f7a8185a59b441fb13a0fb0514fcdef5ca2816f6f50015'],
  'darwin-arm64': ['mihomo-darwin-arm64-v1.19.33.gz', '060b64b0f2c9a310831db0fe4adb2878de67bfa606c311813c1f13966aa504b6'],
  'linux-x64': ['mihomo-linux-amd64-v1.19.33.gz', '132f6f3edf9a65e62f04853aed3358472e0b2b7666daa8419edfa2ddf5bb6323'],
  'linux-arm64': ['mihomo-linux-arm64-v1.19.33.gz', 'ba408b317080ee265c46cb923a50018c1b82cbd708551cdd46a1e3e307396187'],
};

function defaultAsset() {
  const entry = ASSETS[`${process.platform}-${process.arch}`];
  if (!entry) return null;
  const [asset, sha256] = entry;
  return { asset, sha256, version: DEFAULT_RELEASE, url: `https://github.com/MetaCubeX/mihomo/releases/download/${DEFAULT_RELEASE}/${asset}` };
}

function walk(dir) {
  const found = [];
  for (const name of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, name.name);
    if (name.isDirectory()) found.push(...walk(full));
    else found.push(full);
  }
  return found;
}

function extractArchive(archive, dir) {
  mkdirSync(dir, { recursive: true });
  const head = readFileSync(archive).subarray(0, 4);
  const isZip = head[0] === 0x50 && head[1] === 0x4b;
  // Expand-Archive 只认 .zip 后缀，下载临时文件后缀是 .download，先复制成带后缀的副本。
  const temp = join(dir, isZip ? 'archive.zip' : 'archive.gz');
  copyFileSync(archive, temp);
  if (!isZip) {
    const out = join(dir, 'mihomo');
    writeFileSync(out, gunzipSync(readFileSync(temp)));
    rmSync(temp, { force: true });
    return out;
  }
  if (isZip) {
    const quote = (value) => `'${String(value).replace(/'/g, "''")}'`;
    const command = process.platform === 'win32'
      ? ['powershell', ['-NoProfile', '-NonInteractive', '-Command', `Expand-Archive -LiteralPath ${quote(temp)} -DestinationPath ${quote(dir)} -Force`]]
      : ['unzip', ['-o', temp, '-d', dir]];
    const unzip = spawnSync(command[0], command[1], { encoding: 'utf8', windowsHide: true });
    if (unzip.status !== 0) throw new Error(`解压内核失败：${(unzip.stderr || '').trim() || unzip.status}`);
    rmSync(temp, { force: true });
  } else {
    const tar = spawnSync('tar', ['-xf', basename(temp), '-C', dir], { cwd: dirname(temp), encoding: 'utf8', windowsHide: true });
    if (tar.status !== 0) throw new Error(`解压内核失败：${(tar.stderr || '').trim() || tar.status}`);
    rmSync(temp, { force: true });
  }
  const binary = walk(dir).find((file) => {
    const name = basename(file).toLowerCase();
    return name.startsWith('mihomo') && !name.endsWith('.zip') && !name.endsWith('.gz');
  });
  if (!binary) throw new Error('压缩包中没有找到 mihomo 可执行文件');
  return binary;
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
      defaultDownloadUrl: defaultAsset()?.url || '',
      defaultVersion: DEFAULT_RELEASE,
    };
  }

  async download(url) {
    const fallback = defaultAsset();
    const target = url || this.settings().downloadUrl || fallback?.url;
    if (!target) throw new Error('缺少内核下载地址，且当前平台没有内置默认包');
    if (this.downloading) throw new Error('内核正在下载');
    const file = this.binary();
    mkdirSync(dirname(file), { recursive: true });
    const part = file + '.download';
    this.downloading = true;
    this.progress = { received: 0, total: 0 };
    this.error = '';
    try {
      await this._downloadTo(target, part);
      if (statSync(part).size > DOWNLOAD_LIMIT) throw new Error('内核文件超过 200 MiB');
      const expected = fallback && target === fallback.url ? fallback.sha256 : '';
      if (expected) {
        const digest = createHash('sha256').update(readFileSync(part)).digest('hex');
        if (digest !== expected) throw new Error('内核压缩包 sha256 与官方发布不一致，已拒绝');
      }
      const extractDir = join(this.dir, 'extract');
      rmSync(extractDir, { recursive: true, force: true });
      const binary = extractArchive(part, extractDir);
      rmSync(file, { force: true });
      copyFileSync(binary, file);
      rmSync(extractDir, { recursive: true, force: true });
      rmSync(part, { force: true });
      if (process.platform !== 'win32') chmodSync(file, 0o755);
      this.versionCache = '';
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
      const request = getter(url, { timeout: 120_000 }, (response) => {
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

  _blockFor(rawFile) {
    if (!rawFile || !existsSync(rawFile)) return null;
    // URI 订阅的原始正文不是 Clash 配置：同步时会把它转成同目录的 clash.yaml，
    // 这里优先读转换结果（转换失败/不存在时才回落到解析原始正文）。
    const converted = join(dirname(rawFile), 'clash.yaml');
    if (existsSync(converted)) {
      try {
        const block = proxiesBlock(readFileSync(converted, 'utf8'));
        if (block && block.length > 1) return block;
      } catch { /* 读不出来就回落到原始正文 */ }
    }
    let text = readFileSync(rawFile, 'utf8');
    let block = proxiesBlock(text);
    if (!block && /^[A-Za-z0-9+/=\s]+$/.test(text)) {
      try {
        const decoded = Buffer.from(text.replace(/\s+/g, ''), 'base64').toString('utf8');
        const decodedBlock = proxiesBlock(decoded);
        if (decodedBlock) { text = decoded; block = decodedBlock; }
      } catch { /* 不是 base64 YAML */ }
    }
    return block;
  }

  availableFor(sub) {
    const block = this._blockFor(sub.rawFile);
    if (!block) return [];
    const exclude = sub.exclude || [];
    const disabled = new Set(sub.disabled || []);
    const selected = new Set(sub.listen || []);
    const active = new Map(this.listenersFor(sub.id).map((item) => [item.name, item.port]));
    return proxyNames(block)
      .filter((name) => !exclude.some((word) => name.includes(word)))
      .map((name) => {
        const enabled = !disabled.has(name);
        const listening = enabled && selected.has(name);
        return {
          name,
          enabled,
          listening,
          selected: listening,
          port: listening ? (active.get(name) || null) : null,
        };
      });
  }

  _providers(subs) {
    const providerDir = join(this.dir, 'providers');
    mkdirSync(providerDir, { recursive: true });
    const providers = [];
    for (const sub of subs) {
      if (sub.enabled === false) continue;
      const block = this._blockFor(sub.rawFile);
      if (!block) continue;
      const exclude = sub.exclude || [];
      const disabled = new Set(sub.disabled || []);
      const selected = new Set(sub.listen || []);
      const names = proxyNames(block).filter((name) => !exclude.some((word) => name.includes(word)));
      if (!names.length) continue;
      const file = join(providerDir, `p_${sub.id}.yaml`);
      writeFileSync(file, block.join(String.fromCharCode(10)) + String.fromCharCode(10), { mode: 0o600 });
      providers.push({
        sub,
        key: `p_${sub.id}`,
        file,
        names,
        selected: names.filter((name) => selected.has(name) && !disabled.has(name)),
      });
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
      for (const name of provider.selected) {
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

  async _controllerPort(listeners) {
    // Ask the OS for a free loopback port, even for portBase=1024. The planned
    // node listeners are not bound yet, so exclude their ports explicitly.
    const reserved = new Set(listeners.map((item) => item.port));
    for (let attempt = 0; attempt < 16; attempt += 1) {
      const port = await new Promise((resolve, reject) => {
        const server = createServer();
        server.once('error', reject);
        server.listen(0, '127.0.0.1', () => {
          const port = server.address().port;
          server.close((error) => error ? reject(error) : resolve(port));
        });
      });
      if (!reserved.has(port)) return port;
    }
    throw new Error('未能分配内核测速端口');
  }

  async testByName(subId, name, { signal } = {}) {
    const failed = (error) => ({ ok: false, ms: 0, error });
    if (signal?.aborted) return failed('测速已取消');
    if (!this.running()) return failed('内核未运行，请先启动内核');
    if (typeof subId !== 'string' || !/^[a-z0-9][a-z0-9_-]{0,31}$/.test(subId) || typeof name !== 'string' || !name) {
      return failed('订阅 ID 或节点名称无效');
    }
    const { controllerPort, secret } = readJson(this.stateFile, {});
    if (!Number.isInteger(controllerPort) || controllerPort < 1 || controllerPort > 65535 || typeof secret !== 'string' || !secret) {
      return failed('内核测速接口未就绪，请重启内核');
    }
    let path;
    try {
      // Address the provider adapter itself, not a global proxy name, listener or mutable group.
      path = `/providers/proxies/p_${subId}/${encodeURIComponent(name)}/healthcheck?${DELAY_QUERY}`;
    } catch { return failed('节点名称无效'); }
    return new Promise((resolve) => {
      const request = httpGet({ host: '127.0.0.1', port: controllerPort, path, agent: false,
        headers: { authorization: `Bearer ${secret}` }, signal }, (response) => {
        response.on('error', () => finish(failed(signal?.aborted ? '测速已取消' : '内核测速响应中断')));
        const status = response.statusCode;
        if (status !== 200) {
          if (status === 404) finish(failed('内核中未找到该订阅或节点，请检查订阅或重启内核'));
          else if (status === 504 || status === 408) finish(failed('节点测速超时'));
          else if (status === 503) finish(failed('节点连接失败或目标不可达'));
          else finish(failed(`内核测速接口返回 HTTP ${status}`));
          return;
        }
        const chunks = [];
        let bytes = 0;
        response.on('data', (chunk) => {
          bytes += chunk.length;
          if (bytes > 4096) finish(failed('内核测速响应过大'));
          else chunks.push(chunk);
        });
        response.on('end', () => {
          let delay;
          try { delay = JSON.parse(Buffer.concat(chunks).toString('utf8')).delay; } catch { /* invalid */ }
          finish(Number.isSafeInteger(delay) && delay > 0 ? { ok: true, ms: delay } : failed('内核返回无效的节点延迟'));
        });
      });
      let done = false;
      const timer = setTimeout(() => finish(failed('节点测速超时（6 秒）')), DELAY_DEADLINE_MS);
      function finish(result) {
        if (done) return;
        done = true;
        clearTimeout(timer);
        request.destroy();
        resolve(result);
      }
      // Never echo controller response text, node names, low-level errors or AbortSignal.reason.
      request.on('error', () => finish(failed(signal?.aborted ? '测速已取消' : '无法连接内核测速接口')));
    }).catch(() => failed('无法连接内核测速接口')); // 包括无效状态文件造成的同步请求错误。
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
    const listeners = providers.length ? await this._allocate(providers) : [];
    const groups = listeners.map((item, index) => ({
      name: `wl_${index}`, type: 'select', use: [item.provider], filter: `^${escapeRegex(item.name)}$`,
    }));
    const controllerPort = providers.length ? await this._controllerPort(listeners) : null;
    const secret = randomBytes(16).toString('hex');
    const config = {
      mode: 'rule', 'log-level': 'warning', ipv6: false,
      ...(controllerPort ? { 'external-controller': `127.0.0.1:${controllerPort}`, secret } : {}),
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
    const waitPorts = [...listeners.map((item) => item.port), ...(controllerPort ? [controllerPort] : [])];
    for (const port of waitPorts) {
      let ok = false;
      while (Date.now() < deadline) {
        if (await probe(port)) { ok = true; break; }
        await new Promise((resolve) => setTimeout(resolve, 200));
      }
      if (!ok) {
        this.stop();
        this.error = `端口 ${port} 未监听，内核可能启动失败（见 kernel.log）`;
        writeJson(this.stateFile, { error: this.error, listeners: [] });
        throw new Error(this.error);
      }
    }
    this.child.once('exit', () => { this.error = '内核进程已退出'; });
    writeJson(this.stateFile, { listeners, pid: this.child.pid, controllerPort, secret, startedAt: new Date().toISOString(), error: '' });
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
