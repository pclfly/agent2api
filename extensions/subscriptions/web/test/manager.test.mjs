import assert from 'node:assert/strict';
import http from 'node:http';
import { mkdirSync, mkdtempSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { Manager, createServer } from '../server.mjs';

const dir = () => mkdtempSync(path.join(os.tmpdir(), 'sub-web-'));

function fakeSync(nodes) {
  return async (_sub, dirs) => ({
    inventory: { nodes: [], counts: { parsed: nodes.length, skipped: 0, duplicates: 0 } },
    sidecar: { nodes },
  });
}

const sample = (id) => ({
  id: `sub-${id}`, protocol: 'http', host: 'proxy.example', port: 8080,
  tier: 'cold', group: id, username: 'u', password: 'p', ready: true,
});

test('add validates id, url and allowlist', () => {
  const manager = new Manager({ dataDir: dir(), token: 't', runSync: fakeSync([]) });
  assert.throws(() => manager.add({ id: 'Bad ID', url: 'https://a.example', allowHosts: ['a.example'] }));
  assert.throws(() => manager.add({ id: 'a', url: 'http://a.example', allowHosts: ['a.example'] }));
  assert.throws(() => manager.add({ id: 'a', url: 'https://a.example', allowHosts: [] }));
  assert.throws(() => manager.add({ id: 'a', url: 'https://u:p@a.example', allowHosts: ['a.example'] }));
  // 机场订阅链接普遍带查询串：必须放行（内嵌账号密码仍然拒绝）
  const withQuery = manager.add({ id: 'q', url: 'https://a.example/sub?token=abc&flag=clash', allowHosts: ['a.example'] });
  assert.deepEqual(withQuery, { id: 'q', kind: 'url' });
  assert.equal(manager.remove('q'), true);
  const added = manager.add({ id: 'a', url: 'https://a.example/sub', allowHosts: ['a.example'] });
  assert.deepEqual(added, { id: 'a', kind: 'url' });
  assert.equal(manager.list().subscriptions.length, 1);
  assert.equal(manager.remove('a'), true);
  assert.equal(manager.remove('a'), false);
});

test('sync stores redacted inventory and credential sidecar', async () => {
  const base = dir();
  const manager = new Manager({ dataDir: base, token: 't', runSync: fakeSync([sample('a')]) });
  manager.add({ id: 'a', url: 'https://a.example/sub', allowHosts: ['a.example'] });
  const result = await manager.sync('a');
  assert.deepEqual(result.counts, { parsed: 1, skipped: 0, duplicates: 0 });
  assert.equal(result.exported, 1);
  const state = path.join(base, 'state', 'a');
  const inventory = JSON.parse(readFileSync(path.join(state, 'nodes.json'), 'utf8'));
  assert.equal(inventory.nodes.length, 0, '清单只保留脱敏结果');
  const sidecar = JSON.parse(readFileSync(path.join(state, 'sidecar.json'), 'utf8'));
  assert.equal(sidecar.nodes[0].password, 'p');
  if (process.platform !== 'win32') {
    assert.equal(statSync(path.join(state, 'sidecar.json')).mode & 0o777, 0o600);
  }
});

test('apply merges subscriptions and dedupes by node id', () => {
  const base = dir();
  const manager = new Manager({ dataDir: base, token: 't', runSync: fakeSync([]) });
  manager.add({ id: 'a', url: 'https://a.example/s', allowHosts: ['a.example'] });
  manager.add({ id: 'b', url: 'https://b.example/s', allowHosts: ['b.example'] });
  for (const id of ['a', 'b']) {
    const state = path.join(base, 'state', id);
    mkdirSync(state, { recursive: true });
    writeFileSync(path.join(state, 'sidecar.json'),
      JSON.stringify({ nodes: [sample(id), { ...sample(id), id: `sub-${id}-2` }] }));
  }
  const applied = manager.apply();
  assert.equal(applied.nodes, 4);
  const generated = JSON.parse(readFileSync(applied.path, 'utf8'));
  assert.equal(generated.nodes.length, 4);
  assert.deepEqual(applied.skipped, []);
});

test('http contract requires the token and lists config', async () => {
  const manager = new Manager({ dataDir: dir(), token: 'secret', runSync: fakeSync([]) });
  manager.add({ id: 'a', url: 'https://a.example/s', allowHosts: ['a.example'] });
  const server = createServer(manager);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  try {
    assert.equal((await fetch(`${base}/api/config`)).status, 401);
    const authorized = await fetch(`${base}/api/config`, { headers: { authorization: 'Bearer secret' } });
    const payload = await authorized.json();
    assert.equal(payload.ok, true);
    assert.equal(payload.subscriptions[0].host, 'a.example');
    assert.equal((await fetch(`${base}/`)).status, 200, '页面本身不需要 token');
  } finally {
    server.closeAllConnections?.();
    await new Promise((resolve) => server.close(resolve));
  }
});
test('patch updates name/enabled and apply skips disabled subscriptions', () => {
  const base = dir();
  const manager = new Manager({ dataDir: base, token: 't', runSync: fakeSync([]) });
  manager.add({ id: 'a', url: 'https://a.example/s', allowHosts: ['a.example'], name: '线路 A' });
  assert.equal(manager.list().subscriptions[0].name, '线路 A');
  assert.equal(manager.list().subscriptions[0].enabled, true);
  manager.patch('a', { enabled: false, name: '备用 A' });
  const entry = manager.list().subscriptions[0];
  assert.equal(entry.enabled, false);
  assert.equal(entry.name, '备用 A');
  const state = path.join(base, 'state', 'a');
  mkdirSync(state, { recursive: true });
  writeFileSync(path.join(state, 'sidecar.json'), JSON.stringify({ nodes: [sample('a')] }));
  const applied = manager.apply();
  assert.equal(applied.nodes, 0, '停用订阅不导出');
  assert.deepEqual(applied.skipped, ['a']);
});

test('health reports subscription counts', async () => {
  const manager = new Manager({ dataDir: dir(), token: 'secret', runSync: fakeSync([]) });
  manager.add({ id: 'a', url: 'https://a.example/s', allowHosts: ['a.example'] });
  manager.add({ id: 'b', url: 'https://b.example/s', allowHosts: ['b.example'], enabled: false });
  const server = createServer(manager);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  try {
    const response = await fetch(`${base}/api/health`, { headers: { authorization: 'Bearer secret' } });
    const payload = await response.json();
    assert.deepEqual({ total: payload.subscriptions, enabled: payload.enabled, synced: payload.synced },
      { total: 2, enabled: 1, synced: 0 });
  } finally {
    server.closeAllConnections?.();
    await new Promise((resolve) => server.close(resolve));
  }
});

test('listener probes use configured test URL and timeout', async () => {
  const manager = new Manager({ dataDir: dir(), token: 't' });
  const seen = [];
  const proxy = http.createServer((request, response) => {
    seen.push({ url: request.url, host: request.headers.host });
    response.writeHead(204);
    response.end();
  });
  await new Promise((resolve) => proxy.listen(0, '127.0.0.1', resolve));
  try {
    manager.kernel.settings = () => ({ testUrl: 'http://probe.example/generate_204', testTimeoutMs: 1200 });
    manager.kernel.running = () => true;
    manager.kernel.listenersFor = () => [{ name: 'node-1', port: proxy.address().port }];
    const result = await manager.testListeners('sub-a');
    assert.equal(result.results.length, 1);
    assert.equal(result.results[0].ok, true);
    assert.equal(result.results[0].status, 204);
    assert.deepEqual(seen[0], { url: 'http://probe.example/generate_204', host: 'probe.example' });
  } finally {
    proxy.closeAllConnections?.();
    await new Promise((resolve) => proxy.close(resolve));
  }
});

test('batched JSON client keeps its contract; independent probes use at most four workers', async () => {
  const manager = Object.assign(Object.create(Manager.prototype), { token: 't', kernel: {} });
  let active = 0, peak = 0;
  const calls = [];
  manager.kernel.testByName = async (subId, name) => {
    calls.push(`${subId}::${name}`);
    peak = Math.max(peak, ++active);
    try {
      await new Promise((resolve) => setTimeout(resolve, 12));
      if (subId === 'b') throw new Error('模拟超时');
      return { ok: true, ms: 5 };
    } finally { --active; }
  };
  const server = createServer(manager);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  const items = Array.from({ length: 10 }, (_, i) => ({ subId: i % 2 ? 'b' : 'a', name: `节点 ${Math.floor(i/2)}` }));
  try {
    const post = (body) => fetch(`${base}/api/pool/batch`, { method: 'POST', headers: { authorization: 'Bearer t', 'content-type': 'application/json' }, body: JSON.stringify(body) });
    const response = await post({ action: 'test', items: [...items, items[0]] });
    assert.equal(response.status, 200);
    assert.match(response.headers.get('content-type'), /application\/json/);
    const body = await response.json();
    assert.equal(body.ok, true);
    assert.equal(peak, 4);
    assert.equal(calls.length, items.length);
    for (const item of items) assert.equal(body.results[`${item.subId}::${item.name}`].ok, item.subId === 'a');
    assert.equal((await post({ action: 'test', items: [null] })).status, 400);
    assert.equal((await post({ action: 'bad-action', items })).status, 400);
  } finally {
    server.closeAllConnections?.();
    await new Promise((resolve) => server.close(resolve));
  }
});

test('disconnect aborts in-flight single and batch probes and no remaining work is started', { timeout: 5000 }, async () => {
  for (const path of ['/api/pool/test', '/api/pool/batch']) {
    const manager = Object.assign(Object.create(Manager.prototype), { token: 't', kernel: {} });
    let started = 0, stopped = 0, ready, drained;
    const allStarted = new Promise((resolve) => { ready = resolve; });
    const allStopped = new Promise((resolve) => { drained = resolve; });
    const limit = path.endsWith('/test') ? 1 : 4;
    manager.kernel.testByName = (_subId, _name, { signal }) => new Promise((resolve) => {
      if (++started === limit) ready();
      signal.addEventListener('abort', () => { resolve({ ok: false, ms: 0 }); if (++stopped === limit) drained(); }, { once: true });
    });
    const server = createServer(manager);
    await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
    const abort = new AbortController();
    try {
      const items = Array.from({ length: 10 }, (_, i) => ({ subId: 's', name: `node-${i}` }));
      const work = fetch(`http://127.0.0.1:${server.address().port}${path}`, {
        method: 'POST', signal: abort.signal, headers: { authorization: 'Bearer t', 'content-type': 'application/json' },
        body: JSON.stringify(limit === 1 ? items[0] : { action: 'test', items }),
      });
      await allStarted;
      abort.abort();
      await assert.rejects(work, { name: 'AbortError' });
      await allStopped;
      assert.equal(started, limit);
    } finally {
      abort.abort(); server.closeAllConnections?.();
      await new Promise((resolve) => server.close(resolve));
    }
  }
});

test('pool nodes default enabled, persist test latency, and separate enable from listen', async () => {
  const base = dir();
  const manager = new Manager({ dataDir: base, token: 't' });
  const yaml = 'proxies:\n  - name: alpha\n    type: http\n    server: 127.0.0.1\n    port: 8080\n  - name: beta\n    type: socks5\n    server: 127.0.0.1\n    port: 1080\n';
  manager.add({ id: 'p1', name: 'P1', fileName: 'p1.yaml', contentBase64: Buffer.from(yaml).toString('base64') });
  await manager.sync('p1');

  // Nodes default enabled=true, listening=false, lastTest=null
  let rows = manager.pool().rows;
  assert.equal(rows.length, 2);
  assert.equal(rows[0].enabled, true);
  assert.equal(rows[0].listening, false);
  assert.equal(rows[0].lastTest, null);

  // Persist test result and verify a fresh Manager reads it back
  manager.kernel.testByName = async (_subId, name) => (
    name === 'alpha' ? { ok: true, ms: 42 } : { ok: false, ms: 0, error: '节点测速超时' }
  );
  const tested = await manager.testNode('p1', 'alpha');
  assert.equal(tested.ok, true);
  assert.equal(tested.ms, 42);
  assert.ok(typeof tested.at === 'number' && tested.at > 0);
  await manager.testNode('p1', 'beta');

  const reloaded = new Manager({ dataDir: base, token: 't' });
  rows = reloaded.pool().rows;
  assert.equal(rows.find((r) => r.name === 'alpha').lastTest.ms, 42);
  assert.equal(rows.find((r) => r.name === 'alpha').lastTest.ok, true);
  assert.equal(rows.find((r) => r.name === 'beta').lastTest.ok, false);
  assert.equal(rows.find((r) => r.name === 'beta').lastTest.error, '节点测速超时');

  // Disable alpha: enabled=false, listening=false; beta stays enabled=true
  await reloaded.setNodeEnabled('p1', 'alpha', false);
  rows = reloaded.pool().rows;
  assert.equal(rows.find((r) => r.name === 'alpha').enabled, false);
  assert.equal(rows.find((r) => r.name === 'beta').enabled, true);

  // Listen alpha: auto-enables alpha and marks listening=true
  await reloaded.setNodeListen('p1', 'alpha', true);
  rows = reloaded.pool().rows;
  assert.equal(rows.find((r) => r.name === 'alpha').enabled, true);
  assert.equal(rows.find((r) => r.name === 'alpha').listening, true);

  // Batch disable clears listening as well
  await reloaded.batchAction([{ subId: 'p1', name: 'alpha' }, { subId: 'p1', name: 'beta' }], 'disable');
  rows = reloaded.pool().rows;
  assert.equal(rows.every((r) => !r.enabled && !r.listening), true);

  // Removing subscription cleans up persisted test results
  assert.equal(reloaded.remove('p1'), true);
  const testsFile = JSON.parse(readFileSync(path.join(base, 'pool-tests.json'), 'utf8'));
  assert.deepEqual(testsFile, {});
});

test('local file subscriptions parse without network', async () => {
  const manager = new Manager({ dataDir: dir(), token: 't' });
  const content = ['http://u:p@127.0.0.1:8080#a', 'socks5://127.0.0.1:1080#b', ''].join(String.fromCharCode(10));
  manager.add({ id: 'local', name: '本地文件', fileName: 'nodes.txt', contentBase64: Buffer.from(content).toString('base64') });
  const entry = manager.list().subscriptions[0];
  assert.equal(entry.kind, 'file');
  assert.equal(entry.fileName, 'nodes.txt');
  assert.equal(entry.host, '本地文件');
  const result = await manager.sync('local');
  assert.equal(result.counts.parsed, 2);
  assert.equal(result.exported, 2);
  const nodes = manager.nodes('local');
  assert.equal(nodes.nodes.length, 2);
  assert.equal('password' in nodes.nodes[0], false);
});

test('sync failure records lastError and syncAll skips disabled', async () => {
  const manager = new Manager({
    dataDir: dir(), token: 't',
    runSync: async (sub) => { if (sub.id === 'bad') throw new Error('boom'); return { inventory: { nodes: [], counts: { parsed: 0 } }, sidecar: { nodes: [] } }; },
  });
  manager.add({ id: 'bad', url: 'https://a.example/s', allowHosts: ['a.example'] });
  manager.add({ id: 'off', url: 'https://b.example/s', allowHosts: ['b.example'], enabled: false });
  await assert.rejects(() => manager.sync('bad'), /boom/);
  assert.equal(manager.list().subscriptions.find((sub) => sub.id === 'bad').lastError, 'boom');
  const results = await manager.syncAll();
  assert.equal(results.length, 1, '停用订阅不参与');
  assert.equal(results[0].ok, false);
  assert.equal(results[0].id, 'bad');
});
