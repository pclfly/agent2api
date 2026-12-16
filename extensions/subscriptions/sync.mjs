// 订阅控制面（Node 版）：拉取订阅正文、产出脱敏节点清单、导出 sidecar 节点、
// 校验内核工件。与 sync.py 等价，但只依赖 Node 18+，便于在软路由/无 Python
// 的机器上运行。
//
// 刻意只做控制面：不修改 Server 配置、不启动内核、不把节点塞进 /v1 转发路径。
// 原始 URI（含密码/UUID）默认不落盘，只有显式 --store-raw 才写 0600 文件；
// 标准输出永远不含凭据。
import { createHash, randomBytes } from 'node:crypto';
import { mkdirSync, openSync, writeSync, closeSync, renameSync, rmSync, readFileSync, writeFileSync, chmodSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const MAX_BODY = 4 * 1024 * 1024;
const MAX_NODES = 1000;
const MAX_NAME = 120;
const MAX_ARTIFACT = 256 * 1024 * 1024;
const TIMEOUT_MS = 15_000;
const REDIRECTS = 3;
// anytls / hysteria2 是主流机场现在的主力协议（hy2 是常见别名），内核能直接跑它们，
// 只是清单解析要认得这两类链接与 Clash 类型，否则一次订阅会被跳过一大半。
const SCHEMES = new Set(['ss', 'vmess', 'trojan', 'vless', 'anytls', 'hysteria2', 'hy2', 'http', 'https', 'socks5', 'socks5h']);
const LOOPBACK = new Set(['127.0.0.1', '::1', 'localhost']);
const HEX64 = /^[0-9a-f]{64}$/;
const BAD_HOST = new Set('<>"\\/|?#@ \t\r\n'.split(''));

export class Invalid extends Error {}
export class Unsupported extends Error {}

export function decode64(text) {
  const compact = String(text).trim().replace(/-/g, '+').replace(/_/g, '/');
  if (!/^[A-Za-z0-9+/]*={0,2}$/.test(compact)) throw new Invalid('订阅正文不是有效 base64。');
  return Buffer.from(compact + '='.repeat((4 - (compact.length % 4)) % 4), 'base64');
}

function strictUtf8(buffer) {
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(buffer);
  } catch {
    throw new Unsupported('订阅正文不是 UTF-8；不猜测编码。');
  }
}

function splitName(rest) {
  let name = '';
  if (rest.includes('#')) {
    const index = rest.indexOf('#');
    name = rest.slice(index + 1);
    rest = rest.slice(0, index);
    try { name = decodeURIComponent(name); } catch { /* 保留原文 */ }
  }
  name = [...name].filter((ch) => ch.codePointAt(0) >= 32 && ch.codePointAt(0) !== 127).join('').slice(0, MAX_NAME);
  return [rest, name];
}

const splitQuery = (rest) => (rest.includes('?') ? rest.slice(0, rest.indexOf('?')) : rest);

function checkHost(host, where) {
  if (!host || host.length > 255 || [...host].some((ch) => BAD_HOST.has(ch) || ch.codePointAt(0) < 32)) {
    throw new Invalid(`${where} 的主机名无效。`);
  }
  return host;
}

function checkPort(value, where) {
  const text = String(value);
  if (!/^\d+$/.test(text) || Number(text) < 1 || Number(text) > 65535) {
    throw new Invalid(`${where} 的端口无效。`);
  }
  return Number(text);
}

function splitHostPort(value, where) {
  const trimmed = value.trim().replace(/\/+$/, '');
  if (trimmed.startsWith('[')) {
    const end = trimmed.indexOf(']');
    if (end < 0 || trimmed[end + 1] !== ':') throw new Invalid(`${where} 的 IPv6 端点无效。`);
    return [checkHost(trimmed.slice(0, end + 1), where), checkPort(trimmed.slice(end + 2), where)];
  }
  const index = trimmed.lastIndexOf(':');
  if (index <= 0) throw new Invalid(`${where} 缺少主机名。`);
  return [checkHost(trimmed.slice(0, index), where), checkPort(trimmed.slice(index + 1), where)];
}

function parseSs(rest, where) {
  let name;
  [rest, name] = splitName(rest);
  rest = splitQuery(rest);
  let credential;
  let hostport;
  if (rest.includes('@')) {
    const index = rest.lastIndexOf('@');
    credential = strictUtf8(decode64(rest.slice(0, index)));
    hostport = rest.slice(index + 1);
  } else {
    const plain = strictUtf8(decode64(rest));
    if (!plain.includes('@')) throw new Invalid(`${where} 的 ss 链接缺少凭据。`);
    const index = plain.lastIndexOf('@');
    credential = plain.slice(0, index);
    hostport = plain.slice(index + 1);
  }
  if (!credential.includes(':')) throw new Invalid(`${where} 的 ss 凭据不是 method:password。`);
  const [host, port] = splitHostPort(hostport, where);
  return { host, port, credential, name };
}

function parseVmess(rest, where) {
  let name;
  [rest, name] = splitName(rest);
  let data;
  try {
    data = JSON.parse(strictUtf8(decode64(splitQuery(rest))));
  } catch (error) {
    if (error instanceof Unsupported) throw error;
    throw new Invalid(`${where} 的 vmess 载荷不是有效 JSON。`);
  }
  if (!data || typeof data !== 'object' || Array.isArray(data)) throw new Invalid(`${where} 的 vmess 载荷不是对象。`);
  const host = checkHost(String(data.add ?? ''), where);
  const port = checkPort(data.port, where);
  if (typeof data.id !== 'string' || !data.id) throw new Invalid(`${where} 的 vmess 缺少 id。`);
  const label = typeof data.ps === 'string' ? data.ps : '';
  const cleaned = [...(label || name)].filter((ch) => ch.codePointAt(0) >= 32 && ch.codePointAt(0) !== 127).join('').slice(0, MAX_NAME);
  return { host, port, credential: data.id, name: cleaned, vmess: data };
}

function parseUrlLike(scheme, rest, where) {
  let name;
  [rest, name] = splitName(rest);
  let parts;
  try {
    parts = new URL(`${scheme}://${rest}`);
  } catch {
    throw new Invalid(`${where} 的 ${scheme} 链接不合法。`);
  }
  if (!parts.hostname || !parts.port) throw new Invalid(`${where} 的 ${scheme} 端点缺少主机或端口。`);
  const username = decodeURIComponent(parts.username || '');
  const password = decodeURIComponent(parts.password || '');
  let credential = password ? `${username}:${password}` : username;
  if (['http', 'https', 'socks5', 'socks5h'].includes(scheme)) {
    if (!username && !password) credential = '';
  } else if (!credential) {
    throw new Invalid(`${where} 的 ${scheme} 链接缺少凭据。`);
  }
  return {
    host: checkHost(parts.hostname, where), port: checkPort(parts.port, where), credential, name,
    username, password, query: parts.searchParams,
  };
}

export function makeNode(scheme, host, port, credential, name, username = '', password = '') {
  const digest = createHash('sha256').update(`${scheme}\0${credential}`).digest('hex');
  const id = createHash('sha256').update(`${scheme}\0${host}\0${port}\0${digest}`).digest('hex').slice(0, 16);
  return {
    id, scheme, host, port,
    name: name || `${scheme}-${host}:${port}`,
    credentialSha256: digest,
    _username: username, _password: password,
  };
}

function parseLine(line, where) {
  const index = line.indexOf('://');
  if (index < 0) throw new Invalid(`${where} 不是受支持的节点链接。`);
  let scheme = line.slice(0, index).toLowerCase();
  const rest = line.slice(index + 3);
  if (!SCHEMES.has(scheme)) throw new Invalid(`${where} 不是受支持的节点链接。`);
  // 别名收敛到规范名：内核按规范名合成监听与健康检查
  if (scheme === 'hy2') scheme = 'hysteria2';
  let username = '';
  let password = '';
  let parsed;
  if (scheme === 'ss') {
    parsed = parseSs(rest, where);
    if (parsed.credential.includes(':')) {
      const split = parsed.credential.indexOf(':');
      username = parsed.credential.slice(0, split);
      password = parsed.credential.slice(split + 1);
    }
  } else if (scheme === 'vmess') {
    parsed = parseVmess(rest, where);
  } else {
    parsed = parseUrlLike(scheme, rest, where);
    username = parsed.username || '';
    password = parsed.password || '';
    parsed.query = parsed.query || new URLSearchParams();
  }
  const node = makeNode(scheme, parsed.host, parsed.port, parsed.credential, parsed.name, username, password);
  // 内核只吃 Clash 形状：URI 订阅在这里就转成一条代理描述（`_` 前缀，不进公开清单）
  node._clash = clashFromUri(scheme, parsed, node);
  return node;
}

function yamlScalar(raw) {
  let value = raw.trim();
  if (!value) return '';
  if (value.startsWith('"') && value.endsWith('"')) {
    try { return JSON.parse(value); } catch { return value.slice(1, -1); }
  }
  if (value.startsWith("'") && value.endsWith("'")) return value.slice(1, -1).replace(/''/g, "'");
  value = value.replace(/\s+#.*$/, '').trim();
  if (value === 'true' || value === 'True') return true;
  if (value === 'false' || value === 'False') return false;
  return value;
}

function yamlPair(text) {
  const index = text.indexOf(':');
  if (index < 0) return {};
  return { [text.slice(0, index).trim()]: yamlScalar(text.slice(index + 1)) };
}

function yamlFlow(text) {
  const fields = {};
  let part = '';
  let quote = '';
  let depth = 0;
  for (const ch of text.slice(1, -1)) {
    if (quote) {
      part += ch;
      if (ch === quote) quote = '';
    } else if (ch === '"' || ch === "'") {
      quote = ch;
      part += ch;
    } else if (ch === '{' || ch === '[') {
      depth += 1;
      part += ch;
    } else if (ch === '}' || ch === ']') {
      depth = Math.max(0, depth - 1);
      part += ch;
    } else if (ch === ',' && depth === 0) {
      Object.assign(fields, yamlPair(part));
      part = '';
    } else {
      part += ch;
    }
  }
  if (part.trim()) Object.assign(fields, yamlPair(part));
  return fields;
}

function clashBlock(text) {
  const lines = text.split(/\r?\n/);
  let start = -1;
  for (let i = 0; i < lines.length; i += 1) {
    const match = /^proxies:\s*(.*)$/.exec(lines[i]);
    if (match && (!match[1].trim() || match[1].trimStart().startsWith('#'))) { start = i + 1; break; }
    if (match && match[1].trim() === '[]') return [];
  }
  if (start < 0) return null;
  const items = [];
  let current = null;
  let itemIndent = null;
  for (const line of lines.slice(start)) {
    if (!line.trim() || line.trimStart().startsWith('#')) continue;
    const indent = line.length - line.trimStart().length;
    const stripped = line.trim();
    if (indent === 0 && !stripped.startsWith('-')) break;
    if (stripped.startsWith('-')) {
      if (itemIndent === null) itemIndent = indent;
      // 只把与首个代理项同缩进的 `-` 当成新节点；alpn 等嵌套列表项属于上一个节点。
      if (indent !== itemIndent) continue;
      if (current) items.push(current);
      const rest = stripped.slice(1).trim();
      current = {};
      if (rest.startsWith('{') && rest.endsWith('}')) current = yamlFlow(rest);
      else if (rest.includes(':')) Object.assign(current, yamlPair(rest));
    } else if (current && indent === itemIndent + 2 && stripped.includes(':')) {
      const index = stripped.indexOf(':');
      const key = stripped.slice(0, index).trim();
      const value = stripped.slice(index + 1);
      if (value.trim()) current[key] = yamlScalar(value);
    }
  }
  if (current) items.push(current);
  return items;
}

function clashNode(proxy, where) {
  const type = String(proxy.type ?? '').trim().toLowerCase();
  const server = checkHost(String(proxy.server ?? '').trim(), where);
  const port = checkPort(proxy.port ?? '', where);
  const name = [...String(proxy.name ?? '')].filter((ch) => ch.codePointAt(0) >= 32 && ch.codePointAt(0) !== 127).join('').slice(0, MAX_NAME);
  const username = String(proxy.username ?? '');
  const password = String(proxy.password ?? '');
  if (type === 'http' || type === 'https') {
    return makeNode(type, server, port, password ? `${username}:${password}` : username, name, username, password);
  }
  if (type === 'socks5' || type === 'socks5h') {
    return makeNode(type, server, port, password ? `${username}:${password}` : username, name, username, password);
  }
  if (type === 'ss') {
    const cipher = String(proxy.cipher ?? '');
    if (!cipher || !password) throw new Invalid(`${where} 的 ss 缺少 cipher/password。`);
    return makeNode('ss', server, port, `${cipher}:${password}`, name);
  }
  if (type === 'vmess') {
    const uuid = String(proxy.uuid ?? '');
    if (!uuid) throw new Invalid(`${where} 的 vmess 缺少 uuid。`);
    return makeNode('vmess', server, port, uuid, name);
  }
  if (type === 'trojan') {
    if (!password) throw new Invalid(`${where} 的 trojan 缺少 password。`);
    return makeNode('trojan', server, port, password, name);
  }
  if (type === 'vless') {
    const uuid = String(proxy.uuid ?? '');
    if (!uuid) throw new Invalid(`${where} 的 vless 缺少 uuid。`);
    return makeNode('vless', server, port, uuid, name);
  }
  // anytls / hysteria2：Clash YAML 里都是 password 字段，内核原生支持这两类
  if (type === 'anytls' || type === 'hysteria2') {
    if (!password) throw new Invalid(`${where} 的 ${type} 缺少 password。`);
    return makeNode(type, server, port, password, name);
  }
  throw new Invalid(`${where} 的 Clash 类型 ${type || '未知'} 不支持。`);
}

/** Clash 输入：把原始 proxy 条目规范化成内核可读的一条（name/type/server/port 以解析结果为准）。 */
function normalizedClashProxy(proxy, node) {
  const out = {};
  for (const [key, value] of Object.entries(proxy)) {
    if (value === undefined || value === null || value === '') continue;
    out[key] = value;
  }
  out.name = node.name;
  out.type = node.scheme;
  out.server = node.host;
  out.port = node.port;
  return out;
}

function analyzeClash(text) {
  const proxies = clashBlock(text);
  if (proxies === null) return null;
  if (!proxies.length) throw new Unsupported('Clash 配置里没有 proxies 节点。');
  if (proxies.length > MAX_NODES) throw new Unsupported('节点数超过上限；不截断。');
  const nodes = [];
  const seen = new Set();
  let skipped = 0;
  proxies.forEach((proxy, index) => {
    let node;
    try { node = clashNode(proxy, `第 ${index + 1} 个代理`); node._clash = normalizedClashProxy(proxy, node); } catch (error) {
      if (error instanceof Invalid) { skipped += 1; return; }
      throw error;
    }
    if (seen.has(node.id)) return;
    seen.add(node.id);
    nodes.push(node);
  });
  nodes.sort((a, b) => (a.scheme + '\0' + a.host + '\0' + String(a.port) + '\0' + a.id)
    .localeCompare(b.scheme + '\0' + b.host + '\0' + String(b.port) + '\0' + b.id));
  return {
    _clashInput: true,
    nodes,
    counts: { parsed: nodes.length, skipped, duplicates: proxies.length - skipped - nodes.length },
    skippedLines: [],
  };
}

function plainLines(text) {
  return text.split(/\r?\n/).map((line) => line.trim())
    .filter((line) => line && !line.startsWith('#'));
}

export function analyze(body) {
  const buffer = Buffer.isBuffer(body) ? body : Buffer.from(body);
  const text = strictUtf8(buffer);
  const clash = analyzeClash(text);
  if (clash) return [clash, []];
  let lines = plainLines(text);
  if (!lines.length || !lines.every((line) => line.includes('://'))) {
    let inner;
    try { inner = strictUtf8(decode64(text.replace(/\s+/g, ''))); } catch (error) {
      if (error instanceof Unsupported) throw new Unsupported('订阅正文既不是节点列表，也不是可解的 base64，也不是 Clash 配置。');
      throw new Unsupported('订阅正文既不是节点列表，也不是可解的 base64，也不是 Clash 配置。');
    }
    const innerClash = analyzeClash(inner);
    if (innerClash) return [innerClash, []];
    lines = plainLines(inner);
    if (!lines.length) throw new Unsupported('订阅正文没有节点行；不拿空结果覆盖现有清单。');
  }
  if (lines.length > MAX_NODES) throw new Unsupported('节点数超过上限；不截断。');
  const nodes = [];
  const skipped = [];
  const seen = new Set();
  lines.forEach((line, index) => {
    let node;
    try { node = parseLine(line, `第 ${index + 1} 行`); } catch (error) {
      if (error instanceof Invalid) { skipped.push(index + 1); return; }
      throw error;
    }
    if (seen.has(node.id)) return;
    seen.add(node.id);
    nodes.push(node);
  });
  nodes.sort((a, b) => (a.scheme + '\0' + a.host + '\0' + String(a.port) + '\0' + a.id)
    .localeCompare(b.scheme + '\0' + b.host + '\0' + String(b.port) + '\0' + b.id));
  return [{
    nodes,
    counts: { parsed: nodes.length, skipped: skipped.length, duplicates: lines.length - skipped.length - nodes.length },
    skippedLines: skipped,
  }, lines];
}

export function publicResult(result) {
  return {
    nodes: result.nodes.map((node) => Object.fromEntries(Object.entries(node).filter(([key]) => !key.startsWith('_')))),
    counts: result.counts,
    skippedLines: result.skippedLines,
  };
}

export function sidecarNodes(result, group) {
  const nodes = [];
  for (const node of result.nodes) {
    if (!['http', 'https', 'socks5', 'socks5h'].includes(node.scheme)) continue;
    nodes.push({
      id: `sub-${node.id}`, protocol: node.scheme, host: node.host, port: node.port,
      tier: 'cold', group, username: node._username || '', password: node._password || '', ready: true,
    });
  }
  return { nodes };
}

function writeAtomic(directory, name, data, mode = 0o644) {
  mkdirSync(directory, { recursive: true });
  const tmp = join(directory, `.tmp-${randomBytes(6).toString('hex')}`);
  const fd = openSync(tmp, 'w', mode);
  try {
    writeSync(fd, data);
  } finally {
    closeSync(fd);
  }
  try {
    if (process.platform !== 'win32') chmodSync(tmp, mode);
    const target = join(directory, name);
    renameSync(tmp, target);
    return target;
  } catch (error) {
    try { rmSync(tmp); } catch { /* ignore */ }
    throw error;
  }
}

/**
 * URI 链接 → Clash 代理描述。
 *
 * 订阅链接给的是 URI（ss://、vless://、hysteria2:// …），内核只认 Clash 的
 * `proxies:` 形状。这里把两者共有的字段翻过去：主机、端口、凭据，加上
 * sni / insecure / alpn / ws / grpc / reality 这些会影响能不能连通的可选项。
 * 认不出的参数直接丢掉（内核不认识它们），但**不编造**默认值 —— 少写一项
 * 最多是连不上，写错一项会更难查。
 */
function clashFromUri(scheme, parsed, node) {
  const query = parsed.query || new URLSearchParams();
  const q = (key) => String(query.get(key) ?? '').trim();
  const flag = (key) => {
    const value = q(key).toLowerCase();
    return value === '1' || value === 'true' || value === 'yes';
  };
  const sni = q('sni') || q('peer') || q('servername');
  const insecure = flag('insecure') || flag('allowinsecure') || flag('skip-cert-verify');
  const alpn = q('alpn') ? q('alpn').split(',').map((item) => item.trim()).filter(Boolean) : [];
  const fp = q('fp') || q('fingerprint');
  const packetEncoding = q('packetEncoding') || q('packet-encoding');
  const truthy = (value) => value === true || value === 1 || ['true', '1', 'yes'].includes(String(value ?? '').toLowerCase());
  const proxy = { name: node.name, type: scheme, server: node.host, port: node.port };

  if (scheme === 'http' || scheme === 'https') {
    proxy.type = 'http';
    if (scheme === 'https') {
      proxy.tls = true;
      if (sni) proxy.sni = sni;
      if (insecure) proxy['skip-cert-verify'] = true;
    }
    if (parsed.username) proxy.username = parsed.username;
    if (parsed.password) proxy.password = parsed.password;
    return proxy;
  }
  if (scheme === 'socks5' || scheme === 'socks5h') {
    proxy.type = 'socks5';
    if (parsed.username) proxy.username = parsed.username;
    if (parsed.password) proxy.password = parsed.password;
    return proxy;
  }
  if (scheme === 'ss') {
    const index = String(parsed.credential).indexOf(':');
    if (index <= 0) return null;
    proxy.cipher = String(parsed.credential).slice(0, index);
    proxy.password = String(parsed.credential).slice(index + 1);
    proxy.udp = true;
    return proxy;
  }
  if (scheme === 'vmess') {
    const data = parsed.vmess || {};
    proxy.uuid = String(data.id || parsed.credential);
    proxy.alterId = Number(data.aid || 0) || 0;
    proxy.cipher = String(data.scy || 'auto');
    proxy.udp = true;
    const net = String(data.net || 'tcp').toLowerCase();
    if (net === 'ws') {
      proxy.network = 'ws';
      proxy['ws-opts'] = { path: String(data.path || '/'), headers: data.host ? { Host: String(data.host) } : {} };
    } else if (net === 'grpc') {
      proxy.network = 'grpc';
      proxy['grpc-opts'] = { 'grpc-service-name': String(data.path || '') };
    }
    const vmessTls = String(data.tls || '').toLowerCase() === 'tls' || truthy(data.tls);
    if (vmessTls) {
      proxy.tls = true;
      const vmessSni = data.sni || data.peer || q('sni');
      if (vmessSni) proxy.servername = String(vmessSni);
      if (truthy(data.allowInsecure) || truthy(data.allowinsecure) || truthy(data.insecure)
        || truthy(data['skip-cert-verify']) || insecure) {
        proxy['skip-cert-verify'] = true;
      }
    }
    if (data.alpn) {
      proxy.alpn = String(data.alpn).split(',').map((item) => item.trim()).filter(Boolean);
    } else if (alpn.length) {
      proxy.alpn = alpn;
    }
    return proxy;
  }
  if (scheme === 'trojan') {
    proxy.password = String(parsed.credential);
    proxy.udp = true;
    if (sni) proxy.sni = sni;
    if (insecure) proxy['skip-cert-verify'] = true;
    if (fp) proxy['client-fingerprint'] = fp;
    if (alpn.length) proxy.alpn = alpn;
    networkOptions(q, proxy);
    return proxy;
  }
  if (scheme === 'vless') {
    proxy.uuid = String(parsed.credential);
    proxy.udp = true;
    const security = q('security').toLowerCase();
    if (security === 'reality') {
      proxy.tls = true;
      if (sni) proxy.servername = sni;
      const publicKey = q('pbk');
      if (publicKey) {
        proxy['reality-opts'] = { 'public-key': publicKey };
        const shortId = q('sid');
        if (shortId) proxy['reality-opts']['short-id'] = shortId;
      }
      if (fp) proxy['client-fingerprint'] = fp;
      if (insecure) proxy['skip-cert-verify'] = true;
      if (alpn.length) proxy.alpn = alpn;
    } else if (security === 'tls') {
      proxy.tls = true;
      if (sni) proxy.servername = sni;
      if (insecure) proxy['skip-cert-verify'] = true;
      if (fp) proxy['client-fingerprint'] = fp;
      if (alpn.length) proxy.alpn = alpn;
    }
    if (q('encryption')) proxy.encryption = q('encryption');
    if (packetEncoding) proxy['packet-encoding'] = packetEncoding;
    const flow = q('flow');
    if (flow) proxy.flow = flow;
    networkOptions(q, proxy);
    return proxy;
  }
  if (scheme === 'anytls') {
    proxy.password = String(parsed.credential);
    proxy.udp = true;
    if (sni) proxy.sni = sni;
    if (insecure) proxy['skip-cert-verify'] = true;
    if (fp) proxy['client-fingerprint'] = fp;
    if (alpn.length) proxy.alpn = alpn;
    return proxy;
  }
  if (scheme === 'hysteria2') {
    proxy.password = String(parsed.credential);
    if (sni) proxy.sni = sni;
    if (insecure) proxy['skip-cert-verify'] = true;
    if (alpn.length) proxy.alpn = alpn;
    const obfs = q('obfs');
    if (obfs) {
      proxy.obfs = obfs;
      const obfsPassword = q('obfs-password') || q('obfsParam');
      if (obfsPassword) proxy['obfs-password'] = obfsPassword;
    }
    const up = q('up');
    const down = q('down');
    if (up) proxy.up = up;
    if (down) proxy.down = down;
    return proxy;
  }
  return null;
}

/** ws / grpc 这类传输层选项：URI 里用 `type=`（trojan/vless）表达。 */
function networkOptions(q, proxy) {
  const type = (q('type') || q('network') || '').toLowerCase();
  if (type === 'ws') {
    proxy.network = 'ws';
    const path = q('path') || '/';
    const host = q('host');
    proxy['ws-opts'] = { path, headers: host ? { Host: host } : {} };
  } else if (type === 'grpc') {
    proxy.network = 'grpc';
    proxy['grpc-opts'] = { 'grpc-service-name': q('serviceName') || q('path') || '' };
  }
}

function yamlOutScalar(value) {
  if (typeof value === 'boolean') return value ? 'true' : 'false';
  if (typeof value === 'number') return String(value);
  return JSON.stringify(String(value));
}

function yamlOutLines(value, indent) {
  const pad = ' '.repeat(indent);
  const lines = [];
  for (const [key, item] of Object.entries(value)) {
    if (item === undefined || item === null) continue;
    if (Array.isArray(item)) {
      lines.push(`${pad}${key}: [${item.map((entry) => yamlOutScalar(entry)).join(', ')}]`);
    } else if (typeof item === 'object') {
      if (!Object.keys(item).length) continue;
      lines.push(`${pad}${key}:`);
      lines.push(...yamlOutLines(item, indent + 2));
    } else {
      lines.push(`${pad}${key}: ${yamlOutScalar(item)}`);
    }
  }
  return lines;
}

/**
 * 把解析结果里的 Clash 描述写成内核可读的 `proxies:` 配置。
 *
 * 一条都写不出来时返回 null（调用方据此不落盘，内核回落到读原始正文）。
 */
export function clashYaml(result) {
  const items = (result.nodes || []).map((node) => node._clash).filter(Boolean);
  if (!items.length) return null;
  const lines = ['proxies:'];
  for (const item of items) {
    // 列表项：键相对 `- ` 再缩进两格；嵌套映射（ws-opts / reality-opts）继续 +2
    const [first, ...rest] = yamlOutLines(item, 0);
    lines.push(`  - ${first}`);
    for (const line of rest) lines.push(`    ${line}`);
  }
  return lines.join('\n') + '\n';
}

export function emit(result, directory, rawLines, storeRaw, sidecarPath = null, group = 'subscription') {
  const payload = JSON.stringify(publicResult(result), null, 2) + '\n';
  if (storeRaw) writeAtomic(directory, 'nodes.secret.txt', rawLines.join('\n') + '\n', 0o600);
  writeAtomic(directory, 'nodes.json', Buffer.from(payload, 'utf8'));
  // Clash 订阅的原始 proxies 块直接交给内核（宿主原样读取），不做有损重写；
  // URI 节点列表才需要转换成内核可读的 clash.yaml。顺带清掉旧的转换文件，
  // 避免订阅从 URI 换成 Clash 后残留过期配置。
  if (result._clashInput) {
    rmSync(join(directory, 'clash.yaml'), { force: true });
  } else {
    const yaml = clashYaml(result);
    if (yaml) writeAtomic(directory, 'clash.yaml', Buffer.from(yaml, 'utf8'), 0o600);
  }
  if (sidecarPath) {
    const body = JSON.stringify(sidecarNodes(result, group), null, 2) + '\n';
    const parent = dirname(resolve(sidecarPath));
    mkdirSync(parent, { recursive: true });
    writeAtomic(parent, sidecarPath.split(/[\\/]/).pop(), Buffer.from(body, 'utf8'), 0o600);
  }
  return payload;
}

export function verifyArtifact(path, expected) {
  if (!HEX64.test(expected)) throw new Invalid('sha256 必须是 64 位小写十六进制。');
  let size;
  try { size = statSync(path).size; } catch { throw new Invalid('工件不存在或不可读。'); }
  if (size > MAX_ARTIFACT) throw new Unsupported('工件超过大小上限。');
  const digest = createHash('sha256').update(readFileSync(path)).digest('hex');
  if (digest !== expected) throw new Unsupported('工件哈希与期望值不一致；拒绝使用。');
  return { ok: true, bytes: size, sha256: expected };
}

export function readState(path) {
  let raw;
  try { raw = readFileSync(path); } catch { throw new Invalid('状态文件不可读。'); }
  if (raw.length > MAX_BODY) throw new Unsupported('状态文件超过大小上限。');
  let state;
  try { state = JSON.parse(strictUtf8(raw).replace(/^\uFEFF/, '')); } catch (error) {
    if (error instanceof Unsupported) throw error;
    throw new Invalid('状态文件不是有效 UTF-8 JSON。');
  }
  if (!state || typeof state !== 'object' || Array.isArray(state)) throw new Invalid('状态文件需要且仅需要 url 与 allowHosts。');
  const keys = Object.keys(state).sort().join(',');
  if (keys !== 'allowHosts,url') throw new Invalid('状态文件需要且仅需要 url 与 allowHosts。');
  const hosts = state.allowHosts;
  if (!Array.isArray(hosts) || !hosts.length || hosts.some((host) => typeof host !== 'string' || !host || host.length > 253)) {
    throw new Invalid('allowHosts 必须是非空主机名数组。');
  }
  if (typeof state.url !== 'string') throw new Invalid('url 必须是字符串。');
  return state;
}

function origin(url) {
  const parts = new URL(url);
  const port = parts.port || (parts.protocol === 'https:' ? '443' : '80');
  return `${parts.protocol}//${parts.hostname}:${port}`;
}

export function checkUrl(text, allowHosts, allowLocalHttp) {
  let url;
  try { url = new URL(text); } catch { throw new Invalid('订阅地址不是合法 URL。'); }
  // 允许查询串与片段：机场订阅链接普遍带 ?token=…（凭据仍在 URL 里，但那是这类
  // 服务的既有形态，拦了等于不让用）；只拒 user:pass@ 这种内嵌凭据。
  if (url.username || url.password) throw new Invalid('订阅地址不得内嵌账号密码（不要在地址里写 user:pass@）。');
  const host = url.hostname.toLowerCase();
  if (url.protocol === 'https:') {
    // ok
  } else if (url.protocol === 'http:' && allowLocalHttp && LOOPBACK.has(host)) {
    // 显式允许的本机回环 http
  } else {
    throw new Unsupported('订阅地址必须是 https；仅本机回环可用 http 且需显式开关。');
  }
  const allowed = new Set(allowHosts.map((name) => String(name).trim().toLowerCase().replace(/^\./, '')).filter(Boolean));
  if (![...allowed].some((name) => host === name || host.endsWith(`.${name}`))) {
    throw new Unsupported('订阅主机不在显式允许列表内。');
  }
  return url.toString();
}

export async function fetchBody(text, allowHosts, allowLocalHttp, maxBytes = MAX_BODY) {
  let current = checkUrl(text, allowHosts, allowLocalHttp);
  for (let hop = 0; hop <= REDIRECTS; hop += 1) {
    const response = await fetch(current, {
      redirect: 'manual',
      signal: AbortSignal.timeout(TIMEOUT_MS),
      headers: { 'user-agent': 'agent2api-subscriptions/1' },
    }).catch(() => { throw new Unsupported('订阅接口不可达或超时。'); });
    if ([301, 302, 303, 307, 308].includes(response.status)) {
      const location = response.headers.get('location');
      if (!location) throw new Unsupported('订阅接口重定向缺少地址。');
      const next = new URL(location, current).toString();
      if (origin(next) !== origin(current)) throw new Unsupported('订阅地址发生跨源重定向；拒绝跟随。');
      current = next;
      continue;
    }
    if (response.status !== 200) throw new Unsupported('订阅接口返回错误状态；不读取错误正文。');
    const chunks = [];
    let size = 0;
    for await (const chunk of response.body) {
      size += chunk.length;
      if (size > maxBytes) throw new Unsupported('订阅正文超过大小上限；不截断。');
      chunks.push(Buffer.from(chunk));
    }
    return Buffer.concat(chunks);
  }
  throw new Unsupported('订阅地址重定向次数过多。');
}

function parseArgs(argv) {
  const command = argv[0];
  const options = { command, _: [] };
  for (let i = 1; i < argv.length; i += 1) {
    const item = argv[i];
    if (item === '--store-raw' || item === '--allow-local-http') options[item.slice(2).replace(/-([a-z])/g, (_, ch) => ch.toUpperCase())] = true;
    else if (item.startsWith('--')) {
      const key = item.slice(2).replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
      const value = argv[i + 1];
      if (value === undefined) throw new Invalid(`缺少参数 ${item} 的值。`);
      options[key] = value;
      i += 1;
    } else {
      options._.push(item);
    }
  }
  return options;
}

const HERE = dirname(fileURLToPath(import.meta.url));

export async function main(argv = process.argv.slice(2)) {
  let options;
  try {
    options = parseArgs(argv);
    if (!['parse', 'fetch', 'verify'].includes(options.command)) throw new Invalid('命令必须是 parse、fetch 或 verify。');
    if (options.command === 'verify') {
      if (!options.file || !options.sha256) throw new Invalid('verify 需要 --file 与 --sha256。');
      const result = verifyArtifact(options.file, options.sha256);
      process.stdout.write(JSON.stringify(result) + '\n');
      return 0;
    }
    if (!options.out) throw new Invalid('缺少 --out。');
    let body;
    if (options.command === 'parse') {
      if (!options.in) throw new Invalid('parse 需要 --in。');
      try { body = readFileSync(options.in); } catch { throw new Invalid('订阅正文不可读。'); }
      if (body.length > MAX_BODY) throw new Unsupported('订阅正文超过大小上限；不截断。');
    } else {
      if (!options.state) throw new Invalid('fetch 需要 --state。');
      const state = readState(options.state);
      body = await fetchBody(state.url, state.allowHosts, !!options.allowLocalHttp);
    }
    const [result, lines] = analyze(body);
    if (options.rawOut) {
      writeFileSync(options.rawOut, body, { mode: 0o600 });
      if (process.platform !== 'win32') chmodSync(options.rawOut, 0o600);
    }
    const raw = lines.filter((line) => line.includes('://'));
    const payload = emit(result, options.out, raw, !!options.storeRaw, options.emitSidecar || null, options.group || 'subscription');
    process.stdout.write(payload);
    return 0;
  } catch (error) {
    if (error instanceof Unsupported) {
      process.stderr.write(`拒绝处理：${error.message}\n`);
      return 3;
    }
    if (error instanceof Invalid) {
      process.stderr.write(`输入错误：${error.message}\n`);
      return 2;
    }
    process.stderr.write('输入错误：不回显输入内容。\n');
    return 2;
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().then((code) => { process.exitCode = code; }).catch(() => { process.exitCode = 2; });
}

export const paths = { HERE, MAX_BODY, MAX_NODES, MAX_ARTIFACT };