import assert from 'node:assert/strict';
import test from 'node:test';
import { buildQuery, checkBase, fetchPage, pageWindow, projectRow } from '../panel.mjs';

const row = {
  rowId: 7, id: 'req-1', ts: 1760000000000, model: 'm', provider: 'workbuddy', status: 200,
  durationMs: 12, firstResponseMs: 5, promptTokens: 10, completionTokens: 2, totalTokens: 12,
  credit: 0.375, creditSource: 'reported', costUsd: null, isTest: false,
  raw: '{"messages":[{"content":"private"}]}', headers: { authorization: 'secret' },
};

test('query keeps the allowlist and clamps the page size', () => {
  assert.equal(buildQuery({}), '');
  assert.equal(buildQuery({ limit: 500 }), 'limit=200');
  assert.equal(buildQuery({ from: 1, to: 2, offset: 0, view: 'list', completedOnly: true }),
    'from=1&to=2&offset=0&completedOnly=1&view=list');
  assert.equal(buildQuery({ completedOnly: false }), 'completedOnly=0');
});

test('query rejects unknown, negative and malformed values', () => {
  for (const bad of [{ raw: '1' }, { limit: 0 }, { offset: -1 }, { from: 1.5 },
    { status: 99 }, { status: '200' }, { provider: '' }, { provider: 'a\u0001b' },
    { completedOnly: 'yes' }, { view: 'full' }]) {
    assert.throws(() => buildQuery(bad));
  }
});

test('projection drops raw payloads and credentials', () => {
  const out = projectRow(row);
  assert.equal(out.raw, undefined);
  assert.equal(out.headers, undefined);
  assert.equal(out.credit, 0.375);
  assert.equal(out.creditSource, 'reported');
  assert.equal(out.rowId, 7);
  assert.deepEqual(Object.keys(out).sort(), [
    'completionTokens', 'costUsd', 'credit', 'creditSource', 'durationMs', 'firstResponseMs',
    'id', 'isTest', 'model', 'promptTokens', 'provider', 'rowId', 'status', 'totalTokens', 'ts']);
});

test('projection normalises unsafe scalars', () => {
  const out = projectRow({ model: 'a\u0000b\u007fc', provider: 'x'.repeat(200), status: Number.NaN,
    credit: Number.POSITIVE_INFINITY, ts: '1760000000000' });
  assert.equal(out.model, 'abc');
  assert.equal(out.provider.length, 120);
  assert.equal(out.status, null);
  assert.equal(out.credit, null);
  assert.equal(out.ts, '1760000000000');
  assert.throws(() => projectRow(null));
});

test('page window is bounded', () => {
  assert.deepEqual(pageWindow(0, 50, 0), { page: 1, pages: 1, offset: 0, limit: 50, hasPrev: false, hasNext: false });
  assert.deepEqual(pageWindow(120, 50, 100), { page: 3, pages: 3, offset: 100, limit: 50, hasPrev: true, hasNext: false });
  assert.equal(pageWindow(120, 50, 999).page, 3);
  for (const bad of [[-1, 50, 0], [1, 0, 0], [1, 50, -1]]) assert.throws(() => pageWindow(...bad));
});

test('base url policy', () => {
  assert.equal(checkBase('https://panel.example/base').origin, 'https://panel.example');
  assert.equal(checkBase('http://127.0.0.1:3065').port, '3065');
  for (const bad of ['http://panel.example', 'ftp://panel.example', 'https://user:pw@panel.example',
    'https://panel.example/?a=1', 'https://panel.example/#x', 'not a url']) {
    assert.throws(() => checkBase(bad));
  }
});

test('fetch sends the token only as a header and projects rows', async () => {
  let seen;
  const fake = async (url, init) => {
    seen = { url, init };
    return { ok: true, status: 200, url, json: async () => ({ success: true, data: { entries: [row], total: 1, matched: 1 } }) };
  };
  const page = await fetchPage({ baseUrl: 'https://panel.example/prefix', token: 'tok-synthetic',
    query: buildQuery({ limit: 10, view: 'list' }), fetchImpl: fake });
  assert.equal(seen.url, 'https://panel.example/prefix/api/stats/requests?limit=10&view=list');
  assert.equal(seen.init.headers.Authorization, 'Bearer tok-synthetic');
  assert.equal(seen.init.redirect, 'follow');
  assert.ok(!seen.url.includes('tok-synthetic'));
  assert.equal(page.entries[0].raw, undefined);
  assert.equal(page.matched, 1);
});

test('fetch refuses failures without echoing bodies or the token', async () => {
  const fail = async (url) => ({ ok: false, status: 403, url, json: async () => ({ secret: 'SYNTHETIC' }) });
  await assert.rejects(fetchPage({ baseUrl: 'https://panel.example', token: 'tok', fetchImpl: fail }),
    (error) => error.message === '接口返回 HTTP 403');

  const cross = async (url) => ({ ok: true, status: 200, url: 'https://evil.example/x',
    json: async () => ({ success: true, data: { entries: [], total: 0 } }) });
  await assert.rejects(fetchPage({ baseUrl: 'https://panel.example', token: 'tok', fetchImpl: cross }),
    /跨源/);

  const bad = async (url) => ({ ok: true, status: 200, url, json: async () => ({ success: false }) });
  await assert.rejects(fetchPage({ baseUrl: 'https://panel.example', token: 'tok', fetchImpl: bad }),
    /stats 成功信封/);
});

test('fetch requires a token and never puts it in the query', async () => {
  await assert.rejects(fetchPage({ baseUrl: 'https://panel.example', token: '', fetchImpl: async () => ({}) }),
    /访问令牌/);
});