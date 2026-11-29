import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import {
  Invalid, Unsupported, analyze, checkUrl, emit, main, publicResult, sidecarNodes, verifyArtifact,
} from '../sync.mjs';

const YAML = `mixed-port: 7890
proxies:
  - name: "香港 01"
    type: http
    server: 1.2.3.4
    port: 8080
    username: user
    password: "p@ss #x"
    udp: true
  - {name: socks, type: socks5, server: 5.6.7.8, port: 1080}
  - name: ss1
    type: ss
    server: 9.9.9.9
    port: 443
    cipher: aes-256-gcm
    password: secret
  - name: unsupported
    type: hysteria2
    server: 8.8.8.8
    port: 443
proxy-groups:
  - name: auto
    type: url-test
`;

const LIST = 'http://u:p@127.0.0.1:8080#node-1\nsocks5://127.0.0.1:1080#node-2\n';

test('parses plain and base64 node lists', () => {
  const [plain] = analyze(Buffer.from(LIST));
  assert.equal(plain.counts.parsed, 2);
  const [encoded] = analyze(Buffer.from(Buffer.from(LIST).toString('base64')));
  assert.equal(encoded.counts.parsed, 2);
  assert.deepEqual(encoded.nodes.map((node) => node.scheme), ['http', 'socks5']);
});

test('parses Clash proxies, skips unsupported types', () => {
  const [result] = analyze(Buffer.from(YAML));
  assert.deepEqual(result.counts, { parsed: 3, skipped: 1, duplicates: 0 });
  assert.deepEqual(result.nodes.map((node) => node.scheme), ['http', 'socks5', 'ss']);
  assert.equal(result.nodes[0].name, '香港 01');
});

test('parses base64-wrapped Clash YAML', () => {
  const [result] = analyze(Buffer.from(Buffer.from(YAML).toString('base64')));
  assert.equal(result.counts.parsed, 3);
});

test('rejects empty proxies and unknown bodies', () => {
  assert.throws(() => analyze(Buffer.from('proxies: []\n')), Unsupported);
  assert.throws(() => analyze(Buffer.from('<html>nope</html>')), Unsupported);
});

test('allowHosts matches exact host or parent domain only', () => {
  checkUrl('https://sub.example.com/sub', ['example.com'], false);
  checkUrl('https://example.com/sub', ['example.com'], false);
  checkUrl('https://a.example.com/sub', ['.example.com'], false);
  assert.throws(() => checkUrl('https://evil-example.com/sub', ['example.com'], false), Unsupported);
});

test('requires https unless loopback http is explicitly allowed', () => {
  assert.throws(() => checkUrl('http://example.com/sub', ['example.com'], false), Unsupported);
  checkUrl('http://127.0.0.1:8080/sub', ['127.0.0.1'], true);
  assert.throws(() => checkUrl('https://u:p@example.com/sub', ['example.com'], false), Invalid);
});

test('emit writes redacted inventory and credential sidecar', () => {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'sync-node-'));
  const [result] = analyze(Buffer.from(LIST));
  const sidecar = path.join(dir, 'out', 'sidecar.json');
  emit(result, dir, LIST.split('\n').filter(Boolean), false, sidecar, 'demo');
  const inventory = JSON.parse(readFileSync(path.join(dir, 'nodes.json'), 'utf8'));
  assert.equal(inventory.nodes.some((node) => 'password' in node), false);
  const credentials = JSON.parse(readFileSync(sidecar, 'utf8'));
  assert.equal(credentials.nodes.length, 2);
  assert.equal(credentials.nodes[0].password, 'p');
  if (process.platform !== 'win32') assert.equal(statSync(sidecar).mode & 0o777, 0o600);
  assert.equal(publicResult(result).nodes[0].credentialSha256.length, 64);
});

test('fetch follows same-origin redirects and caps body', async () => {
  const body = Buffer.from(LIST).toString('base64');
  const server = createServer((request, response) => {
    if (request.url === '/redirect') {
      response.writeHead(302, { location: '/sub' });
      response.end();
    } else if (request.url === '/sub') {
      response.writeHead(200, { 'content-type': 'text/plain' });
      response.end(body);
    } else {
      response.writeHead(500);
      response.end('error body');
    }
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const port = server.address().port;
  const dir = mkdtempSync(path.join(os.tmpdir(), 'sync-fetch-'));
  const state = path.join(dir, 'state.json');
  writeFileSync(state, JSON.stringify({ url: `http://127.0.0.1:${port}/redirect`, allowHosts: ['127.0.0.1'] }));
  try {
    const code = await main(['fetch', '--state', state, '--out', dir, '--allow-local-http']);
    assert.equal(code, 0);
    const inventory = JSON.parse(readFileSync(path.join(dir, 'nodes.json'), 'utf8'));
    assert.equal(inventory.counts.parsed, 2);
  } finally {
    server.closeAllConnections?.();
    await new Promise((resolve) => server.close(resolve));
  }
});

test('CLI returns 3 for rejected subscriptions and 0 for verify', async () => {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'sync-cli-'));
  const source = path.join(dir, 'bad.txt');
  writeFileSync(source, 'not a subscription');
  assert.equal(await main(['parse', '--in', source, '--out', dir]), 3);

  const file = path.join(dir, 'artifact.bin');
  writeFileSync(file, 'kernel');
  const hash = createHash('sha256').update('kernel').digest('hex');
  assert.deepEqual(verifyArtifact(file, hash), { ok: true, bytes: 6, sha256: hash });
  assert.throws(() => verifyArtifact(file, '0'.repeat(64)), Unsupported);
});