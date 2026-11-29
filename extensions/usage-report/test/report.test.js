'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { Readable } = require('node:stream');
const { spawn } = require('node:child_process');
const { optionsFor, origin, scanExport, decode } = require('../report.js');

const script = path.resolve(__dirname, '..', 'report.js');
const windowArgs = ['--start', '100', '--end', '200'];
const marker = 'private-field-for-offline-test';
const envName = 'USAGE_REPORT_TEST_INPUT';
// These are synthetic in-memory objects, not captured server data.
const record = (ts, fields = {}) => ({ id: `synth-${ts}`, ts, provider: 'workbuddy', isTest: false,
  status: 200, error: null, credit: null, totalTokens: 3, ...fields });
const page = (entries, counts = {}) => ({ entries, total: entries.length, matched: entries.length,
  running: entries.filter((r) => r.status === 0).length, ...counts });
const envelope = (data) => ({ success: true, data });
const offline = (input, ...args) => scanExport(input, optionsFor(['--stdin', ...windowArgs, ...args]));
const metric = (rows, zeroRows, sum) => ({ rows, zeroRows, sum });
const by = (report, name) => report.providers.find((p) => p.provider === name);

function exec(args, input, extra = {}) {
  // Do not inherit proxy credentials, local user secrets, NODE_OPTIONS or log settings.
  const env = { ...(process.env.SystemRoot && { SystemRoot: process.env.SystemRoot }), ...extra };
  return new Promise((resolve, reject) => {
    const p = spawn(process.execPath, [script, ...args], { cwd: path.dirname(script), env, stdio: 'pipe' });
    const out = [], err = [];
    p.stdout.on('data', (b) => out.push(b)); p.stderr.on('data', (b) => err.push(b));
    p.on('error', reject);
    p.once('close', (code) => resolve({ code, out: Buffer.concat(out).toString(), err: Buffer.concat(err).toString() }));
    p.stdin.on('error', () => {});
    p.stdin.end(input === undefined ? undefined : typeof input === 'string' ? input : JSON.stringify(input));
  });
}
async function fake(t, handler) {
  const requests = [];
  const s = http.createServer((req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    requests.push({ method: req.method, path: url.pathname, params: Object.fromEntries(url.searchParams), headers: req.headers });
    handler(res, requests.length - 1, url);
  });
  s.listen(0, '127.0.0.1'); await once(s, 'listening');
  t.after(() => new Promise((resolve) => { s.close(resolve); s.closeAllConnections(); }));
  return { base: `http://127.0.0.1:${s.address().port}`, requests };
}
const json = (res, value) => { res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' }); res.end(JSON.stringify(value)); };
const noDisclosure = (r) => { assert.ok(!r.err.includes(marker) && !r.out.includes(marker)); };

test('1708c93f: cost, reported, estimate, blank/other source, NULL and zero are different', () => {
  const r = offline(envelope(page([
    record(119, { credit: 0.1, creditSource: 'reported' }), record(118, { credit: 0.2, creditSource: 'reported' }),
    record(117, { credit: 0, creditSource: 'reported' }), record(116, { credit: 0.00000000000007, creditSource: 'estimate' }),
    record(115, { credit: 1.25, creditSource: 'cost' }), record(114, { credit: 0, creditSource: '' }),
    record(113, { credit: 9, creditSource: 'ledger' }), record(112, { credit: null, creditSource: '' }),
  ])));
  assert.equal(r.completeness.complete, true);
  assert.equal(r.completeness.weakIdentityRows, 8);
  const p = by(r, 'workbuddy');
  assert.deepEqual(p.nativeCredit, metric(3, 1, '0.3'));
  assert.deepEqual(p.estimatedNativeCredit, metric(1, 0, '0.00000000000007'));
  assert.deepEqual(p.upstreamUsd, metric(1, 0, '1.25'));
  assert.deepEqual(p.unknownCredit, metric(2, 1, null));
  assert.deepEqual(p.pricedUsd, metric(0, 0, null));
  assert.equal(p.missingCreditRows, 1);
  assert.deepEqual(r.total.nativeCredit, metric(3, 1, null));
});

test('3.6.1: untagged credit stays unknown; prices are USD estimates even if displayed in CNY', () => {
  const data = { ...page([
    record(119, { rowId: 9, provider: 'cline-free', credit: 12, costUsd: 0.03, costPriced: true, priceSource: 'custom' }),
    record(118, { rowId: 8, id: '', provider: 'cline-free', credit: 0, costUsd: 0, costPriced: true }),
    record(117, { rowId: 7, provider: 'cline-free', credit: null, costUsd: null, costPriced: false }),
  ]), currency: 'CNY', exchangeRate: 7 };
  const r = offline(data); const p = by(r, 'cline-free');
  assert.equal(r.completeness.complete, true);
  assert.deepEqual(p.upstreamUsd, metric(0, 0, null));
  assert.deepEqual(p.nativeCredit, metric(0, 0, null));
  assert.deepEqual(p.unknownCredit, metric(2, 1, null));
  assert.deepEqual(p.pricedUsd, metric(2, 1, '0.03'));
  assert.equal(p.missingPricedUsdRows, 1); assert.equal(p.missingCreditRows, 1);
});

test('explicit upstream USD and model-pricing USD can coexist on the same row', () => {
  const r = offline(page([record(110, { creditSource: 'cost', credit: 2.5, costUsd: 0.04, costPriced: true })]));
  assert.deepEqual(r.total.upstreamUsd, metric(1, 0, '2.5')); assert.deepEqual(r.total.pricedUsd, metric(1, 0, '0.04'));
});

test('native units are only summed within their own provider; unknown provider never pools native units', () => {
  const r = offline(page([
    record(113, { provider: 'workbuddy', credit: 5, creditSource: 'reported' }),
    record(112, { provider: 'loomy', credit: 7, creditSource: 'reported' }),
    record(111, { provider: '', credit: 3, creditSource: 'reported' }),
  ]));
  assert.deepEqual(r.total.nativeCredit, metric(3, 0, null));
  assert.deepEqual(by(r, 'workbuddy').nativeCredit, metric(1, 0, '5'));
  assert.deepEqual(by(r, 'loomy').nativeCredit, metric(1, 0, '7'));
  assert.deepEqual(by(r, null).nativeCredit, metric(1, 0, null));
});

test('completion is status != 0; a 2xx with a non-null error is a failure; explicitly measured failed calls retain pricing', () => {
  const r = offline(page([record(116, { status: 0, credit: 200, costUsd: 250, phase: 'streaming' }),
    record(115, { status: 200, error: '', totalTokens: 0 }), record(114, { status: 204, phase: 'connecting' }),
    record(113, { status: 502, error: marker, costUsd: 0.02, costPriced: true }),
    record(112, { status: 200, error: marker, totalTokens: 0 })]));
  assert.equal(r.total.completed, 4); assert.equal(r.total.success, 1); assert.equal(r.total.failure, 3);
  assert.equal(r.completeness.excludedRunning, 1); assert.equal(r.total.missingCreditRows, 4);
  assert.deepEqual(r.total.pricedUsd, metric(1, 0, '0.02'));
  assert.deepEqual(r.total.totalTokens, metric(4, 2, '6'));
  assert.ok(!JSON.stringify(r).includes(marker));
});

test('export filters [start,end), multiple providers and production locally', () => {
  const r = offline(page([record(200), record(150, { isTest: true }), record(149, { provider: 'accio' }),
    record(101, { provider: 'loomy' }), record(100), record(99)]), '--production-only', '--provider', 'workbuddy', '--provider', 'loomy');
  assert.equal(r.total.completed, 2); assert.equal(r.completeness.outsideWindow, 2);
  assert.equal(r.completeness.excludedTests, 1); assert.equal(r.completeness.excludedProvider, 1);
  assert.equal(r.completeness.complete, true);
  assert.deepEqual(r.window, { startInclusiveMs: 100, endExclusiveMs: 200 });
});

test('missing test flag under production-only cannot be certified', () => {
  const r = offline(page([record(110, { isTest: undefined })]), '--production-only');
  assert.equal(r.total.completed, 0); assert.ok(r.completeness.reasons.includes('no_test_flag'));
});

test('two same-ms physical rows with the same id are distinct, but repeated rowId is not counted twice', () => {
  const a = record(123, { rowId: 5, id: 'common' }), b = record(123, { rowId: 4, id: 'common' });
  const c = record(122, { rowId: 3, id: 'common' });
  const r = offline([page([a,b], { total: 8, matched: 4 }), page([b,c], { total: 8, matched: 4 })]);
  assert.equal(r.total.completed, 3); assert.equal(r.completeness.duplicatesOrCollisions, 1);
  assert.ok(r.completeness.drift); assert.ok(r.completeness.reasons.includes('duplicate_or_ambiguous_id'));
});

test('legacy uses id+ts: no dedup by time or id alone, no guess when both identity forms are absent', () => {
  const r = offline(page([record(125, { id: 'x' }), record(125, { id: 'y' }), record(124, { id: 'x' }),
    record(124, { id: 'x', credit: 3, creditSource: 'cost' }), record(123, { id: '' })]));
  assert.equal(r.total.completed, 3); assert.equal(r.completeness.withoutIdentity, 1);
  assert.equal(r.completeness.duplicatesOrCollisions, 1); assert.ok(r.completeness.reasons.includes('no_identity'));
  assert.deepEqual(r.total.upstreamUsd, metric(0, 0, null));
});

test('a full and lightweight export cannot double count an apparent physical row', () => {
  const f = record(140), l = { ...f, rowId: 21 };
  for (const rows of [[f,l], [l,f]]) {
    const r = offline(page(rows)); assert.equal(r.total.completed, 1); assert.ok(!r.completeness.complete);
  }
});

test('changing counters, inverted timestamps and order of tied rowIds are observable drift', () => {
  const r = offline([page([record(120, { rowId: 2 })], { total: 4, matched: 3 }),
    page([record(121, { rowId: 1 }), record(121, { rowId: 3 })], { total: 5, matched: 3 })]);
  assert.ok(r.completeness.reasons.includes('counts_changed')); assert.ok(r.completeness.reasons.includes('order_changed'));
  assert.equal(r.completeness.complete, false);
});

test('missing tail in a multi-page export and mismatched running count stay incomplete', () => {
  const r = offline([page([record(120)], { total: 20, matched: 4 }), page([record(119)], { total: 20, matched: 4 })]);
  assert.ok(r.completeness.reasons.includes('matched_not_covered'));
  const s = offline(page([record(120)], { running: 1 })); assert.ok(s.completeness.reasons.includes('running_count_mismatch'));
});

test('row and page caps apply to export and are conservative even on an exact boundary', () => {
  const data = [page([record(130), record(129)], { total: 4, matched: 4 }), page([record(128), record(127)], { total: 4, matched: 4 })];
  const a = offline(data, '--max-rows', '3'); assert.equal(a.completeness.scanned, 3); assert.ok(a.completeness.reasons.includes('row_limit'));
  const b = offline(data, '--max-pages', '1'); assert.equal(b.completeness.pages, 1); assert.ok(b.completeness.reasons.includes('page_limit'));
  const c = offline(data, '--max-rows', '4'); assert.equal(c.total.completed, 4); assert.equal(c.completeness.complete, false);
});

test('valid empty set differs from empty input, wrong schema, contradictory counters or failure envelopes', () => {
  const e = offline(envelope(page([]))); assert.equal(e.completeness.complete, true); assert.deepEqual(e.total.pricedUsd, metric(0, 0, null));
  for (const bad of [[], null, { entries: [] }, { data: page([]) }, { success: false, data: page([]) },
    { ...page([]), error: marker }, envelope({ ...page([]), error: marker }), { success: true },
    page([], { total: 1, matched: 2 }), page([], { running: 1 }), page([], { total: '0' }),
    [page([]), { success: false, error: marker }]]) assert.throws(() => offline(bad));
});

test('malformed scalars and integer precision loss are rejected, not rounded into zero', () => {
  for (const patch of [{ credit: '0' }, { credit: -1 }, { credit: false }, { costUsd: Infinity }, { costPriced: false, costUsd: 9 },
    { provider: {} }, { rowId: '23' }, { rowId: 0 }, { rowId: 2**53 }, { ts: 123.5 }, { status: null }, { isTest: 'false' },
    { totalTokens: 2**53 }, { error: {} }]) assert.throws(() => offline(page([record(120, patch)])));
});

test('all output is an allowlisted projection, including provider aliases for private strings', async () => {
  const secret = { id: marker, provider: `${marker}@invalid`, providerLabel: marker, error: marker,
    accountId: marker, accountName: marker, apiKeyId: marker, apiKeyName: marker, model: marker,
    attemptDetails: [{ account: marker }], clientEvidence: { userAgent: marker }, requestBody: marker,
    responseBody: marker, priceSource: marker, creditSource: marker, credit: 4 };
  const result = await exec(['--stdin', ...windowArgs], envelope(page([record(130, secret),
    record(129, { provider: 'custom-second' }), record(128, { provider: `${marker}@invalid` })])));
  assert.equal(result.code, 0); assert.equal(result.err, ''); noDisclosure(result);
  const r = JSON.parse(result.out); assert.equal(by(r, 'custom#1').completed, 2); assert.equal(by(r, 'custom#2').completed, 1);
  assert.ok(!/accountName|accountId|requestBody|responseBody|attemptDetails|apiKeyId/.test(result.out));
});

test('bad origins, paths, query auth and ambiguous options fail before network access', () => {
  for (const input of ['https://127.0.0.1', 'http://host.invalid', 'http://localhost.invalid', 'http://192.0.2.1',
    'http://0.0.0.0', 'http://127.0.0.2', 'http://127.1', 'http://127.0.0.1/api/stats/requests/raw',
    'http://localhost?token=x', 'http://localhost#part', 'http://user:fake@127.0.0.1', 'http://127.0.0.1:65536']) assert.throws(() => origin(input));
  assert.deepEqual(origin('http://localhost:3065/'), { hostname: '127.0.0.1', port: 3065 });
  assert.deepEqual(origin('http://[::1]:80'), { hostname: '::1', port: 80 });
  for (const args of [[], ['--stdin', '--url', 'http://localhost'], ['--stdin', '--auth-env', envName],
    ['--stdin', '--auth-header', 'cookie'], ['--stdin', '--page-size', '501'], ['--stdin', '--start', '2', '--end', '1']]) assert.throws(() => optionsFor(args));
});

test('HTTP: fixed GET path/window, optional panel header, two pages to matched (not unfiltered total)', async (t) => {
  const entries = [record(133, { rowId: 3 }), record(132, { rowId: 2 }), record(131, { rowId: 1 })];
  const s = await fake(t, (res, _, url) => { const q = url.searchParams, off = Number(q.get('offset')), n = Number(q.get('limit'));
    json(res, envelope(page(entries.slice(off, off + n), { total: 450, matched: 3 }))); });
  const result = await exec(['--url', s.base.replace('127.0.0.1', 'localhost'), ...windowArgs, '--page-size', '2',
    '--auth-env', envName, '--auth-header', 'x-panel-token', '--production-only', '--provider', 'workbuddy'], undefined, { [envName]: marker });
  assert.equal(result.code, 0, result.err); noDisclosure(result);
  const report = JSON.parse(result.out);
  assert.equal(report.total.completed, 3); assert.equal(report.completeness.headVerified, true);
  assert.equal(report.completeness.pages, 2); assert.equal(s.requests.length, 3);
  for (const [i, req] of s.requests.entries()) {
    assert.equal(req.method, 'GET'); assert.equal(req.path, '/api/stats/requests');
    assert.deepEqual(req.params, { offset: ['0','2','0'][i], limit: ['2','2','1'][i], start: '100', end: '200', view: 'list',
      completedOnly: '1', productionOnly: '1', provider: 'workbuddy' });
    assert.equal(req.headers['x-panel-token'], marker); assert.equal(req.headers.authorization, undefined);
    assert.equal(req.headers.cookie, undefined); assert.ok(!JSON.stringify(req.params).includes(marker));
  }
});

test('head probe catches equal-count replacement that moves no observed page boundary', async (t) => {
  const s = await fake(t, (res, i) => json(res, envelope(page([record([130,129,131][i])], { total: 2, matched: 2 }))));
  const result = await exec(['--url', s.base, ...windowArgs, '--page-size', '1']);
  assert.equal(result.code, 2, result.err); const report = JSON.parse(result.out);
  assert.equal(report.completeness.headVerified, false); assert.ok(report.completeness.reasons.includes('head_changed'));
  assert.equal(report.total.completed, 2); assert.equal(s.requests.length, 3);
});

test('no ambient credentials/proxy are used; Bearer and x-api-key only when explicitly selected', async (t) => {
  const s = await fake(t, (res) => json(res, envelope(page([]))));
  const proxy = await fake(t, (res) => { res.writeHead(503); res.end(); });
  const vars = { [envName]: marker, HTTP_PROXY: proxy.base, http_proxy: proxy.base, NODE_USE_ENV_PROXY: '1', NO_PROXY: '', no_proxy: '' };
  for (const args of [[], ['--auth-env', envName], ['--auth-env', envName, '--auth-header', 'x-api-key']]) {
    const r = await exec(['--url', s.base, ...windowArgs, ...args], undefined, vars);
    assert.equal(r.code, 0, r.err); noDisclosure(r);
  }
  assert.equal(proxy.requests.length, 0);
  assert.equal(s.requests[0].headers.authorization, undefined); assert.equal(s.requests[0].headers['x-api-key'], undefined);
  assert.equal(s.requests[1].headers.authorization, `Bearer ${marker}`); assert.equal(s.requests[2].headers['x-api-key'], marker);
});

test('redirects never reach a second origin; HTTP error bodies and login pages are never printed', async (t) => {
  const other = await fake(t, (res) => json(res, envelope(page([]))));
  const s = await fake(t, (res, i) => {
    res.writeHead([307,401,403,503,200][i], { location: other.base, 'content-type': 'text/html' }); res.end(marker);
  });
  for (let i = 0; i < 5; i++) {
    const r = await exec(['--url', s.base, ...windowArgs, '--auth-env', envName], undefined, { [envName]: marker });
    assert.equal(r.code, 1); assert.equal(r.out, ''); noDisclosure(r); assert.ok(r.err.startsWith('错误：'));
  }
  assert.equal(s.requests.length, 5); assert.equal(other.requests.length, 0);
});

test('failure on page 2 gives no seemingly valid partial report; bare wire data is refused', async (t) => {
  const s = await fake(t, (res, i) => json(res, [envelope(page([record(130)], { total: 2, matched: 2 })),
    { success: false, error: marker }, page([])][i]));
  for (let i = 0; i < 2; i++) {
    const r = await exec(['--url', s.base, ...windowArgs, '--page-size', '1']);
    assert.equal(r.code, 1); assert.equal(r.out, ''); noDisclosure(r);
  }
  assert.equal(s.requests.length, 3);
});

test('HTTP caps bound transmitted limit/offset and scanned rows, including overlap; terminal short page is partial', async (t) => {
  const s = await fake(t, (res, i) => json(res, envelope(page([
    [record(133), record(132)], [record(132)], [record(133)],
  ][i], { total: 7, matched: 7 }))));
  const a = await exec(['--url', s.base, ...windowArgs, '--page-size', '2', '--max-rows', '3']);
  assert.equal(a.code, 2, a.err); const r = JSON.parse(a.out); assert.equal(r.total.completed, 2);
  assert.equal(r.completeness.scanned, 3); assert.ok(r.completeness.reasons.includes('row_limit'));
  assert.deepEqual(s.requests.map(({ params: p }) => [p.offset, p.limit]), [['0','2'], ['2','1']]);
  const b = await exec(['--url', s.base, ...windowArgs, '--page-size', '2']);
  assert.equal(b.code, 2); assert.ok(JSON.parse(b.out).completeness.reasons.includes('matched_not_covered'));
});

test('HTTP rechecks server-side filters; remote ignored filters cannot contaminate completed stats', async (t) => {
  const s = await fake(t, (res) => json(res, envelope(page([record(201), record(150, { isTest: true }),
    record(149, { provider: 'loomy' }), record(148, { status: 0 }), record(147)]))));
  const a = await exec(['--url', s.base, ...windowArgs, '--provider', 'workbuddy', '--production-only']);
  assert.equal(a.code, 2, a.err); const r = JSON.parse(a.out); assert.equal(r.total.completed, 1);
  for (const reason of ['time_filter_ignored','test_filter_ignored','provider_filter_ignored','completed_filter_ignored']) assert.ok(r.completeness.reasons.includes(reason));
});

test('invalid or absent credential and debug logging block any authenticated request', async (t) => {
  const s = await fake(t, (res) => json(res, envelope(page([]))));
  for (const vars of [{}, { [envName]: `${marker}\r\n` }, { [envName]: marker, NODE_DEBUG: 'http' }]) {
    const r = await exec(['--url', s.base, ...windowArgs, '--auth-env', envName], undefined, vars);
    assert.equal(r.code, 1); assert.equal(r.out, ''); noDisclosure(r);
  }
  assert.equal(s.requests.length, 0);
});

test('body timeout after successful headers is bounded and does not print a stack or raw bytes', async (t) => {
  const s = await fake(t, (res) => { res.writeHead(200, { 'content-type': 'application/json' }); res.write(`{"prefix":"${marker}`); });
  const r = await exec(['--url', s.base, ...windowArgs, '--timeout', '150']);
  assert.equal(r.code, 1); assert.equal(r.out, ''); noDisclosure(r); assert.match(r.err, /^错误：[^\r\n]+\r?\n$/);
  assert.equal(s.requests.length, 1);
});

test('bounded UTF-8 decoding rejects oversized, corrupted or invalid JSON input without echo', async () => {
  await assert.rejects(decode(Readable.from([Buffer.from('12345')]), 4));
  await assert.rejects(decode(Readable.from([Buffer.from([0x22,0xff,0x22])])));
  const r = await exec(['--stdin', ...windowArgs], `{${marker}`);
  assert.equal(r.code, 1); assert.equal(r.out, ''); noDisclosure(r);
});

test('no args/help do not contact a service, and an unrecognized argument is not echoed', async () => {
  for (const args of [[], ['--help']]) { const r = await exec(args); assert.equal(r.code, 0); assert.match(r.out, /用法/); }
  const r = await exec([`--${marker}`]); assert.equal(r.code, 1); noDisclosure(r);
});
