/** 合成夹具；不连真实网关、不读凭据、不写任何文件。 */
'use strict';

const assert = require('node:assert/strict');
const http = require('node:http');
const { test } = require('node:test');

const { optionsFor, run, collect, beijingToday, OverlayError } = require('../overlay.js');

const DAY = '2026-11-29';
const NOW = Date.UTC(2026, 10, 29, 4, 0, 0);

function summary(providers, day = DAY) {
  return { range: 'custom', startDate: day, endDate: day, overview: {}, providers, heatmap: [] };
}

function provider(id, requests = 10, tokens = 1000, costUsd = 0.5, unpricedRequests = 0) {
  return { provider: id, requests, tokens, costUsd, unpricedRequests };
}

function account(id, providerId) {
  return { id, provider: providerId, name: `fixture-${id}` };
}

function reading(overrides = {}) {
  return {
    id: 'a1',
    usage: {
      spentToday: 1.25,
      spentTodayComplete: true,
      raw: { ledgerDay: { day: DAY } },
    },
    lastSuccessAt: NOW - 1_000,
    ...overrides,
  };
}

async function serve(responses) {
  const seen = [];
  const server = http.createServer((req, res) => {
    seen.push({ path: req.url, headers: req.headers });
    const entry = responses[req.url.split('?')[0]];
    if (!entry) { res.writeHead(404).end(); return; }
    if (entry.type === 'redirect') { res.writeHead(302, { location: 'http://127.0.0.1:1/' }).end(); return; }
    if (entry.type === 'html') { res.writeHead(200, { 'content-type': 'text/html' }).end('<html>'); return; }
    if (entry.type === 'status') { res.writeHead(entry.status, { 'content-type': 'application/json' }).end('{}'); return; }
    if (entry.type === 'oversized') {
      res.writeHead(200, { 'content-type': 'application/json', 'content-length': String(9 * 1024 * 1024) }).end('{}');
      return;
    }
    const body = JSON.stringify(entry.body);
    res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' }).end(body);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  return { url: `http://127.0.0.1:${port}`, seen, close: () => new Promise((resolve) => server.close(resolve)) };
}

function base(summaryBody, accountsBody, snapshotBody) {
  return {
    '/api/stats/summary': { body: summaryBody },
    '/api/accounts': { body: accountsBody },
    '/api/accounts/usage/snapshot': { body: snapshotBody },
  };
}

async function withServer(responses, fn) {
  const server = await serve(responses);
  try { return await fn(server); } finally { await server.close(); }
}

test('options: strict url, date and auth pairing', () => {
  assert.equal(optionsFor(['--url', 'http://127.0.0.1:3065']).date, beijingToday());
  for (const bad of ['http://127.0.0.1:3065/api', 'http://user:pw@127.0.0.1:3065',
    'http://127.0.0.1:3065/?x=1', 'ftp://127.0.0.1', 'not-a-url']) {
    assert.throws(() => optionsFor(['--url', bad]), OverlayError, bad);
  }
  assert.throws(() => optionsFor(['--url', 'http://127.0.0.1:3065', '--date', '2026-02-30']), OverlayError);
  assert.throws(() => optionsFor(['--url', 'http://127.0.0.1:3065', '--auth-header', 'x-api-key']), OverlayError);
  assert.throws(() => optionsFor(['--url', 'http://127.0.0.1:3065', '--url', 'http://127.0.0.1:3065']), OverlayError);
  assert.throws(() => optionsFor(['--url', 'http://127.0.0.1:3065', '--timeout', '0']), OverlayError);
  assert.throws(() => optionsFor(['--url', 'http://127.0.0.1:3065', '--auth-header', 'cookie']), OverlayError);
  assert.equal(optionsFor(['--url', 'http://127.0.0.1:3065', '--date', DAY]).date, DAY);
});

test('happy path: bills summed per provider and request estimates kept apart', async () => {
  const responses = base(
    summary([provider('workbuddy', 10, 1000, 0.5, 1)]),
    { accounts: [account('a1', 'workbuddy'), account('a2', 'workbuddy')] },
    { results: [reading(), reading({ id: 'a2', usage: { spentToday: 0.75, spentTodayComplete: true, raw: { ledgerDay: { day: DAY } } } })] },
  );
  await withServer(responses, async (server) => {
    const report = await run(optionsFor(['--url', server.url, '--date', DAY]), {}, NOW);
    assert.equal(report.totals.complete, true);
    assert.equal(report.totals.reported, 2);
    assert.equal(report.totals.spentToday, 2);
    const row = report.providers.find((item) => item.provider === 'workbuddy');
    assert.deepEqual(row.requestStats, { requests: 10, tokens: 1000, costUsd: 0.5, unpricedRequests: 1 });
    assert.equal(row.spentToday, 2);
  });
});

test('stale, incomplete, wrong-day and invalid readings are skipped not zeroed', async () => {
  const responses = base(
    summary([provider('workbuddy')]),
    { accounts: [account('a1', 'workbuddy'), account('a2', 'workbuddy'), account('a3', 'workbuddy'), account('a4', 'workbuddy'), account('a5', 'workbuddy')] },
    { results: [
      reading({ lastSuccessAt: NOW - 11 * 60_000 }),
      reading({ id: 'a2', usage: { spentToday: 9, spentTodayComplete: false, raw: { ledgerDay: { day: DAY } } } }),
      reading({ id: 'a3', usage: { spentToday: 9, spentTodayComplete: true, raw: { ledgerDay: { day: '2026-11-28' } } } }),
      reading({ id: 'a4', usage: { spentToday: -1, spentTodayComplete: true, raw: { ledgerDay: { day: DAY } } } }),
      reading({ id: 'a5', lastSuccessAt: NOW + 120_000 }),
    ] },
  );
  await withServer(responses, async (server) => {
    const report = await run(optionsFor(['--url', server.url, '--date', DAY]), {}, NOW);
    assert.equal(report.totals.reported, 0);
    assert.equal(report.totals.spentToday, null);
    assert.equal(report.totals.complete, false);
    const row = report.providers[0];
    assert.deepEqual(row.skipped, { stale: 2, incomplete: 1, wrongDay: 1, invalid: 1 });
  });
});

test('unattributed readings never get guessed into a provider', async () => {
  const responses = base(
    summary([provider('workbuddy')]),
    { accounts: [account('a1', 'workbuddy')] },
    { results: [reading({ id: 'ghost' })] },
  );
  await withServer(responses, async (server) => {
    const report = await run(optionsFor(['--url', server.url, '--date', DAY]), {}, NOW);
    assert.equal(report.totals.unattributed, 1);
    assert.equal(report.totals.complete, false);
    assert.equal(report.totals.spentToday, null);
    assert.equal(report.providers[0].reported, 0);
  });
});

test('output is an allowlist: no account ids, names or raw usage', async () => {
  const responses = base(
    summary([provider('workbuddy')]),
    { accounts: [account('secret-account-id', 'workbuddy')] },
    { results: [reading({ id: 'secret-account-id' })] },
  );
  await withServer(responses, async (server) => {
    const report = await run(optionsFor(['--url', server.url, '--date', DAY]), {}, NOW);
    const text = JSON.stringify(report);
    assert.ok(!text.includes('secret-account-id'));
    assert.ok(!text.includes('fixture-secret-account-id'));
    assert.ok(!text.includes('ledgerDay'));
    assert.deepEqual(Object.keys(report).sort(), ['date', 'providers', 'source', 'totals']);
  });
});

test('auth header only from the named env variable and never echoed', async () => {
  const responses = base(summary([]), { accounts: [] }, { results: [] });
  await withServer(responses, async (server) => {
    await run(optionsFor(['--url', server.url, '--date', DAY, '--auth-env', 'GATEWAY_TOKEN', '--auth-header', 'x-panel-token']), { GATEWAY_TOKEN: 'fixture-value' }, NOW);
    assert.equal(server.seen[0].headers['x-panel-token'], 'fixture-value');
    assert.ok(server.seen.every((entry) => entry.headers['x-panel-token'] === 'fixture-value'));
    await assert.rejects(
      run(optionsFor(['--url', server.url, '--date', DAY, '--auth-env', 'GATEWAY_TOKEN']), {}, NOW),
      (error) => error instanceof OverlayError && !error.message.includes('fixture-value'),
    );
  });
});

test('non-JSON, redirects, HTTP errors and oversized bodies are refused', async () => {
  for (const broken of [{ type: 'html' }, { type: 'redirect' }, { type: 'status', status: 500 }, { type: 'oversized' }]) {
    const responses = base(summary([], ), { accounts: [] }, { results: [] });
    responses['/api/stats/summary'] = broken;
    await withServer(responses, async (server) => {
      await assert.rejects(run(optionsFor(['--url', server.url, '--date', DAY]), {}, NOW), OverlayError);
    });
  }
});

test('summary must match the requested day and providers must be well formed', async () => {
  const mismatched = base(summary([provider('workbuddy')], '2026-11-28'), { accounts: [] }, { results: [] });
  await withServer(mismatched, async (server) => {
    await assert.rejects(run(optionsFor(['--url', server.url, '--date', DAY]), {}, NOW), OverlayError);
  });
  const duplicated = base(summary([provider('workbuddy'), provider('workbuddy')]), { accounts: [] }, { results: [] });
  await withServer(duplicated, async (server) => {
    await assert.rejects(run(optionsFor(['--url', server.url, '--date', DAY]), {}, NOW), OverlayError);
  });
  const badCount = base(summary([{ ...provider('workbuddy'), tokens: -1 }]), { accounts: [] }, { results: [] });
  await withServer(badCount, async (server) => {
    await assert.rejects(run(optionsFor(['--url', server.url, '--date', DAY]), {}, NOW), OverlayError);
  });
});

test('empty dataset is explicitly incomplete, not a complete zero', () => {
  const report = collect({
    summary: new Map(), accounts: new Map(), results: [], day: DAY, now: NOW, maxAge: 600_000,
  });
  assert.equal(report.totals.reported, 0);
  assert.equal(report.totals.spentToday, null);
  assert.equal(report.totals.complete, false);
  assert.deepEqual(report.providers, []);
});