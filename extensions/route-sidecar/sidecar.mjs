// 路由 sidecar 参考实现：按 docs/route-seam-design.md 的契约提供候选与释放。
//
// 边界：只监听 loopback、只认 Bearer token、只回答“哪些节点可用、按什么顺序”。
// 目标 URL、凭证归属、最终放行仍由宿主决定；本进程不接触上游请求内容。
import http from 'node:http';
import { pathToFileURL } from 'node:url';
import { readFileSync, statSync } from 'node:fs';
import { accountRank, pick, MAX_COLD_GLOBAL, MAX_PER_ACCOUNT } from './policy.mjs';
import { HealthMonitor } from './health.mjs';
import { Kernels } from './kernel.mjs';

const BODY_LIMIT = 64 * 1024;
const PROTOCOLS = new Set(['http', 'https', 'socks5', 'socks5h']);

export class Scheduler {
  constructor(config, now = () => Date.now(), hooks = {}) {
    this.now = now;
    this.onUse = hooks.onUse ?? (() => {});
    this.limits = {
      maxInflightPerNode: config.limits?.maxInflightPerNode ?? 1,
      dormantMs: config.limits?.dormantMs ?? 15 * 60 * 1000,
      leaseMs: config.limits?.leaseMs ?? 10 * 60 * 1000,
    };
    this.nodes = new Map(config.nodes.map((node) => [node.id, { ...node, ready: node.ready !== false }]));
    this.accounts = new Map();
    this.requests = new Map();
    this.inflight = new Map();
    this.coldReserved = new Set();
    this.rankOf = new Map();
    for (const account of config.accounts ?? []) {
      this.rankOf.set(account.ref, accountRank(config.accounts, account.ref));
    }
  }

  _account(ref) {
    if (!this.accounts.has(ref)) {
      this.accounts.set(ref, { ref, main: null, backup: null, lastActive: this.now(), dormant: false });
    }
    return this.accounts.get(ref);
  }

  _unreserve(account, id) {
    if (account.main === id) account.main = null;
    if (account.backup === id) account.backup = null;
    this.coldReserved.delete(id);
  }

  _assign(account, main, backup) {
    const keep = new Set([main?.id, backup?.id].filter(Boolean));
    for (const id of [account.main, account.backup]) {
      if (id && !keep.has(id)) this.coldReserved.delete(id);
    }
    account.main = main?.id ?? null;
    account.backup = backup?.id ?? null;
    for (const node of [main, backup]) if (node?.tier === 'cold') this.coldReserved.add(node.id);
  }

  _coldFor(account) {
    let count = 0;
    for (const node of this.nodes.values()) {
      if (node.tier !== 'cold') continue;
      if (account.main === node.id || account.backup === node.id) count += 1;
    }
    return count;
  }

  wake(ref) {
    const account = this._account(ref);
    if (!account.dormant) return account;
    for (const id of [account.main, account.backup]) {
      const node = id ? this.nodes.get(id) : null;
      if (node && (this.inflight.get(id) ?? 0) === 0) this._unreserve(account, id);
    }
    account.dormant = false;
    account.lastActive = this.now();
    return account;
  }

  sweep() {
    const now = this.now();
    const released = [];
    for (const account of this.accounts.values()) {
      if (account.dormant || now - account.lastActive <= this.limits.dormantMs) continue;
      const busy = [account.main, account.backup]
        .filter(Boolean)
        .some((id) => (this.inflight.get(id) ?? 0) > 0);
      if (busy) continue;
      for (const id of [account.backup, account.main]) if (id) this._unreserve(account, id);
      account.dormant = true;
      released.push(account.ref);
    }
    return released;
  }

  select({ requestId, exclusions = [], accountRef = '', attempt = 1 }) {
    if (!requestId) return { decision: 'deny', reason: 'no_request_id' };
    const ref = accountRef || 'anonymous';
    const account = this.wake(ref);
    const blocked = (node) => {
      if ((this.inflight.get(node.id) ?? 0) >= this.limits.maxInflightPerNode) return true;
      if (node.tier !== 'cold') return false;
      const alreadyMine = account.main === node.id || account.backup === node.id;
      if (alreadyMine) return false;
      if (account.main && account.backup) return true;
      return this._coldFor(account) >= MAX_PER_ACCOUNT
        || this.coldReserved.size >= MAX_COLD_GLOBAL;
    };
    const tried = new Set(this.requests.get(requestId)?.tried ?? []);
    const { main, backup, ordered } = pick([...this.nodes.values()], {
      rank: this.rankOf.get(ref) ?? 0,
      tried: [...tried],
      exclusions,
      sticky: [account.main, account.backup].filter(Boolean),
      blocked,
    });
    if (!main) return { decision: 'deny', reason: 'no_candidate' };
    // 只有主用计在途：备用是热备，不并发占用；宿主若因主用校验失败改用备用，
    // 由下一次 select 的 exclusions 重新取一对（fail-closed 不依赖占用计数）。
    const chosen = [main, backup].filter(Boolean);
    this.inflight.set(main.id, (this.inflight.get(main.id) ?? 0) + 1);
    const record = this.requests.get(requestId) ?? { tried: [] };
    record.tried.push(main.id);
    record.account = ref;
    record.nodes = [...new Set([...(record.nodes ?? []), main.id])];
    this.requests.set(requestId, record);
    this._assign(account, main, backup);
    for (const node of chosen) this.onUse(node.id);
    account.lastActive = this.now();
    const view = (node) => ({
      nodeId: node.id, protocol: node.protocol, host: node.host, port: node.port,
      username: node.username ?? '', password: node.password ?? '',
      ready: true, leaseMs: this.limits.leaseMs, nonDirect: node.nonDirect === true,
      generation: node.generation ?? 0,
    });
    return { decision: 'route', attempt, candidates: chosen.map(view) };
  }

  release(requestId) {
    const record = this.requests.get(requestId);
    if (!record) return false;
    for (const id of record.nodes ?? []) {
      const left = (this.inflight.get(id) ?? 1) - 1;
      if (left > 0) this.inflight.set(id, left); else this.inflight.delete(id);
    }
    const account = this.accounts.get(record.account);
    if (account) account.lastActive = this.now();
    this.requests.delete(requestId);
    return true;
  }

  stats() {
    return {
      nodes: this.nodes.size,
      coldReserved: this.coldReserved.size,
      requests: this.requests.size,
      dormantAccounts: [...this.accounts.values()].filter((account) => account.dormant).length,
    };
  }
}

export function loadConfig(raw, read = readFileSync) {
  if (type(raw) !== 'object') throw new Error('config must be an object');
  let nodes = raw.nodes;
  if (raw.nodesFile !== undefined) {
    if (typeof raw.nodesFile !== 'string' || !raw.nodesFile) throw new Error('nodesFile invalid');
    let extra;
    try { extra = JSON.parse(read(raw.nodesFile, 'utf8')); }
    catch { throw new Error('nodesFile unreadable'); }
    if (!extra || !Array.isArray(extra.nodes)) throw new Error('nodesFile nodes invalid');
    nodes = [...(Array.isArray(raw.nodes) ? raw.nodes : []), ...extra.nodes];
  }
  if (!Array.isArray(nodes) || nodes.length === 0) throw new Error('nodes required');
  const ids = new Set();
  for (const node of nodes) {
    if (typeof node.id !== 'string' || !node.id || node.id.length > 200 || ids.has(node.id)) {
      throw new Error('node id invalid or duplicated');
    }
    ids.add(node.id);
    if (!PROTOCOLS.has(node.protocol)) throw new Error('node protocol invalid');
    if (typeof node.host !== 'string' || !node.host || node.host.length > 253) throw new Error('node host invalid');
    if (!Number.isInteger(node.port) || node.port < 1 || node.port > 65535) throw new Error('node port invalid');
    if (node.tier !== undefined && !['resident', 'manual', 'cold'].includes(node.tier)) {
      throw new Error('node tier invalid');
    }
  }
  for (const account of raw.accounts ?? []) {
    if (typeof account.ref !== 'string' || !account.ref || account.ref.length > 128) {
      throw new Error('account ref invalid');
    }
    if (!Number.isInteger(account.priority)) throw new Error('account priority invalid');
  }
  return { ...raw, nodes };
}

function type(value) {
  return value === null ? 'null' : Array.isArray(value) ? 'array' : typeof value;
}

export function createServer(scheduler, token) {
  const server = http.createServer((request, response) => {
    const send = (status, body) => {
      const text = JSON.stringify(body);
      response.writeHead(status, { 'content-type': 'application/json; charset=utf-8', 'content-length': Buffer.byteLength(text) });
      response.end(text);
    };
    if (request.headers.authorization !== `Bearer ${token}`) return send(401, { ok: false, error: 'unauthorized' });
    const url = request.url?.split('?')[0] ?? '';
    if (request.method === 'GET' && url === '/health') return send(200, { ok: true, ...scheduler.stats() });
    if (request.method !== 'POST' || !['/route/select', '/route/release'].includes(url)) {
      return send(404, { ok: false, error: 'not_found' });
    }
    let size = 0;
    const chunks = [];
    request.on('data', (chunk) => {
      size += chunk.length;
      if (size > BODY_LIMIT) {
        send(413, { ok: false, error: 'body_too_large' });
        request.destroy();
        return;
      }
      chunks.push(chunk);
    });
    request.on('end', () => {
      if (size > BODY_LIMIT) return;
      let body;
      try { body = JSON.parse(Buffer.concat(chunks).toString('utf8')); }
      catch { return send(400, { ok: false, error: 'invalid_json' }); }
      if (url === '/route/release') {
        const released = scheduler.release(typeof body?.requestId === 'string' ? body.requestId : '');
        return send(200, { ok: true, released });
      }
      const result = scheduler.select({
        requestId: typeof body?.requestId === 'string' ? body.requestId : '',
        accountRef: typeof body?.accountRef === 'string' ? body.accountRef : '',
        attempt: Number.isInteger(body?.attempt) ? body.attempt : 1,
        exclusions: Array.isArray(body?.exclusions) ? body.exclusions.filter((id) => typeof id === 'string') : [],
      });
      if (result.decision !== 'route') return send(200, result);
      return send(200, result);
    });
  });
  server.on('clientError', (_error, socket) => socket.destroy());
  return server;
}

if (import.meta.url === `file://${process.argv[1]?.replace(/\\/g, '/')}`) {
  const argument = process.argv.indexOf('--config');
  if (argument < 0) {
    console.error('usage: node sidecar.mjs --config config.json');
    process.exit(2);
  }
  const config = loadConfig(JSON.parse(readFileSync(process.argv[argument + 1], 'utf8')));
  const mode = statSync(process.argv[argument + 1]);
  if (process.platform !== 'win32' && (mode.mode & 0o077) !== 0) {
    console.error('config must not be readable by other users');
    process.exit(2);
  }
  const token = readFileSync(config.tokenFile, 'utf8').trim();
  if (!token) {
    console.error('empty token file');
    process.exit(2);
  }
  let scheduler;
  const kernels = new Kernels(config, {
    onReady: (id, ready) => {
      for (const node of scheduler.nodes.values()) if (node.kernel === id) node.ready = ready;
    },
  });
  scheduler = new Scheduler(config, () => Date.now(), {
    onUse: (id) => {
      const node = scheduler.nodes.get(id);
      if (node?.kernel) kernels.touch(node.kernel);
    },
  });
  const monitor = new HealthMonitor(config.health);
  monitor.start([...scheduler.nodes.values()].filter((node) => !node.kernel));
  for (const kernel of config.kernels ?? []) {
    kernels.ensure(kernel.id).then((ok) => { if (ok) kernels.touch(kernel.id); });
  }
  const [host, port] = (config.listen ?? '127.0.0.1:18080').split(':');
  const server = createServer(scheduler, token);
  setInterval(() => scheduler.sweep(), 30_000).unref();
  const shutdown = () => { monitor.stop(); kernels.stopAll(); server.close(() => process.exit(0)); };
  process.on('SIGTERM', shutdown);
  process.on('SIGINT', shutdown);
  server.listen(Number(port), host, () => {
    console.log(`route-sidecar listening on ${host}:${port}`);
  });
}