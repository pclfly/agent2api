import assert from 'node:assert/strict';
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
