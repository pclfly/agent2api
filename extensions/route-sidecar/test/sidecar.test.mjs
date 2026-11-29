import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { Scheduler, createServer, loadConfig } from '../sidecar.mjs';

const node = (id, tier = 'manual', extra = {}) => ({
  id, tier, protocol: 'http', host: '10.0.0.1', port: 7890 + Number(id.replace(/\D/g, '') || 0),
  ready: true, ...extra,
});

function config(overrides = {}) {
  return {
    nodes: [node('n1', 'resident'), node('n2', 'resident'), node('n3', 'manual')],
    accounts: [{ ref: 'acct-a', priority: 0 }, { ref: 'acct-b', priority: 0 }],
    limits: { maxInflightPerNode: 1, dormantMs: 900_000, leaseMs: 600_000 },
    ...overrides,
  };
}

test('select returns a distinct main/backup pair and records the attempt', () => {
  const scheduler = new Scheduler(config());
  const result = scheduler.select({ requestId: 'req-1', accountRef: 'acct-a' });
  assert.equal(result.decision, 'route');
  assert.equal(result.candidates.length, 2);
  const [main, backup] = result.candidates;
  assert.notEqual(`${main.host}:${main.port}`, `${backup.host}:${backup.port}`);
  assert.equal(main.leaseMs, 600_000);
  assert.equal(scheduler.stats().requests, 1);
  scheduler.release('req-1');
  assert.equal(scheduler.stats().requests, 0);
  assert.equal(scheduler.release('req-1'), false);
});

test('same priority accounts are staggered by rank, not by id hash', () => {
  const scheduler = new Scheduler(config({ nodes: [node('n1'), node('n2'), node('n3')] }));
  const first = scheduler.select({ requestId: 'r-a', accountRef: 'acct-a' }).candidates[0].nodeId;
  const second = scheduler.select({ requestId: 'r-b', accountRef: 'acct-b' }).candidates[0].nodeId;
  assert.notEqual(first, second);
  // 重放同样输入得到同样结果（rank 稳定）。
  const replay = new Scheduler(config({ nodes: [node('n1'), node('n2'), node('n3')] }));
  assert.equal(replay.select({ requestId: 'r-a', accountRef: 'acct-a' }).candidates[0].nodeId, first);
});

test('per-node capacity pushes the second request to a different node', () => {
  const scheduler = new Scheduler(config({ nodes: [node('n1'), node('n2')] }));
  const one = scheduler.select({ requestId: 'r1', accountRef: 'acct-a' });
  const two = scheduler.select({ requestId: 'r2', accountRef: 'acct-b' });
  assert.equal(two.decision, 'route');
  assert.notEqual(two.candidates[0].nodeId, one.candidates[0].nodeId, '同一节点不能有两个在途主用');
});

test('cold budget: two per account and sixteen globally', () => {
  const nodes = Array.from({ length: 20 }, (_, index) => node(`c${index}`, 'cold'));
  const accounts = Array.from({ length: 10 }, (_, index) => ({ ref: `a${index}`, priority: 0 }));
  const scheduler = new Scheduler(config({ nodes, accounts, limits: { maxInflightPerNode: 1, dormantMs: 900_000, leaseMs: 60_000 } }));
  for (let index = 0; index < 8; index += 1) {
    const result = scheduler.select({ requestId: `r${index}`, accountRef: `a${index}` });
    assert.equal(result.decision, 'route', `账号 ${index}`);
    assert.equal(result.candidates.length, 2, '每账号两个临时槽位');
  }
  assert.equal(scheduler.stats().coldReserved, 16, '全局上限 16');
  assert.equal(scheduler.select({ requestId: 'r8', accountRef: 'a8' }).decision, 'deny');
  assert.equal(scheduler.select({ requestId: 'r9', accountRef: 'a9' }).decision, 'deny');
});

test('idle accounts go dormant, release slots and wake on a real request', () => {
  let now = 1_000_000;
  const scheduler = new Scheduler(config({ nodes: [node('c1', 'cold')] }), () => now);
  scheduler.select({ requestId: 'r1', accountRef: 'acct-a' });
  scheduler.release('r1');
  assert.equal(scheduler.stats().coldReserved, 1);
  now += 900_001;
  assert.deepEqual(scheduler.sweep(), ['acct-a']);
  assert.equal(scheduler.stats().coldReserved, 0);
  assert.equal(scheduler.stats().dormantAccounts, 1);
  // 休眠后真实请求唤醒并重新分配。
  const result = scheduler.select({ requestId: 'r2', accountRef: 'acct-a' });
  assert.equal(result.decision, 'route');
  assert.equal(scheduler.stats().dormantAccounts, 0);
});

test('busy accounts are not swept while a request is in flight', () => {
  let now = 1_000_000;
  const scheduler = new Scheduler(config(), () => now);
  scheduler.select({ requestId: 'r1', accountRef: 'acct-a' });
  now += 900_001;
  assert.deepEqual(scheduler.sweep(), []);
  assert.equal(scheduler.stats().dormantAccounts, 0);
});

test('retries exclude nodes already offered for the same request', () => {
  const scheduler = new Scheduler(config({ nodes: [node('n1'), node('n2'), node('n3')] }));
  scheduler.select({ requestId: 'r1', accountRef: 'acct-a' });
  const retry = scheduler.select({ requestId: 'r1', accountRef: 'acct-a', attempt: 2 });
  const offered = new Set(retry.candidates.map((item) => item.nodeId));
  assert.equal(offered.has('n1'), false);
  assert.equal(retry.decision, 'route');
});

test('no available candidate is a deny, never a silent direct fallback', () => {
  const scheduler = new Scheduler(config({ nodes: [node('n1')] }));
  scheduler.select({ requestId: 'r1', accountRef: 'acct-a' });
  const denied = scheduler.select({ requestId: 'r1', accountRef: 'acct-a', attempt: 2 });
  assert.equal(denied.decision, 'deny');
  assert.equal(denied.reason, 'no_candidate');
});


test('nodesFile merges generated subscription nodes', () => {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'route-nodes-'));
  const file = path.join(dir, 'generated.json');
  writeFileSync(file, JSON.stringify({ nodes: [node('sub-1', 'cold', { group: 'sub' })] }));
  const merged = loadConfig({ nodes: [node('n1')], nodesFile: file });
  assert.equal(merged.nodes.length, 2);
  assert.equal(new Scheduler(merged).nodes.size, 2);
  const duplicate = { nodes: [node('n1')], nodesFile: file.replace('generated.json', 'dup.json') };
  writeFileSync(duplicate.nodesFile, JSON.stringify({ nodes: [node('n1')] }));
  assert.throws(() => loadConfig(duplicate), /duplicated/);
  assert.throws(() => loadConfig({ nodes: [node('n1')], nodesFile: path.join(dir, 'missing.json') }), /nodesFile/);
});

test('config validation rejects unsafe shapes', () => {
  assert.throws(() => loadConfig(null));
  assert.throws(() => loadConfig({ nodes: [] }));
  assert.throws(() => loadConfig({ nodes: [{ id: 'x', protocol: 'ftp', host: 'h', port: 1 }] }));
  assert.throws(() => loadConfig({ nodes: [node('a'), node('a')] }));
  assert.throws(() => loadConfig({ nodes: [node('a')], accounts: [{ ref: 'r', priority: '9' }] }));
});

test('http contract: auth, select/release, size and route guards', async () => {
  const scheduler = new Scheduler(config());
  const server = createServer(scheduler, 'fixture-token');
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  const call = (path, body, token = 'fixture-token') => fetch(`${base}${path}`, {
    method: body === undefined ? 'GET' : 'POST',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  try {
    assert.equal((await call('/route/select', { requestId: 'x' }, 'wrong')).status, 401);
    assert.equal((await call('/nope', {})).status, 404);
    const selected = await call('/route/select', { requestId: 'req-http', accountRef: 'acct-a' });
    assert.equal(selected.status, 200);
    const payload = await selected.json();
    assert.equal(payload.decision, 'route');
    const released = await call('/route/release', { requestId: 'req-http' });
    assert.deepEqual(await released.json(), { ok: true, released: true });
    const health = await call('/health');
    assert.equal((await health.json()).ok, true);
    const oversized = await fetch(`${base}/route/select`, {
      method: 'POST', headers: { authorization: 'Bearer fixture-token' }, body: 'x'.repeat(70_000),
    });
    assert.equal(oversized.status, 413);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});