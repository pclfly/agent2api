import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import test from 'node:test';
import { Kernel, normalizeTestTimeout, normalizeTestUrl } from '../kernel.mjs';

const MIHOMO = process.env.MIHOMO_TEST_BIN;
const SHARED_NAME = '同名 / 节点#?';

async function listen(server) {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return server.address().port;
}

// Real-kernel coverage is opt-in. The ordinary test run uses only a loopback controller.
test('Clash raw proxies block wins over clash.yaml and keeps nested options', () => {
  const work = mkdtempSync(join(tmpdir(), 'agent2api-kernel-block-'));
  try {
    const rawFile = join(work, 'raw.bin');
    writeFileSync(rawFile, `proxies:
  - name: "Nested / Node"
    type: vless
    server: n.example.com
    port: 443
    uuid: 11111111-1111-1111-1111-111111111111
    tls: true
    network: ws
    alpn:
      - h2
      - http/1.1
    ws-opts:
      path: /custom
      headers:
        Host: cdn.example.com
`);
    writeFileSync(join(work, 'clash.yaml'), 'proxies:\n  - name: Stale\n    type: http\n    server: 127.0.0.1\n    port: 1\n');
    const kernel = Object.create(Kernel.prototype);
    const block = kernel._blockFor(rawFile);
    assert.ok(block.join('\n').includes('ws-opts:'));
    assert.ok(block.join('\n').includes('path: /custom'));
    const available = kernel.availableFor({ id: 'sub', rawFile, exclude: [], disabled: [], listen: [] });
    assert.deepEqual(available.map((item) => item.name), ['Nested / Node']);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
});

test('test settings validate and drive healthcheck URL and timeout', async () => {
  const work = mkdtempSync(join(tmpdir(), 'agent2api-kernel-settings-'));
  const calls = [];
  const controller = createServer((req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    calls.push({ url: url.searchParams.get('url'), timeout: url.searchParams.get('timeout') });
    res.end('{"delay":42}');
  });
  const port = await listen(controller);
  const kernel = new Kernel({
    dataDir: work,
    settings: { testUrl: 'http://probe.example/generate_204', testTimeoutMs: 1200 },
    getSubscriptions: () => [],
  });
  try {
    const saved = kernel.saveSettings({ testUrl: 'https://probe.example/204', testTimeoutMs: 2500 });
    assert.equal(saved.testUrl, 'https://probe.example/204');
    assert.equal(saved.testTimeoutMs, 2500);
    assert.equal(kernel.status().testUrl, 'https://probe.example/204');
    assert.throws(() => kernel.saveSettings({ testUrl: 'ftp://probe.example/204' }), /测速地址/);
    assert.throws(() => kernel.saveSettings({ testUrl: 'https://u:p@probe.example/204' }), /测速地址/);
    assert.throws(() => kernel.saveSettings({ testTimeoutMs: 500 }), /测速超时/);
    assert.equal(normalizeTestUrl('bad'), 'http://www.gstatic.com/generate_204');
    assert.equal(normalizeTestTimeout('bad'), 5000);

    writeFileSync(kernel.stateFile, JSON.stringify({ controllerPort: port, secret: 'synthetic', listeners: [] }));
    kernel.running = () => true;
    const result = await kernel.testByName('sub-a', 'node');
    assert.deepEqual(result, { ok: true, ms: 42 });
    assert.deepEqual(calls, [{ url: 'https://probe.example/204', timeout: '2500' }]);
  } finally {
    await new Promise((resolve) => controller.close(resolve));
    rmSync(work, { recursive: true, force: true });
  }
});

test('uses provider-specific health checks for same-name nodes without listeners or selector changes', { timeout: 20_000 }, async (t) => {
  if (!MIHOMO) return t.skip('set MIHOMO_TEST_BIN to run with a local Mihomo v1.19.33');

  const work = mkdtempSync(join(tmpdir(), 'agent2api-kernel-delay-'));
  const resources = [];
  const touched = new Map();
  const upgraded = new Set();
  const kernel = new Kernel({
    dataDir: work,
    settings: { path: MIHOMO, portBase: 1024, portEnd: 1025 },
    getSubscriptions: () => subscriptions,
  });
  const subscriptions = [];
  const addNode = async (id, name, behavior, credentials = false) => {
    const proxy = createServer();
    proxy.on('connect', (_request, socket) => {
      upgraded.add(socket);
      socket.on('error', () => {});
      socket.once('close', () => upgraded.delete(socket));
      touched.set(id, (touched.get(id) || 0) + 1);
      assert.equal(_request.url, 'www.gstatic.com:80');
      if (behavior === 'refuse') { socket.destroy(); return; }
      socket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
      if (behavior === 'hang') return;
      socket.once('data', () => socket.end('HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n'));
    });
    resources.push(proxy);
    const port = await listen(proxy);
    const rawFile = join(work, `${id}.yaml`);
    const auth = credentials ? '    username: synthetic-user\n    password: synthetic-secret\n' : '';
    writeFileSync(rawFile, `proxies:
  - name: ${JSON.stringify(name)}
    type: http
    server: 127.0.0.1
    port: ${port}
${auth}`);
    subscriptions.push({ id, rawFile, listen: [], exclude: [] });
  };
  const exit = () => new Promise((resolve) => {
    if (!kernel.child || kernel.child.exitCode !== null) return resolve();
    kernel.child.once('exit', resolve);
    kernel.stop();
  });
  try {
    await addNode('sub-a', SHARED_NAME, 'ok', true);
    await addNode('sub-b', SHARED_NAME, 'refuse');
    await addNode('sub-c', 'Offline', 'refuse');
    await addNode('sub-d', 'Slow', 'hang');

    await kernel.start();
    assert.deepEqual(kernel.listenersFor('sub-a'), [], 'the fixture nodes must not have local listeners');
    assert.deepEqual(kernel.listenersFor('sub-b'), [], 'the fixture nodes must not have local listeners');
    const config = readFileSync(kernel.configFile, 'utf8');
    assert.equal(config.includes('wbtest'), false, 'no mutable shared test selector/listener is generated');

    const results = await Promise.all([
      kernel.testByName('sub-a', SHARED_NAME),
      kernel.testByName('sub-b', SHARED_NAME),
    ]);
    assert.ok(results[0].ok && Number.isFinite(results[0].ms), JSON.stringify(results));
    assert.equal(results[1].ok, false, 'same-name nodes in different providers retain their own outcomes');
    assert.equal(touched.get('sub-a'), 1);
    assert.equal(touched.get('sub-b'), 1);
    assert.equal(touched.has('sub-c'), false);
    assert.equal(touched.has('sub-d'), false);
    assert.deepEqual(subscriptions.map(({ id, listen }) => [id, listen]), [
      ['sub-a', []], ['sub-b', []], ['sub-c', []], ['sub-d', []],
    ], 'testing must preserve subscription selection settings');

    const offline = await kernel.testByName('sub-c', 'Offline');
    assert.equal(offline.ok, false);
    assert.match(offline.error, /连接失败|不可达|超时/);
    assert.equal(offline.error.includes('synthetic-secret'), false);

    const missing = await kernel.testByName('sub-absent', SHARED_NAME);
    assert.equal(missing.ok, false);
    assert.match(missing.error, /未找到/);

    const slowStarted = Date.now();
    const slow = await kernel.testByName('sub-d', 'Slow');
    assert.equal(slow.ok, false);
    assert.ok(Date.now() - slowStarted < 6_500, `health check exceeded the 6-second wall bound (${Date.now() - slowStarted}ms)`);
    assert.equal(slow.error.includes('synthetic-secret'), false);
  } finally {
    await exit();
    kernel.stop = () => {}; // The test child has exited; do not consult its saved pid on process exit.
    for (const socket of upgraded) socket.destroy();
    for (const server of resources) {
      server.closeAllConnections?.();
      await new Promise((resolve) => server.close(resolve));
    }
    rmSync(work, { recursive: true, force: true });
  }
});

test('testByName propagates cancellation, bounds wall time, and releases HTTP requests', { timeout: 10_000 }, async () => {
  const work = mkdtempSync(join(tmpdir(), 'agent2api-delay-abort-'));
  const sockets = new Set();
  const api = createServer((_request, response) => {
    const socket = response.socket;
    sockets.add(socket);
    socket.once('close', () => sockets.delete(socket));
    response.writeHead(200);
    const timer = setInterval(() => response.write(' '), 90);
    socket.once('close', () => clearInterval(timer));
  });
  const port = await listen(api);
  const kernel = Object.create(Kernel.prototype);
  kernel.stateFile = join(work, 'state.json');
  kernel.running = () => true;
  writeFileSync(kernel.stateFile, JSON.stringify({ controllerPort: port, secret: 'synthetic-secret' }));
  try {
    const controller = new AbortController();
    const cancelledPromise = kernel.testByName('sub-a', 'node', { signal: controller.signal });
    await once(api, 'request');
    controller.abort(new Error('do not echo this reason'));
    const cancelled = await cancelledPromise;
    assert.equal(cancelled.ok, false);
    assert.equal(cancelled.error, '测速已取消');
    assert.equal(cancelled.error.includes('do not echo'), false);
    await sleep(80);
    assert.equal(sockets.size, 0);

    const started = Date.now();
    const timedOut = await kernel.testByName('sub-a', 'node');
    assert.equal(timedOut.ok, false);
    assert.match(timedOut.error, /6 秒/);
    assert.ok(Date.now() - started < 6_500);
    await sleep(80);
    assert.equal(sockets.size, 0);
  } finally {
    api.closeAllConnections?.();
    await new Promise((resolve) => api.close(resolve));
    rmSync(work, { recursive: true, force: true });
  }
});

test('GET encodes each provider/node pair, fixes the destination, and never relays controller bodies', async () => {
  const work = mkdtempSync(join(tmpdir(), 'agent2api-delay-route-'));
  const calls = [];
  const server = createServer((req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    calls.push({ method: req.method, path: url.pathname, url: url.searchParams.get('url'), timeout: url.searchParams.get('timeout') });
    assert.equal(req.headers.authorization, 'Bearer synthetic');
    if (url.pathname.includes('/p_good/')) return res.end('{"delay":37}');
    if (url.pathname.includes('/p_large/')) return res.end('x'.repeat(5000));
    if (url.pathname.includes('/p_invalid/')) return res.end('{"delay":"bogus"}');
    res.writeHead(503).end('synthetic-secret: private controller details');
  });
  const port = await listen(server);
  const kernel = Object.create(Kernel.prototype);
  kernel.stateFile = join(work, 'state.json');
  kernel.running = () => true;
  writeFileSync(kernel.stateFile, JSON.stringify({ controllerPort: port, secret: 'synthetic', listeners: [] }));
  try {
    const ids = ['good', 'broken', 'invalid', 'large'];
    const results = await Promise.all(ids.map((id) => kernel.testByName(id, SHARED_NAME, { url: 'http://invalid.example/' })));
    assert.deepEqual(results[0], { ok: true, ms: 37 });
    for (const result of results.slice(1)) {
      assert.equal(result.ok, false);
      assert.equal(result.ms, 0);
      assert.ok(result.error && !result.error.includes('synthetic-secret'));
    }
    assert.equal(calls.length, ids.length);
    assert.deepEqual(calls.map(({ path }) => path).sort(), ids.map((id) => `/providers/proxies/p_${id}/${encodeURIComponent(SHARED_NAME)}/healthcheck`).sort());
    assert.ok(calls.every((call) => call.method === 'GET' && call.url === 'http://www.gstatic.com/generate_204' && call.timeout === '5000'));
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(work, { recursive: true, force: true });
  }
});
