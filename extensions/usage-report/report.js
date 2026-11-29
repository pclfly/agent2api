#!/usr/bin/env node
'use strict';

const http = require('node:http');
const { ReportError, fail, parsePage, headSignature, Scan } = require('./stats.js');

const PATH = '/api/stats/requests';
const BODY_LIMIT = 16 * 1024 * 1024;
const HELP = `用法（Node.js 18.2+；无需安装依赖）:
  node report.js --url http://127.0.0.1:3065 [选项]
  node report.js --stdin [选项] < 合成导出.json

  --start MS --end MS   固定的 Unix 毫秒窗口 [start, end)，默认最近 24 小时
  --production-only     排除 isTest=true 的面板测试（默认含测试）；用量始终只算终态
  --provider ID         仅统计指定 provider（可重复）；不从账号或模型猜测
  --page-size N         HTTP 每页 1..500（默认 100）
  --max-rows N          扫描的原始行上限（默认 20000，最多 100000）
  --max-pages N         页数上限（默认 200，最多 1000）
  --auth-env NAME       仅从显式指定的环境变量取凭证；默认不带鉴权
  --auth-header NAME    Authorization（默认 Bearer）、x-api-key 或 x-panel-token
  --timeout MS          每个 HTTP 请求的总时限，含响应体（默认 10000）

只向回环 IP 固定 GET /api/stats/requests；不跟随重定向。stdout 只输出 JSON 汇总。
退出码：0 完整，2 不完整（仍有汇总），1 输入或接口错误（不输出汇总）。`;

function integerArg(text, min, max) {
  if (!/^(0|[1-9][0-9]{0,15})$/.test(text)) fail('参数需要十进制整数');
  const n = Number(text);
  if (!Number.isSafeInteger(n) || n < min || n > max) fail('数值参数超出允许范围');
  return n;
}

function origin(text) {
  // Validate the original spelling: URL would silently canonicalise other IP notations,
  // dot segments and backslashes. No hostname lookup; localhost is pinned to 127.0.0.1.
  const match = /^http:\/\/(127\.0\.0\.1|localhost|\[::1\])(?::([1-9][0-9]{0,4}))?\/?$/i.exec(text);
  if (!match || match[0] !== text) fail('来源必须是回环 HTTP 基址，不得带路径、查询、凭据或片段');
  const port = match[2] ? integerArg(match[2], 1, 65535) : 80;
  return { hostname: match[1] === '[::1]' ? '::1' : '127.0.0.1', port };
}

function optionsFor(argv, now = Date.now()) {
  const o = { pageSize: 100, maxRows: 20000, maxPages: 200, timeout: 10000,
    productionOnly: false, providers: new Set(), authHeader: 'authorization' };
  const seen = new Set();
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (seen.has(arg) && arg !== '--provider') fail('同一选项不能重复');
    seen.add(arg);
    if (arg === '--stdin') { o.stdin = true; continue; }
    if (arg === '--production-only') { o.productionOnly = true; continue; }
    const value = argv[++i];
    if (value == null || value.startsWith('--')) fail('未知选项或缺少参数；见 --help');
    switch (arg) {
      case '--url': o.origin = origin(value); break;
      case '--start': o.start = integerArg(value, 0, Number.MAX_SAFE_INTEGER); break;
      case '--end': o.end = integerArg(value, 1, Number.MAX_SAFE_INTEGER); break;
      case '--page-size': o.pageSize = integerArg(value, 1, 500); break;
      case '--max-rows': o.maxRows = integerArg(value, 1, 100000); break;
      case '--max-pages': o.maxPages = integerArg(value, 1, 1000); break;
      case '--timeout': o.timeout = integerArg(value, 1, 120000); break;
      case '--provider':
        if (!value.trim() || value.length > 256) fail('provider 参数无效');
        o.providers.add(value.trim()); break;
      case '--auth-env':
        if (!/^[A-Za-z_][A-Za-z0-9_]{0,127}$/.test(value)) fail('环境变量名无效');
        o.authEnv = value; break;
      case '--auth-header':
        o.authHeader = value.toLowerCase();
        if (!['authorization', 'x-api-key', 'x-panel-token'].includes(o.authHeader)) fail('不支持该鉴权头');
        break;
      default: fail('未知选项；见 --help');
    }
  }
  if (Boolean(o.origin) === Boolean(o.stdin)) fail('必须选且只选 --url 或 --stdin');
  if ((o.stdin && o.authEnv) || (seen.has('--auth-header') && !o.authEnv)) fail('鉴权选项只适用于指定环境变量的 HTTP 查询');
  o.end ??= now;
  o.start ??= Math.max(0, o.end - 86400000);
  if (o.start >= o.end) fail('窗口必须满足 end > start');
  return o;
}

async function decode(stream, limit = BODY_LIMIT) {
  const chunks = [];
  let size = 0;
  for await (const part of stream) {
    const chunk = Buffer.isBuffer(part) ? part : Buffer.from(part);
    size += chunk.length;
    if (size > limit) fail('输入或响应超出大小上限');
    chunks.push(chunk);
  }
  try { return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(chunks, size))); }
  catch { fail('输入或响应不是有效的 UTF-8 JSON'); }
}

function httpReader(o, env) {
  const headers = { accept: 'application/json', 'accept-encoding': 'identity' };
  if (o.authEnv) {
    // node:http debug logging is out-of-band and may include request headers.
    if (env.NODE_DEBUG || env.NODE_DEBUG_NATIVE) fail('请先关闭 Node 调试日志，再使用鉴权');
    const value = env[o.authEnv];
    if (typeof value !== 'string' || !value.length || value.length > 8192 || /[^\x21-\x7e]/.test(value)) {
      fail('鉴权环境变量未设置或不是有效的单行凭证');
    }
    headers[o.authHeader] = o.authHeader === 'authorization' ? `Bearer ${value}` : value;
  }
  // Never use a global dispatcher/agent, proxy environment, DNS, cookie jar or redirects.
  const agent = new http.Agent({ keepAlive: false, proxyEnv: {} });
  async function get(offset, limit) {
    const params = new URLSearchParams({ offset: String(offset), limit: String(limit),
      start: String(o.start), end: String(o.end), view: 'list', completedOnly: '1' });
    if (o.productionOnly) params.set('productionOnly', '1');
    if (o.providers.size === 1) params.set('provider', o.providers.values().next().value);
    const req = http.request({ ...o.origin, agent, method: 'GET', path: `${PATH}?${params}`, headers });
    const timer = setTimeout(() => req.destroy(new ReportError('本机接口读取超时')), o.timeout);
    try {
      const ready = new Promise((resolve, reject) => {
        req.once('response', resolve);
        // The timeout destroys the request with a ReportError. Keeping an error
        // listener attached is required: otherwise Node prints a raw stack and
        // may leak the error text outside our one-line safe diagnostic.
        req.once('error', reject);
      });
      req.end();
      const response = await ready;
      // Never parse a redirect, HTTP error, login page or partial HTTP response as stats.
      if (response.statusCode !== 200) fail(`本机接口返回 HTTP ${response.statusCode}`);
      if (String(response.headers['content-type'] || '').split(';')[0].trim().toLowerCase() !== 'application/json') {
        fail('本机接口未返回 application/json');
      }
      if (Number(response.headers['content-length'] || 0) > BODY_LIMIT) fail('输入或响应超出大小上限');
      return parsePage(await decode(response), true);
    } catch (e) {
      if (e instanceof ReportError) throw e;
      fail('本机接口连接失败、读取中断或超时');
    } finally {
      clearTimeout(timer);
      req.destroy();
    }
  }
  return { get, close: () => agent.destroy() };
}

async function scanHttp(o, env) {
  const scan = new Scan(o);
  const source = httpReader(o, env);
  let head;
  try {
    for (;;) {
      const limit = Math.min(o.pageSize, o.maxRows - scan.rawRows);
      const page = await source.get(scan.rawRows, limit);
      if (page.entries.length > limit) fail('接口返回条数超过请求的 limit');
      if (!scan.pages) head = headSignature(page);
      scan.page(page, true);
      if (scan.atLimit() || scan.rawRows >= page.matched || page.entries.length < limit) break;
    }
    // Offset pagination has no snapshot token. If the scan otherwise looks whole,
    // cheaply re-read its head under identical filters to catch equal-count churn.
    // At least one row/page of budget is still available (exact caps are partial).
    if (scan.pages > 1 && scan.rawRows === scan.first.matched && !scan.reasons.size) {
      const probe = await source.get(0, 1);
      if (probe.entries.length > 1) fail('接口返回条数超过请求的 limit');
      scan.headVerified = head === headSignature(probe);
      if (!scan.headVerified) scan.mark('head_changed');
    }
    return scan.finish();
  } finally { source.close(); }
}

function scanExport(input, o) {
  const scan = new Scan(o);
  const pages = Array.isArray(input) ? input : [input];
  if (!pages.length) fail('缺少导出页；空结果也应提供一个成功的空页');
  // Check every supplied envelope: an embedded error is not a successful partial export.
  const validated = pages.map((value) => parsePage(value, false));
  for (const page of validated) {
    scan.page(page, false);
    if (scan.atLimit()) break;
  }
  return scan.finish();
}

async function main(argv) {
  if (!argv.length || (argv.length === 1 && ['--help', '-h'].includes(argv[0]))) {
    process.stdout.write(`${HELP}\n`);
    return 0;
  }
  const o = optionsFor(argv);
  const report = o.stdin ? scanExport(await decode(process.stdin), o) : await scanHttp(o, process.env);
  process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  return report.completeness.complete ? 0 : 2;
}

if (require.main === module) {
  main(process.argv.slice(2)).then((code) => { process.exitCode = code; }, (error) => {
    process.stderr.write(`错误：${error instanceof ReportError ? error.message : '无法生成汇总'}\n`);
    process.exitCode = 1;
  });
}
module.exports = { optionsFor, origin, scanExport, scanHttp, decode };
