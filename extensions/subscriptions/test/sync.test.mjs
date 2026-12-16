import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import {
  Invalid, Unsupported, analyze, checkUrl, clashYaml, emit, main, publicResult, sidecarNodes, verifyArtifact,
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
  - name: hy2
    type: hysteria2
    server: 8.8.8.8
    port: 443
    password: hy2-secret
  - name: unsupported
    type: tuic
    server: 8.8.4.4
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
  assert.deepEqual(result.counts, { parsed: 4, skipped: 1, duplicates: 0 });
  assert.deepEqual(result.nodes.map((node) => node.scheme), ['http', 'hysteria2', 'socks5', 'ss']);
  assert.equal(result.nodes[0].name, '香港 01');
});

test('parses anytls and hysteria2 links (hy2 alias included)', () => {
  const list = [
    'anytls://secret@any.example:8443?sni=any.example&insecure=1#anytls-1',
    'hysteria2://hy2pass@hy2.example:443?sni=hy2.example#hy2-1',
    'hy2://hy2pass2@hy2.example:8443#hy2-2',
  ].join('\n');
  const [result] = analyze(Buffer.from(list));
  assert.deepEqual(result.counts, { parsed: 3, skipped: 0, duplicates: 0 });
  assert.deepEqual(result.nodes.map((node) => node.scheme), ['anytls', 'hysteria2', 'hysteria2']);
  // 凭据不进公开清单（只有哈希）
  const publicNodes = publicResult(result).nodes;
  assert.ok(publicNodes.every((node) => JSON.stringify(node).includes('credentialSha256')));
  assert.ok(!JSON.stringify(publicNodes).includes('hy2pass'));
});

test('parses base64-wrapped Clash YAML', () => {
  const [result] = analyze(Buffer.from(Buffer.from(YAML).toString('base64')));
  assert.equal(result.counts.parsed, 4);
});

test('URI subscriptions convert into a Clash proxies file for the kernel', () => {
  const list = [
    'ss://YWVzLTI1Ni1nY206c2VjcmV0@ss.example.com:8388#ss-1',
    'vless://uuid-1@vl.example.com:443?security=reality&pbk=pubkey&sid=abcd&fp=chrome&sni=front.example.com&flow=xtls-rprx-vision&type=tcp#vl-1',
    'anytls://at-pass@any.example.com:8443?sni=any.example.com&insecure=1&alpn=h2,http/1.1#anytls-1',
    'hysteria2://hy2-pass@hy2.example.com:443?sni=hy2.example.com&obfs=salamander&obfs-password=ob&up=30&down=200#hy2-1',
    'trojan://tj-pass@tj.example.com:443?sni=tj.example.com&type=ws&path=%2Fws&host=cdn.example.com#tj-1',
  ].join('\n');
  const [result] = analyze(Buffer.from(list));
  assert.equal(result.counts.parsed, 5);
  const yaml = clashYaml(result);
  assert.ok(yaml.startsWith('proxies:'));
  for (const type of ['ss', 'vless', 'anytls', 'hysteria2', 'trojan']) {
    assert.ok(yaml.includes(`type: "${type}"`), `${type} 应出现在转换结果里`);
  }
  assert.ok(yaml.includes('public-key: "pubkey"'));
  assert.ok(yaml.includes('short-id: "abcd"'));
  assert.ok(yaml.includes('obfs-password: "ob"'));
  assert.ok(yaml.includes('network: "ws"'));
  // 凭据只落在配置里（内核要用），公开清单仍只有哈希
  const publicText = JSON.stringify(publicResult(result));
  for (const secret of ['hy2-pass', 'at-pass', 'tj-pass', 'uuid-1']) {
    assert.ok(!publicText.includes(secret), `${secret} 不应出现在公开清单`);
  }
});

test('nested Clash proxies stay parseable and do not regenerate clash.yaml', () => {
  const nested = `proxies:
  - name: "WS 节点"
    type: vless
    server: ws.example.com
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
  - name: "Reality 节点"
    type: vless
    server: r.example.com
    port: 443
    uuid: 22222222-2222-2222-2222-222222222222
    tls: true
    reality-opts:
      public-key: pubkey
      short-id: abcd
`;
  const [result] = analyze(Buffer.from(nested));
  assert.deepEqual(result.counts, { parsed: 2, skipped: 0, duplicates: 0 });
  assert.deepEqual(result.nodes.map((node) => node.name).sort(), ['Reality 节点', 'WS 节点']);
  const dir = mkdtempSync(path.join(os.tmpdir(), 'sub-nested-'));
  try {
    writeFileSync(path.join(dir, 'clash.yaml'), 'proxies:\n  - name: stale\n');
    emit(result, dir, [], false);
    assert.equal(existsSync(path.join(dir, 'clash.yaml')), false);
    assert.equal(JSON.parse(readFileSync(path.join(dir, 'nodes.json'), 'utf8')).counts.parsed, 2);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('URI conversion preserves common TLS and transport fields', () => {
  const vmess = Buffer.from(JSON.stringify({
    v: '2', ps: 'vm', add: 'vm.example.com', port: '443', id: 'uuid-vm', aid: '0', scy: 'auto',
    net: 'ws', type: 'none', host: 'cdn.example.com', path: '/ws', tls: 'tls',
    sni: 'vm.example.com', alpn: 'h2,http/1.1', allowInsecure: true,
  })).toString('base64');
  const list = [
    `vmess://${vmess}`,
    'vless://uuid-vl@vl.example.com:443?security=tls&sni=vl.example.com&fp=chrome&alpn=h2&insecure=1&packetEncoding=xudp&type=ws&path=%2Fws&host=cdn.example.com#vl',
    'trojan://pw@tj.example.com:443?sni=tj.example.com&fp=firefox&type=grpc&serviceName=svc#tj',
    'https://u:p@hp.example.com:8443?sni=hp.example.com&insecure=1#hp',
  ].join('\n');
  const [result] = analyze(Buffer.from(list));
  assert.equal(result.counts.parsed, 4);
  const yaml = clashYaml(result);
  assert.match(yaml, /skip-cert-verify: true/);
  assert.match(yaml, /servername: "vm\.example\.com"/);
  assert.match(yaml, /client-fingerprint: "chrome"/);
  assert.match(yaml, /client-fingerprint: "firefox"/);
  assert.match(yaml, /packet-encoding: "xudp"/);
  assert.match(yaml, /alpn: \["h2", "http\/1\.1"\]/);
  assert.match(yaml, /grpc-opts:/);
  assert.match(yaml, /sni: "hp\.example\.com"/);
  assert.match(yaml, /tls: true/);
});

test('emit writes clash.yaml next to the inventory', () => {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'sub-emit-'));
  const list = 'anytls://pw@a.example.com:8443?sni=a.example.com#n1\n';
  const [result, lines] = analyze(Buffer.from(list));
  emit(result, dir, lines, false);
  const yaml = readFileSync(path.join(dir, 'clash.yaml'), 'utf8');
  assert.ok(yaml.includes('proxies:'));
  assert.ok(yaml.includes('type: "anytls"'));
  assert.ok(yaml.includes('"a.example.com"'));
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
  // 查询串与片段照常保留：机场订阅链接就长这样
  assert.equal(
    checkUrl('https://sub.example.com/sub?token=abc&flag=clash#x', ['example.com'], false),
    'https://sub.example.com/sub?token=abc&flag=clash#x',
  );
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